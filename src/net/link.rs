//! Runs a `Core` on a real socket: one thread receives, one sleeps until something is due.
//! Whoever sends does so on its own thread, so input never waits for a hand-over.
use super::core::{Core, Dest, Event, Out};
use super::ifaces;
use crate::platform;
use anyhow::{Context, Result};
use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

type Handler = Box<dyn Fn(Event) + Send + Sync>;

#[derive(Default)]
struct Events {
    queue: VecDeque<Event>,
    busy: bool,
}

pub struct Link {
    core: Mutex<Core>,
    sock: UdpSocket,
    port: u16,
    /// When the timer thread will wake up. `None`: not until told.
    timer: Mutex<Option<Instant>>,
    wake: Condvar,
    events: Mutex<Events>,
    handler: OnceLock<Handler>,
}

impl Link {
    /// `port` is where the Mac listens. Windows uses a random port and always speaks first, which is
    /// why it needs no firewall exception.
    pub fn new(core: Core, listen: bool, port: u16) -> Result<Arc<Link>> {
        // Tests stay inside this computer. Otherwise Windows Firewall asks the user about each of them.
        let testing = cfg!(test) || (cfg!(feature = "sim") && std::env::var_os("BRIDGE_HOME").is_some());
        let ip = if testing { Ipv4Addr::LOCALHOST } else { Ipv4Addr::UNSPECIFIED };
        let sock = UdpSocket::bind((ip, if listen { port } else { 0 }))
            .with_context(|| if listen { format!("cannot use UDP port {port}, probably because another program has it") } else { "cannot use the network".into() })?;
        sock.set_broadcast(true)?;
        platform::tune_socket(&sock);
        Ok(Arc::new(Link {
            core: Mutex::new(core),
            sock,
            port,
            timer: Mutex::new(None),
            wake: Condvar::new(),
            events: Mutex::default(),
            handler: OnceLock::new(),
        }))
    }

    pub fn socket(&self) -> &UdpSocket {
        &self.sock
    }

    pub fn start(self: &Arc<Self>, handler: impl Fn(Event) + Send + Sync + 'static) {
        let _ = self.handler.set(Box::new(handler));
        let me = self.clone();
        thread::Builder::new().name("receive".into()).spawn(move || me.receive()).expect("thread");
        let me = self.clone();
        thread::Builder::new().name("timer".into()).spawn(move || me.tick()).expect("thread");
    }

    /// The only way to touch the core. Afterwards, sends and delivers whatever came out of it.
    pub fn with<R>(&self, f: impl FnOnce(&mut Core, Instant, &mut Out) -> R) -> R {
        let mut out = Out::default();
        let (r, deadline) = {
            let mut core = self.core.lock().unwrap();
            let now = Instant::now();
            let r = f(&mut core, now, &mut out);
            core.poll(now, &mut out);
            // While the core is still locked: afterwards another thread could overtake us, and
            // "disconnected" would arrive after the "connected" that followed it.
            self.events.lock().unwrap().queue.append(&mut out.events.into());
            (r, core.deadline())
        };
        self.send(&out.packets);
        if let Some(d) = deadline {
            let mut until = self.timer.lock().unwrap();
            if until.is_none_or(|u| d < u) {
                *until = Some(d);
                self.wake.notify_one();
            }
        }
        self.deliver();
        r
    }

    fn send(&self, packets: &[(Dest, Vec<u8>)]) {
        for (dest, p) in packets {
            // Errors here mean "no network right now", which the retry logic already covers.
            match dest {
                Dest::To(a) => drop(self.sock.send_to(p, a)),
                Dest::Lan => {
                    for ip in ifaces::home_networks() {
                        drop(self.sock.send_to(p, (ip.broadcast, self.port)));
                    }
                }
            }
        }
    }

    /// Delivers in order, one at a time, without ever nesting: handlers are free to call `with`.
    fn deliver(&self) {
        {
            let mut q = self.events.lock().unwrap();
            if q.busy || q.queue.is_empty() {
                return;
            }
            q.busy = true;
        }
        loop {
            let e = {
                let mut q = self.events.lock().unwrap();
                match q.queue.pop_front() {
                    Some(e) => e,
                    None => {
                        q.busy = false;
                        return;
                    }
                }
            };
            if let Some(h) = self.handler.get() {
                h(e);
            }
        }
    }

    fn receive(&self) {
        platform::raise_thread_priority();
        let mut buf = [0u8; 2048];
        loop {
            match self.sock.recv_from(&mut buf) {
                Ok((n, from)) if is_local(from) => self.with(|c, now, out| c.handle(&buf[..n], from, now, out)),
                Ok(_) => {}
                // Windows reports "port unreachable" here when the Mac is not running yet.
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
                Err(_) => thread::sleep(Duration::from_millis(100)),
            }
        }
    }

    fn tick(&self) {
        platform::raise_thread_priority();
        loop {
            *self.timer.lock().unwrap() = None;
            self.with(|_, _, _| ()); // Polls, and sets the next wake-up.
            let mut until = self.timer.lock().unwrap();
            loop {
                until = match *until {
                    None => self.wake.wait(until).unwrap(),
                    Some(u) => match u.checked_duration_since(Instant::now()) {
                        Some(left) if !left.is_zero() => self.wake.wait_timeout(until, left).unwrap().0,
                        _ => break,
                    },
                };
            }
        }
    }
}

/// The program only ever talks to private addresses.
fn is_local(a: SocketAddr) -> bool {
    matches!(a.ip(), IpAddr::V4(ip) if ip.is_private() || ip.is_link_local() || ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::super::core::Setup;
    use super::super::wire::Mouse;
    use super::*;
    use std::sync::mpsc;

    /// "Connected" and "disconnected" must never swap places, whichever threads bring the news.
    #[test]
    fn events_arrive_in_the_order_they_happened() {
        let setup = Setup { initiator: false, private: [1; 32], public: [2; 32], name: String::new(), peer: None, addr: None, stamp: 0 };
        let link = Link::new(Core::new(setup, Instant::now()), true, 47919).unwrap();
        let (tx, rx) = mpsc::channel();
        link.start(move |e| {
            if let Event::Mouse(m) = e {
                let _ = tx.send(m.seq);
            }
        });
        let next = Arc::new(Mutex::new(0));
        thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..5000 {
                        // Numbered while the core is locked, so the numbers are the true order.
                        link.with(|_, _, out| {
                            let mut n = next.lock().unwrap();
                            *n += 1;
                            out.events.push(Event::Mouse(Mouse { seq: *n, ..Default::default() }));
                        });
                    }
                });
            }
        });
        let got: Vec<u32> = (0..20_000).map(|_| rx.recv_timeout(Duration::from_secs(5)).unwrap()).collect();
        assert!(got.is_sorted(), "out of order");
    }
}
