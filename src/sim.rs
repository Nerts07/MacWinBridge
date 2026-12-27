//! Test only: plays the Mac's part on this computer. Writes the input it receives to
//! `$BRIDGE_HOME/input.log` and offers a quiet tone as "the Mac's sound". Its own mouse and keyboard
//! are lines on standard input: `enter`, `enter 32768`, `move 5 -3`, `button 0 down`, `wheel 0 120`,
//! `key 8 down` (a Mac key code), `exit`.
use crate::audio::Packetizer;
use crate::config::Config;
use crate::desk::{Desk, Sound};
use crate::edge::{Point, Rect};
use crate::input::{Actor, Capture, Captured};
use crate::keymap;
use crate::net::link::Link;
use crate::net::wire::{AudioHealth, Side};
use anyhow::Result;
use std::fs::File;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone)]
struct Log(Arc<Mutex<File>>);

impl Log {
    fn note(&self, t: String) {
        let us = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_micros();
        let _ = writeln!(self.0.lock().unwrap(), "{us} {t}");
    }
}

struct FakeActor {
    log: Log,
    at: Point,
}

impl Actor for FakeActor {
    const IS_MAC: bool = true;
    fn screens(&self) -> Vec<Rect> {
        vec![Rect { l: 0.0, t: 0.0, r: 1512.0, b: 982.0 }]
    }
    fn pointer(&self) -> Point {
        self.at
    }
    fn move_to(&mut self, p: Point, dx: f64, dy: f64) {
        self.at = p;
        self.log.note(format!("move {:.0} {:.0} by {dx} {dy}", p.0, p.1));
    }
    fn button(&mut self, at: Point, button: u8, down: bool) {
        self.log.note(format!("button {button} {} at {:.0} {:.0}", if down { "down" } else { "up" }, at.0, at.1));
    }
    fn wheel(&mut self, dx: i32, dy: i32) {
        self.log.note(format!("wheel {dx} {dy}"));
    }
    fn key(&mut self, code: u16, down: bool, repeat: bool) {
        self.log.note(format!("key {code} {}{}", if down { "down" } else { "up" }, if repeat { " repeat" } else { "" }));
    }
    fn wake(&mut self) {
        self.log.note("wake".into());
    }
    fn allowed(&self) -> bool {
        !crate::config::home().join("no-permission").exists()
    }
    fn present(&self) -> bool {
        !crate::config::home().join("lid-closed").exists()
    }
    fn ask_permission(&self) {
        self.log.note("asks for permission".into());
    }
}

struct Lines {
    log: Log,
    tx: mpsc::Sender<Captured>,
    st: Mutex<Stay>,
}

/// Side, allowed, number of the stay or 0, last number, travel.
type Stay = (Side, bool, u32, u32, (i32, i32));

impl Lines {
    fn read(&self) {
        let mut keys = keymap::ToWindows::default();
        for l in std::io::stdin().lines().map_while(Result::ok) {
            let w: Vec<&str> = l.split_whitespace().collect();
            let n = |i: usize| w.get(i).and_then(|v| v.parse::<i32>().ok());
            let down = w.last() == Some(&"down");
            if w.first() == Some(&"exit") {
                self.come_back(None, None);
                continue;
            }
            let mut st = self.st.lock().unwrap();
            let send = |c| drop(self.tx.send(c));
            match w.first().copied() {
                Some("enter") if !st.1 => self.log.note("not allowed to leave".into()),
                Some("enter") => {
                    st.3 += 1;
                    (st.2, st.4) = (st.3, (0, 0));
                    keys.reset();
                    send(Captured::Enter { epoch: st.2, side: st.0, pos: n(1).map(|p| p as u16) });
                }
                _ if st.2 == 0 => {}
                Some("move") => {
                    st.4 = (st.4.0 + n(1).unwrap_or(0), st.4.1 + n(2).unwrap_or(0));
                    send(Captured::Move);
                }
                Some("button") => {
                    if down {
                        for (code, down, repeat) in keys.mouse() {
                            send(Captured::Key { code, down, repeat });
                        }
                    }
                    send(Captured::Button { button: n(1).unwrap_or(0) as u8, down, x: st.4.0, y: st.4.1 });
                }
                Some("wheel") => send(Captured::Wheel { dx: n(1).unwrap_or(0), dy: n(2).unwrap_or(0) }),
                Some("key") => {
                    for (code, down, repeat) in keys.key(n(1).unwrap_or(0) as u16, down, false) {
                        send(Captured::Key { code, down, repeat });
                    }
                }
                _ => {}
            }
        }
    }
}

