//! The background program: owns the settings, the link and this laptop's role.
use crate::config::{self, Config, Identity};
use crate::ipc::{Request, Response, Status};
use crate::net::core::{Core, Event, Setup};
use crate::net::link::Link;
use crate::net::wire::{CH_INPUT, Msg};
use crate::net::{crypto, ifaces};
use crate::{ipc, log, platform, tray};
use anyhow::{Context, Result, bail};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread;
use std::time::{Duration, Instant};

/// What this laptop does with the connection; see `desk::Desk`.
pub trait Role: Send + Sync {
    fn event(&self, e: Event);
    /// Called after the settings changed. The text is shown to the user.
    fn command(&self, r: &Request) -> Result<String>;
    fn status(&self, s: &mut Status);
    /// Let go of everything held and stop sound.
    fn shutdown(&self);
}

pub struct App {
    home: PathBuf,
    cfg: Mutex<Config>,
    id: Mutex<Identity>,
    link: Arc<Link>,
    role: OnceLock<Box<dyn Role>>,
    tray: OnceLock<tray::Remote>,
    paused: AtomicBool,
    is_mac: bool,
    started: Instant,
}

impl App {
    pub fn config(&self) -> Config {
        self.cfg.lock().unwrap().clone()
    }

    pub fn home(&self) -> &std::path::Path {
        &self.home
    }

    pub fn link(&self) -> &Arc<Link> {
        &self.link
    }

    pub fn paused(&self) -> bool {
        self.paused.load(Relaxed)
    }

    pub fn refresh_tray(&self) {
        if let Some(t) = self.tray.get() {
            t.refresh();
        }
    }

    pub fn set_side(&self, side: crate::net::wire::Side) -> Result<()> {
        self.set(|c| c.side = side)
    }

    fn set(&self, f: impl FnOnce(&mut Config)) -> Result<()> {
        let mut c = self.cfg.lock().unwrap();
        f(&mut c);
        c.save(&self.home)
    }

    fn role(&self) -> &dyn Role {
        self.role.get().expect("role is set before anything runs").as_ref()
    }

    fn event(&self, e: Event) {
        match &e {
            Event::Paired { peer, name } => {
                log!("paired with {name}");
                let mut id = self.id.lock().unwrap();
                id.set_peer(Some((peer, name.clone())));
                if let Err(e) = id.save(&self.home) {
                    log!("{e:#}");
                }
            }
            Event::Up { addr, stamp } => {
                log!("connected to {addr}");
                {
                    let mut id = self.id.lock().unwrap();
                    id.set_seen(*addr, *stamp);
                    if let Err(e) = id.save(&self.home) {
                        log!("{e:#}");
                    }
                }
                let hello = Msg::Hello { version: env!("CARGO_PKG_VERSION").into(), name: platform::computer_name() };
                self.link.with(|c, _, _| c.send(CH_INPUT, &hello));
                platform::prefer_low_latency(self.link.socket(), *addr);
            }
            Event::Down(why) => log!("disconnected: {why}"),
            Event::Stall => log!("no answer for a second, control returned"),
            Event::Msg(Msg::Hello { version, .. }) if version != env!("CARGO_PKG_VERSION") => {
                log!("the other laptop runs version {version}; update both to the same one");
            }
            _ => {}
        }
        let redraw = matches!(e, Event::Up { .. } | Event::Down(_) | Event::Paired { .. } | Event::PairingExpired | Event::Stall);
        self.role().event(e);
        if redraw {
            self.refresh_tray();
        }
    }

    pub fn status(&self) -> Status {
        let cfg = self.config();
        let nets = ifaces::home_networks();
        let mut s = Status {
            version: env!("CARGO_PKG_VERSION").into(),
            is_mac: self.is_mac,
            paired_with: self.id.lock().unwrap().peer_name(),
            paused: self.paused(),
            side: Some(cfg.side),
            audio: cfg.audio,
            volume: cfg.volume,
            clipboard: cfg.clipboard,
            autostart: platform::autostart_enabled(),
            on_wifi: nets.iter().any(|n| n.wifi) && nets.iter().all(|n| n.wifi),
            networks: nets.into_iter().map(|n| format!("{} ({})", n.ip, n.name)).collect(),
            address: ifaces::main_address(),
            cpu_ms: platform::cpu_time().as_millis() as u64,
            uptime_ms: self.started.elapsed().as_millis() as u64,
            ..Default::default()
        };
        self.link.with(|c, now, _| {
            s.connected = c.is_up();
            s.pairing = c.is_pairing();
            s.peer_addr = c.addr().filter(|_| c.is_up()).map(|a| a.to_string());
            s.rtts_us = c.rtts(now, Duration::from_secs(10)).iter().map(|d| d.as_micros() as u32).collect();
        });
        self.role().status(&mut s);
        s
    }

