//! The tray (Windows) or menu bar (Mac) icon. Runs on the main thread, asleep until something changes.
use crate::app::App;
use crate::ipc::Request;
use crate::{log, platform};
use anyhow::Result;
use std::sync::{Arc, Mutex};
use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoop, EventLoopBuilder, EventLoopProxy};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

enum Ui {
    Refresh,
    Quit,
    Clicked(String),
}

pub struct Tray {
    events: EventLoop<Ui>,
}

/// Lets other threads talk to the icon.
pub struct Remote(Mutex<EventLoopProxy<Ui>>);

impl Remote {
    pub fn refresh(&self) {
        let _ = self.0.lock().unwrap().send_event(Ui::Refresh);
    }

    pub fn quit(&self) {
        let _ = self.0.lock().unwrap().send_event(Ui::Quit);
    }
}

struct Items {
    icon: TrayIcon,
    state: MenuItem,
    switch: MenuItem,
    audio: CheckMenuItem,
    pause: CheckMenuItem,
    paste: MenuItem,
    stop: MenuItem,
    shown: Option<(Look, String)>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Look {
    Off,
    Ready,
    OnMac,
    OnWindows,
}

impl Tray {
    pub fn new() -> Result<Tray> {
        #[allow(unused_mut)]
        let mut events = EventLoopBuilder::<Ui>::with_user_event().build();
        #[cfg(target_os = "macos")]
        {
            use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
            events.set_activation_policy(ActivationPolicy::Accessory);
        }
        let proxy = Mutex::new(events.create_proxy());
        MenuEvent::set_event_handler(Some(Arc::new(move |e: MenuEvent| {
            let _ = proxy.lock().unwrap().send_event(Ui::Clicked(e.id.0));
        })));
        Ok(Tray { events })
    }

    pub fn remote(&self) -> Remote {
        Remote(Mutex::new(self.events.create_proxy()))
    }

    pub fn run(self, app: Arc<App>) -> ! {
        let mut items = None;
        self.events.run(move |event, _, flow| {
            *flow = ControlFlow::Wait;
            match event {
                Event::NewEvents(StartCause::Init) => match build(&app) {
                    Ok(i) => items = Some(i),
                    Err(e) => log!("no tray icon: {e:#}"),
                },
                Event::UserEvent(Ui::Refresh) => {}
                Event::UserEvent(Ui::Quit) => {
                    *flow = ControlFlow::Exit;
                    return;
                }
                Event::UserEvent(Ui::Clicked(id)) => clicked(&app, &id, flow),
                Event::LoopDestroyed => {
                    app.shutdown();
                    return;
                }
                _ => return,
            }
            if let Some(i) = &mut items {
                i.update(&app);
            }
        })
    }
}

fn build(app: &App) -> Result<Items> {
    let state = MenuItem::with_id("state", "Bridge", false, None);
    let open = MenuItem::with_id("open", "Open terminal", true, None);
    let switch = MenuItem::with_id("switch", "Switch laptop", true, None);
    let audio = CheckMenuItem::with_id("audio", "Mac sound here", true, true, None);
    let pause = CheckMenuItem::with_id("pause", "Pause", true, false, None);
    let paste = MenuItem::with_id("paste", "Paste files from Windows", false, None);
    let stop = MenuItem::with_id("stop", "Stop copying files", false, None);
    let quit = MenuItem::with_id("quit", "Quit Bridge", true, None);
    let menu = Menu::new();
    menu.append_items(&[&state, &PredefinedMenuItem::separator(), &open, &switch])?;
    if app.status().is_mac {
        menu.append(&paste)?;
    } else {
        menu.append(&audio)?;
    }
    menu.append(&stop)?;
    menu.append_items(&[&pause, &PredefinedMenuItem::separator(), &quit])?;
    let icon = TrayIconBuilder::new().with_menu(Box::new(menu)).with_icon(draw(Look::Off)).with_tooltip("Bridge").build()?;
    Ok(Items { icon, state, switch, audio, pause, paste, stop, shown: None })
}

impl Items {
    fn update(&mut self, app: &App) {
        let s = app.status();
        let other = s.paired_with.as_deref().unwrap_or("the other laptop");
        let (look, text) = if s.paused {
            (Look::Off, "Paused".to_string())
        } else if s.paired_with.is_none() {
            (Look::Off, "Not paired yet".to_string())
        } else if !s.connected {
            (Look::Off, if s.other_asleep { format!("{other} is asleep") } else { format!("Looking for {other}") })
        } else if s.away {
            (if s.is_mac { Look::OnWindows } else { Look::OnMac }, format!("Controlling {other}"))
        } else if s.visited {
            (if s.is_mac { Look::OnMac } else { Look::OnWindows }, format!("Controlled from {other}"))
        } else {
            (Look::Ready, if s.other_closed { format!("{other} is locked") } else { format!("Connected to {other}") })
        };
        let copying = s.files.as_ref().filter(|f| !f.finished);
        let text = match copying {
            Some(f) if f.waiting => format!("Copying {} (waiting for the network)", f.name),
            Some(f) => format!("Copying {}, {}%", f.name, f.percent()),
            None => text,
        };
        #[cfg(target_os = "macos")]
        self.icon.set_title(copying.map(|f| format!("{}%", f.percent())));
        self.paste.set_enabled(s.pasteable.is_some() && copying.is_none());
        self.stop.set_enabled(copying.is_some());
        self.audio.set_checked(s.audio);
        self.pause.set_checked(s.paused);
        self.switch.set_enabled(s.connected);
        let new = Some((look, text));
        if self.shown != new {
            let (look, text) = new.as_ref().unwrap();
            self.state.set_text(text);
            let _ = self.icon.set_tooltip(Some(format!("Bridge: {text}")));
            let _ = self.icon.set_icon(Some(draw(*look)));
            self.shown = new;
        }
    }
}

fn clicked(app: &App, id: &str, flow: &mut ControlFlow) {
    let r = match id {
        "open" => platform::open_terminal(),
        "switch" => app.answer(Request::Switch).map(drop),
        "audio" => app.answer(Request::Audio(!app.config().audio)).map(drop),
        "pause" => app.answer(Request::Pause(!app.paused())).map(drop),
        "paste" => app.answer(Request::PasteHere).map(drop),
        "stop" => app.answer(Request::CancelFiles).map(drop),
        "quit" => {
            *flow = ControlFlow::Exit;
            Ok(())
        }
        _ => Ok(()),
    };
    if let Err(e) = r {
        log!("{id}: {e:#}");
    }
}

/// Two screens side by side; the one in use is bright.
fn draw(look: Look) -> Icon {
    const N: usize = 32;
    let mut px = vec![0u8; N * N * 4];
    let (left, right) = match look {
        Look::Off => ([130, 130, 130], [130, 130, 130]),
        Look::Ready => ([64, 196, 120], [150, 170, 160]),
        Look::OnMac => ([150, 160, 175], [70, 150, 255]),
        Look::OnWindows => ([70, 150, 255], [150, 160, 175]),
    };
    for (x0, color) in [(1, left), (17, right)] {
        for y in 7..25 {
            for x in x0..x0 + 14 {
                let edge = !(9..23).contains(&y) || !(x0 + 2..x0 + 12).contains(&x);
                let corner = (y == 7 || y == 24) && (x == x0 || x == x0 + 13);
                let alpha = if corner { 0 } else if edge { 255 } else { 150 };
                px[(y * N + x) * 4..][..4].copy_from_slice(&[color[0], color[1], color[2], alpha]);
            }
        }
    }
    Icon::from_rgba(px, N as u32, N as u32).expect("the icon has a valid size")
}