impl Capture for Lines {
    fn allow(&self, on: bool) {
        self.st.lock().unwrap().1 = on;
    }
    fn away(&self) -> bool {
        self.st.lock().unwrap().2 != 0
    }
    fn travel(&self) -> (i32, i32) {
        self.st.lock().unwrap().4
    }
    fn switch(&self) {
        if self.away() {
            return self.come_back(None, None);
        }
        let mut st = self.st.lock().unwrap();
        st.3 += 1;
        (st.2, st.4) = (st.3, (0, 0));
        let _ = self.tx.send(Captured::Enter { epoch: st.2, side: st.0, pos: None });
    }
    fn come_back(&self, epoch: Option<u32>, pos: Option<u16>) {
        let mut st = self.st.lock().unwrap();
        if st.2 != 0 && epoch.is_none_or(|e| e == st.2) {
            let _ = self.tx.send(Captured::Exit { epoch: std::mem::take(&mut st.2) });
            self.log.note(format!("mouse is back at {pos:?}"));
        }
    }
    fn reload(&self, _: &Config, edge: Side) {
        self.st.lock().unwrap().0 = edge;
    }
}

#[derive(Default)]
struct FakeSound(Mutex<Option<Arc<AtomicBool>>>);

impl Sound for FakeSound {
    fn start(&self, link: &Arc<Link>, _: bool) {
        self.stop();
        if std::env::var_os("BRIDGE_SIM_QUIET").is_some() {
            return;
        }
        let run = Arc::new(AtomicBool::new(true));
        *self.0.lock().unwrap() = Some(run.clone());
        let link = link.clone();
        thread::spawn(move || {
            let (t0, mut done, mut p) = (Instant::now(), 0u64, Packetizer::default());
            while run.load(Relaxed) {
                let due = t0.elapsed().as_micros() as u64 * 48 / 1000;
                let samples: Vec<f32> = (done..due)
                    .flat_map(|i| {
                        let v = (i as f64 * 440.0 / 48000.0 * std::f64::consts::TAU).sin() as f32 * 0.02;
                        [v, v]
                    })
                    .collect();
                done = due;
                p.push(&samples, 48000, |a| link.with(|c, now, out| c.send_audio(a, now, out)));
                thread::sleep(Duration::from_millis(5));
            }
        });
    }
    fn stop(&self) {
        if let Some(r) = self.0.lock().unwrap().take() {
            r.store(false, Relaxed);
        }
    }
    fn health(&self) -> AudioHealth {
        if self.0.lock().unwrap().is_some() { AudioHealth::Working } else { AudioHealth::Off }
    }
}

pub fn run() -> Result<()> {
    crate::app::run(true, |link, app| {
        let log = Log(Arc::new(Mutex::new(File::create(crate::config::home().join("input.log"))?)));
        let (tx, input) = mpsc::channel();
        let lines = Arc::new(Lines { log: log.clone(), tx, st: Mutex::new((Side::Left, false, 0, 0, (0, 0))) });
        let l = lines.clone();
        thread::spawn(move || l.read());
        Ok(Box::new(Desk::new(true, link, app, FakeActor { log, at: (0.0, 0.0) }, FakeSound::default(), lines, input)?))
    })
}