    pub fn answer(&self, r: Request) -> Result<Response> {
        let mut text = String::new();
        match &r {
            Request::Status => return Ok(Response { status: Some(self.status()), ..Default::default() }),
            Request::Pair { code, ip } => {
                if self.paused() {
                    bail!("Bridge is paused. Run `bridge resume` first.");
                }
                let addr = ip.map(|ip| SocketAddr::from((ip, self.config().port)));
                if let (false, None, Some(a)) = (self.is_mac, code, addr) {
                    // Paired already, and the Mac has moved to another address.
                    if self.id.lock().unwrap().peer().is_none() {
                        bail!("The code is missing: `bridge pair <code> {}`. The Mac shows it with `bridge pair`.", a.ip());
                    }
                    self.link.with(|c, now, _| c.set_addr(a, now));
                    return Ok(Response::default());
                }
                let code = match (self.is_mac, code) {
                    (true, None) => crypto::new_code(),
                    (true, Some(_)) => bail!("Type the code on the Windows laptop. This Mac only shows it."),
                    (false, Some(c)) => c.clone(),
                    (false, None) => bail!("Run `bridge pair` on the Mac to get a code, then `bridge pair <code>` here."),
                };
                if self.is_mac {
                    platform::ask_for_local_network();
                }
                self.link.with(|c, now, _| {
                    c.start_pairing(&code, now)?;
                    if let Some(a) = addr {
                        c.set_addr(a, now);
                    }
                    anyhow::Ok(())
                })?;
                text = code;
            }
            Request::Unpair => {
                self.link.with(|c, _, out| c.forget_peer(out));
                let mut id = self.id.lock().unwrap();
                id.set_peer(None);
                id.save(&self.home)?;
            }
            Request::Side(side) => self.set(|c| c.side = *side)?,
            Request::Audio(on) => self.set(|c| c.audio = *on)?,
            Request::Volume(v) => self.set(|c| c.volume = (*v).min(100))?,
            Request::Clipboard(on) => self.set(|c| c.clipboard = *on)?,
            Request::Autostart(on) => platform::set_autostart(*on)?,
            Request::Pause(on) => {
                self.paused.store(*on, Relaxed);
                // The role lets go first, while it can still tell the other side.
                self.role().command(&r)?;
                self.link.with(|c, now, out| c.set_paused(*on, now, out));
                self.refresh_tray();
                return Ok(Response::default());
            }
            Request::Measure => self.link.with(|c, _, _| {
                if !c.is_up() {
                    bail!("not connected");
                }
                c.start_burst(200);
                Ok(())
            })?,
            Request::Switch | Request::Paste(_) | Request::PasteHere | Request::CancelFiles => {}
            Request::Stop => {
                if let Some(t) = self.tray.get() {
                    t.quit();
                }
                return Ok(Response::default());
            }
        }
        let said = self.role().command(&r)?;
        if !said.is_empty() {
            text = said;
        }
        self.refresh_tray();
        Ok(Response { text, ..Default::default() })
    }

    /// Leaves nothing behind: keys released, the Mac's speakers back on, the other side informed.
    pub fn shutdown(&self) {
        log!("stopping");
        self.role().shutdown();
        self.link.with(|c, _, out| c.say_bye(out));
    }
}

/// Runs the background program until it is told to stop.
pub fn run(is_mac: bool, make_role: impl FnOnce(Arc<Link>, Weak<App>) -> Result<Box<dyn Role>>) -> Result<()> {
    let home = config::home();
    platform::make_private_dir(&home).with_context(|| format!("cannot create {}", home.display()))?;
    let Some(server) = platform::IpcServer::bind()? else {
        return Ok(()); // Already running.
    };
    log::init(home.join("bridge.log"));
    std::panic::set_hook(Box::new(|p| {
        log!("crashed: {p}");
        // Ending the process removes the input hooks and the sound tap; half-alive would not.
        std::process::exit(1);
    }));
    log!("starting version {}", env!("CARGO_PKG_VERSION"));

    let r = start(is_mac, home, server, make_role);
    if let Err(e) = &r {
        log!("cannot start: {e:#}");
    }
    r
}

fn start(is_mac: bool, home: PathBuf, server: platform::IpcServer, make_role: impl FnOnce(Arc<Link>, Weak<App>) -> Result<Box<dyn Role>>) -> Result<()> {
    platform::init_process();
    let cfg = Config::load(&home)?;
    let id = Identity::load(&home)?;
    let (private, public) = id.keys()?;
    let setup = Setup {
        initiator: !is_mac,
        private,
        public,
        name: platform::computer_name(),
        peer: id.peer(),
        addr: id.addr(),
        stamp: id.stamp(),
    };
    let link = Link::new(Core::new(setup, Instant::now()), is_mac, cfg.port)?;
    let app = Arc::new(App {
        home,
        cfg: Mutex::new(cfg),
        id: Mutex::new(id),
        link: link.clone(),
        role: OnceLock::new(),
        tray: OnceLock::new(),
        paused: AtomicBool::new(false),
        is_mac,
        started: Instant::now(),
    });
    let _ = app.role.set(make_role(link.clone(), Arc::downgrade(&app))?);
    let ui = tray::Tray::new()?;
    let _ = app.tray.set(ui.remote());
    let a = app.clone();
    link.start(move |e| a.event(e));
    let a = app.clone();
    thread::Builder::new().name("commands".into()).spawn(move || server.run(|s| ipc::serve(s, &|r| a.answer(r))))?;
    ui.run(app)
}
