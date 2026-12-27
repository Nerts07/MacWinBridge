//! What a laptop does with the connection. Both run the same code: either can be controlled by the
//! other, and it is always clear who is in charge. Only sound has a direction, from Mac to Windows.
use crate::app::{App, Role};
use crate::clip::Clip;
use crate::config::Config;
use crate::edge::{self, Point, Rect};
use crate::files::Files;
use crate::input::{Actor, Capture, Captured};
use crate::ipc::{Request, Status};
use crate::keymap::{CMD, RIGHT_CMD};
use crate::log;
use crate::net::core::{ASLEEP, Event};
use crate::net::link::Link;
use crate::net::wire::{Audio, AudioHealth, CH_INPUT, Msg, Side};
use crate::platform;
use anyhow::{Result, bail};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// The Mac's sound. Windows implements the receiving half, the Mac the sending half.
pub trait Sound: Send + Sync + 'static {
    fn start(&self, _link: &Arc<Link>, _mute_speakers: bool) {}
    fn stop(&self) {}
    fn health(&self) -> AudioHealth {
        AudioHealth::Off
    }
    /// Returns packets that should be sent again.
    fn packet(&self, _: &Audio) -> Vec<u32> {
        vec![]
    }
    fn set_volume(&self, _percent: u8) {}
    fn status(&self, _: &mut Status) {}
}

/// The Mac's V key.
const V: u16 = 9;

/// The other laptop is controlling this one.
struct Visit {
    epoch: u32,
    /// Our edge that leads back.
    exit: Side,
    pos: Point,
    /// Where it last rested before the current movement.
    rest: Point,
    /// Where the pointer really was when we last looked.
    seen: Point,
    /// Travel already applied.
    done: (i32, i32),
    screens: Vec<Rect>,
    keys: BTreeSet<u16>,
    buttons: BTreeSet<u8>,
    /// Bridge does the pasting itself, so this V must not reach the Mac.
    pasting: bool,
    last: Instant,
    woke: Instant,
}

struct Visited<A> {
    actor: A,
    visit: Option<Visit>,
}

impl<A: Actor> Visited<A> {
    fn enter(&mut self, epoch: u32, side: Side, pos: Option<u16>) {
        self.leave();
        let screens = self.actor.screens();
        let exit = side.opposite();
        let p = match pos {
            _ if A::KEEPS_PLACE => edge::clamp(&screens, self.actor.pointer()),
            // A few pixels in, so a trembling hand does not go straight back.
            Some(pos) => edge::arrival(&screens, exit, pos, 5.0),
            // The main screen starts at (0, 0).
            None => screens.iter().find(|s| s.contains((0.0, 0.0))).or(screens.first()).map_or((0.0, 0.0), |s| ((s.l + s.r) / 2.0, (s.t + s.b) / 2.0)),
        };
        self.actor.wake();
        let seen = self.actor.pointer();
        self.actor.move_to(p, 0.0, 0.0);
        let now = Instant::now();
        self.visit = Some(Visit { epoch, exit, pos: p, rest: p, seen, done: (0, 0), screens, keys: BTreeSet::new(), buttons: BTreeSet::new(), pasting: false, last: now, woke: now });
    }

    /// Ends the visit and lets go of everything that is still held. Returns its number.
    fn leave(&mut self) -> Option<u32> {
        let v = self.visit.take()?;
        for b in v.buttons {
            self.actor.button(v.pos, b, false);
        }
        // Modifiers last, so letting go cannot trigger a shortcut.
        let (modifiers, keys): (Vec<u16>, Vec<u16>) = v.keys.into_iter().partition(|k| crate::keymap::is_modifier(*k, A::IS_MAC));
        for k in keys.into_iter().chain(modifiers) {
            self.actor.key(k, false, false);
        }
        Some(v.epoch)
    }

    /// Moves to the given total travel. Returns where the pointer left, if it did.
    fn travel(&mut self, epoch: u32, x: i32, y: i32) -> Option<u16> {
        let v = self.visit.as_mut().filter(|v| v.epoch == epoch)?;
        let (dx, dy) = (x.wrapping_sub(v.done.0) as f64, y.wrapping_sub(v.done.1) as f64);
        if dx == 0.0 && dy == 0.0 {
            return None;
        }
        v.done = (x, y);
        let now = Instant::now();
        if now - v.last > Duration::from_millis(150) {
            // This laptop's own mouse may have been used meanwhile. But if the pointer has not moved
            // at all, the system is ignoring us (on the lock screen, say). Then keep counting, or
            // the way back over the edge could never be reached.
            let real = self.actor.pointer();
            if (real.0 - v.seen.0).abs() > 1.0 || (real.1 - v.seen.1).abs() > 1.0 {
                v.pos = real;
                v.seen = real;
            }
            let screens = self.actor.screens();
            if !screens.is_empty() {
                v.screens = screens;
            }
            if now - v.last > Duration::from_millis(400) {
                v.rest = v.pos;
            }
        }
        v.last = now;
        if now - v.woke > Duration::from_secs(20) {
            v.woke = now;
            self.actor.wake();
        }
        let to = (v.pos.0 + dx, v.pos.1 + dy);
        if v.buttons.is_empty()
            && let Some(pos) = edge::crossing(&v.screens, v.pos, to, v.exit, 0.0)
        {
            return Some(pos);
        }
        v.pos = edge::clamp(&v.screens, to);
        self.actor.move_to(v.pos, dx, dy);
        None
    }

    /// Cmd+V, for files that arrived a moment after it was pressed.
    fn paste(&mut self) {
        let held = self.visit.as_ref().is_some_and(|v| v.keys.contains(&CMD) || v.keys.contains(&RIGHT_CMD));
        if !held {
            self.actor.key(CMD, true, false);
        }
        self.actor.key(V, true, false);
        self.actor.key(V, false, false);
        if !held {
            self.actor.key(CMD, false, false);
        }
    }
}

struct Inner<A, S> {
    is_mac: bool,
    link: Arc<Link>,
    app: Weak<App>,
    files: Files,
    clip: Clip,
    sound: S,
    capture: Arc<dyn Capture>,
    here: Arc<Mutex<Visited<A>>>,
    /// Number of our stay on the other laptop, 0 while we are here. The capture follows a moment
    /// later, so decisions are made with this.
    away: AtomicU32,
    /// What the other laptop last said about itself.
    other: Mutex<Option<(bool, AudioHealth)>>,
    asked: Mutex<Option<Instant>>,
    /// The other laptop is connected and understands being controlled.
    ready: AtomicBool,
    /// See `Msg::Present`.
    present: AtomicBool,
    other_present: AtomicBool,
    /// The other laptop said good night.
    other_asleep: AtomicBool,
}

pub struct Desk<A, S>(Arc<Inner<A, S>>);

impl<A: Actor, S: Sound> Desk<A, S> {
    pub fn new(is_mac: bool, link: Arc<Link>, app: Weak<App>, actor: A, sound: S, capture: Arc<dyn Capture>, input: mpsc::Receiver<Captured>) -> Result<Self> {
        let (home, cfg) = app.upgrade().map(|a| (a.home().to_path_buf(), a.config())).unwrap_or_default();
        let a = app.clone();
        let files = Files::new(link.clone(), is_mac, &home, cfg.fetch_ahead_mb as u64 * 1_000_000, move || {
            if let Some(a) = a.upgrade() {
                a.refresh_tray();
            }
        });
        let here = Arc::new(Mutex::new(Visited { actor, visit: None }));
        if is_mac {
            // Cmd+V on the Mac's own keyboard, for files that are still on Windows.
            let (f, h) = (files.clone(), here.clone());
            capture.on_paste(Box::new(move || {
                let h = h.clone();
                f.paste_pressed(move || h.lock().unwrap().paste())
            }));
        }
        let me = Arc::new(Inner { is_mac, link, app, clip: Clip::new(files.clone()), files, sound, capture, here, away: AtomicU32::new(0), other: Mutex::default(), asked: Mutex::default(), ready: AtomicBool::new(false), present: AtomicBool::new(true), other_present: AtomicBool::new(true), other_asleep: AtomicBool::new(false) });
        me.reload();
        let m = me.clone();
        thread::Builder::new().name("input".into()).spawn(move || m.forward(input))?;
        let m = me.clone();
        thread::Builder::new().name("presence".into()).spawn(move || {
            loop {
                m.check_presence();
                let visited = m.here.lock().unwrap().visit.is_some();
                thread::sleep(Duration::from_millis(if visited { 500 } else { 1500 }));
            }
        })?;
        // The system waits for this to return before it sleeps, so the farewell still gets out.
        let m = me.clone();
        platform::watch_sleep(move || m.check_presence());
        Ok(Desk(me))
    }
}

impl<A: Actor, S: Sound> Inner<A, S> {
    fn cfg(&self) -> Config {
        self.app.upgrade().map(|a| a.config()).unwrap_or_default()
    }

    fn refresh(&self) {
        if let Some(a) = self.app.upgrade() {
            a.refresh_tray();
        }
    }

    fn send(&self, m: Msg) {
        self.link.with(|c, _, _| c.send(CH_INPUT, &m));
    }

    /// The setting says where the Mac sits, so from the Mac it is the other way round.
    fn reload(&self) {
        let cfg = self.cfg();
        let edge = if self.is_mac { cfg.side.opposite() } else { cfg.side };
        self.capture.reload(&cfg, edge);
    }

    /// Tells the connection whether a delay would be noticed.
    fn update_active(&self) {
        let on = self.away.load(SeqCst) != 0 || self.here.lock().unwrap().visit.is_some();
        self.link.with(|c, now, _| c.set_active(on, now));
        platform::precise_timers(on);
    }

    fn report(&self) {
        let input_ok = self.here.lock().unwrap().actor.allowed();
        self.send(Msg::Health { input_ok, audio: self.sound.health() });
    }

    /// Whether our mouse may go to the other laptop.
    fn update_allowed(&self) {
        self.capture.allow(self.ready.load(SeqCst) && self.other_present.load(SeqCst));
    }

    /// Notices when this laptop is closed, asleep or locked. Looking costs a few microseconds.
    ///
    /// A Mac that is closed or asleep pauses altogether: no connection, no sound, no answers, not even
    /// when macOS wakes up for a moment in the night. Locked Windows only sends the visitor home,
    /// because sound may go on.
    fn check_presence(&self) {
        let now = self.here.lock().unwrap().actor.present();
        if now == self.present.swap(now, SeqCst) {
            return;
        }
        if !now {
            self.go_back(None);
            self.capture.come_back(None, None);
        }
        if self.is_mac {
            log!("{}", if now { "awake again" } else { "closed or going to sleep: pausing" });
            self.link.with(|c, t, out| c.set_asleep(!now, t, out));
        } else {
            self.send(Msg::Present(now));
        }
        self.refresh();
    }

    // ---- This laptop's input goes to the other one ----

    fn forward(&self, input: mpsc::Receiver<Captured>) {
        platform::raise_thread_priority();
        let mut epoch = 0;
        for i in input {
            match i {
                Captured::Move => {
                    let (x, y) = self.capture.travel();
                    self.link.with(|c, _, _| c.set_mouse(epoch, x, y));
                }
                Captured::Key { code, down, repeat } => self.send(Msg::Key { epoch, code, down, repeat }),
                Captured::Button { button, down, x, y } => self.send(Msg::Button { epoch, button, down, x, y }),
                Captured::Wheel { dx, dy } => self.send(Msg::Wheel { epoch, dx, dy }),
                Captured::Enter { epoch: e, side, pos } => {
                    epoch = e;
                    // Our own mouse takes over from the other laptop's.
                    let ended = self.here.lock().unwrap().leave();
                    if let Some(v) = ended {
                        self.send(Msg::Leave { epoch: v, pos: None });
                    }
                    self.away.store(e, SeqCst);
                    self.update_active();
                    self.send(Msg::Enter { epoch, side, pos });
                    self.share_clipboard();
                }
                Captured::Exit { epoch: e } => {
                    self.send(Msg::Exit { epoch: e });
                    let _ = self.away.compare_exchange(e, 0, SeqCst, SeqCst);
                    self.update_active();
                    self.refresh();
                }
                Captured::Resumed => self.link.with(|c, now, _| c.retry_now(now)),
                Captured::Locked => self.go_back(None),
                Captured::Permitted => {
                    self.report();
                    self.refresh();
                }
            }
        }
    }

    // ---- The other laptop's input arrives here ----

    fn share_clipboard(&self) {
        if self.cfg().clipboard {
            self.clip.send_if_changed(&self.link);
        }
        self.refresh();
    }

    /// Ends the other laptop's visit from our side.
    fn go_back(&self, pos: Option<u16>) {
        let left = {
            let mut h = self.here.lock().unwrap();
            if let (true, true, Some(rest)) = (A::KEEPS_PLACE, pos.is_some(), h.visit.as_ref().map(|v| v.rest)) {
                // Pushed out over the edge: the pointer returns to where that push began.
                h.actor.move_to(rest, 0.0, 0.0);
            }
            h.leave()
        };
        if let Some(epoch) = left {
            self.send(Msg::Leave { epoch, pos });
            self.update_active();
            self.share_clipboard();
        }
    }

    fn on_enter(&self, epoch: u32, side: Side, pos: Option<u16>) {
        let refuse = || self.send(Msg::Leave { epoch, pos: None });
        if self.away.load(SeqCst) != 0 {
            // Both went to each other at the same moment. Windows keeps its turn, the Mac gives way.
            if !self.is_mac {
                return refuse();
            }
            self.away.store(0, SeqCst);
            self.capture.come_back(None, None);
        }
        let present = self.here.lock().unwrap().actor.present();
        if !present {
            refuse();
            return self.check_presence();
        }
        {
            let mut h = self.here.lock().unwrap();
            if h.actor.allowed() {
                h.enter(epoch, side, pos);
            } else {
                // The mouse must not vanish into a laptop that ignores it.
                let mut asked = self.asked.lock().unwrap();
                if asked.is_none_or(|t| t.elapsed() > Duration::from_secs(20)) {
                    *asked = Some(Instant::now());
                    log!("sent the mouse back: no permission to control this laptop yet");
                    h.actor.ask_permission();
                }
                drop((h, asked));
                refuse();
                return self.report();
            }
        }
        self.update_active();
        self.report();
        self.refresh();
    }

    fn on_msg(&self, m: Msg) {
        match m {
            Msg::Enter { epoch, side, pos } => self.on_enter(epoch, side, pos),
            Msg::Exit { epoch } => {
                let mut h = self.here.lock().unwrap();
                if h.visit.as_ref().is_some_and(|v| v.epoch == epoch) {
                    h.leave();
                    drop(h);
                    self.update_active();
                    self.share_clipboard();
                }
            }
            Msg::Leave { epoch, pos } => {
                let _ = self.away.compare_exchange(epoch, 0, SeqCst, SeqCst);
                self.capture.come_back(Some(epoch), pos);
            }
            Msg::Key { epoch, code, down, repeat } => {
                let mut h = self.here.lock().unwrap();
                let h = &mut *h;
                let Some(v) = h.visit.as_mut().filter(|v| v.epoch == epoch) else { return };
                if self.is_mac && code == V && down && !repeat {
                    let cmd_only = !v.keys.is_empty() && v.keys.iter().all(|k| [CMD, RIGHT_CMD].contains(k));
                    let here = self.here.clone();
                    v.pasting = cmd_only && self.files.paste_pressed(move || here.lock().unwrap().paste());
                }
                if v.pasting && code == V {
                    v.pasting = down;
                    return;
                }
                let changed = if down { v.keys.insert(code) } else { v.keys.remove(&code) };
                if changed || (down && repeat) {
                    h.actor.key(code, down, repeat);
                }
            }
            Msg::Button { epoch, button, down, x, y } => {
                let mut h = self.here.lock().unwrap();
                let h = &mut *h;
                if let Some(pos) = h.travel(epoch, x, y) {
                    // Clicked while already past the edge: the pointer is on its way out.
                    if let Some(v) = &mut h.visit {
                        v.pos = edge::arrival(&v.screens, v.exit, pos, 0.0);
                    }
                }
                let Some(v) = h.visit.as_mut().filter(|v| v.epoch == epoch) else { return };
                let changed = if down { v.buttons.insert(button) } else { v.buttons.remove(&button) };
                if changed {
                    h.actor.button(v.pos, button, down);
                }
            }
            Msg::Wheel { epoch, dx, dy } => {
                let mut h = self.here.lock().unwrap();
                if h.visit.as_ref().is_some_and(|v| v.epoch == epoch) {
                    h.actor.wheel(dx, dy);
                }
            }
            Msg::Side(side) => {
                if let Some(a) = self.app.upgrade()
                    && let Err(e) = a.set_side(side)
                {
                    log!("{e:#}");
                }
                self.reload();
                // Only a version that sends this can be controlled from here.
                self.ready.store(true, SeqCst);
                self.update_allowed();
                self.refresh();
            }
            Msg::Present(on) => {
                self.other_present.store(on, SeqCst);
                self.update_allowed();
                if !on {
                    self.away.store(0, SeqCst);
                    self.capture.come_back(None, None);
                }
                self.refresh();
            }
            Msg::AudioWanted { on } => {
                if on { self.sound.start(&self.link, self.cfg().mute_mac) } else { self.sound.stop() }
                self.report();
            }
            Msg::Health { input_ok, audio } => {
                *self.other.lock().unwrap() = Some((input_ok, audio));
                self.refresh();
            }
            m => self.clip.receive(m, self.cfg().clipboard),
        }
    }

    fn ask_for_sound(&self) {
        if !self.is_mac {
            self.send(Msg::AudioWanted { on: self.cfg().audio });
        }
    }

    /// Everything back to normal on this laptop, whatever happened to the connection.
    fn let_go(&self) {
        self.here.lock().unwrap().leave();
        self.capture.come_back(None, None);
    }
}

impl<A: Actor, S: Sound> Role for Desk<A, S> {
    fn event(&self, e: Event) {
        let me = &self.0;
        match e {
            Event::Mouse(m) => {
                let left = me.here.lock().unwrap().travel(m.epoch, m.x, m.y);
                if left.is_some() {
                    me.go_back(left);
                }
            }
            Event::Audio(a) => {
                let ask = me.sound.packet(&a);
                if !ask.is_empty() {
                    me.link.with(|c, now, out| c.nack(ask, now, out));
                }
            }
            Event::Msg(m) => me.on_msg(m),
            Event::Up { .. } => {
                me.files.set_up(true);
                me.other_present.store(true, SeqCst);
                me.other_asleep.store(false, SeqCst);
                me.report();
                me.send(Msg::Present(me.present.load(SeqCst)));
                if !me.is_mac {
                    me.send(Msg::Side(me.cfg().side));
                    me.ready.store(true, SeqCst);
                    me.update_allowed();
                }
                me.ask_for_sound();
            }
            Event::Stall => me.let_go(),
            Event::Down(why) => {
                me.other_asleep.store(why == ASLEEP, SeqCst);
                me.ready.store(false, SeqCst);
                me.update_allowed();
                me.files.set_up(false);
                me.let_go();
                me.clip.reset();
                me.sound.stop();
                *me.other.lock().unwrap() = None;
            }
            _ => {}
        }
    }

    fn command(&self, r: &Request) -> Result<String> {
        let me = &self.0;
        match r {
            Request::Switch => {
                if !me.link.with(|c, _, _| c.is_up()) {
                    if me.other_asleep.load(SeqCst) {
                        bail!("The other laptop is asleep. Bridge connects by itself when it wakes.");
                    }
                    bail!("The other laptop is not connected. `bridge doctor` helps to find out why.");
                }
                let visited = me.here.lock().unwrap().visit.is_some();
                if visited {
                    me.go_back(None);
                } else if !me.capture.away() && !me.other_present.load(SeqCst) {
                    bail!("The other laptop is locked, so the mouse stays here.");
                } else {
                    me.capture.switch();
                }
            }
            Request::Side(side) => {
                me.reload();
                me.send(Msg::Side(*side));
            }
            Request::Audio(_) => me.ask_for_sound(),
            Request::Volume(v) => me.sound.set_volume(*v),
            Request::Pause(true) => self.shutdown(),
            Request::Paste(folder) => return me.files.paste_into(folder.clone()),
            Request::PasteHere => me.files.paste_here()?,
            Request::CancelFiles => me.files.cancel()?,
            _ => {}
        }
        Ok(String::new())
    }

    fn status(&self, s: &mut Status) {
        let me = &self.0;
        s.away = me.away.load(SeqCst) != 0;
        s.other_asleep = me.other_asleep.load(SeqCst);
        s.other_closed = !me.other_present.load(SeqCst);
        s.files = me.files.status();
        s.pasteable = me.files.pasteable();
        s.notes.extend(me.capture.note());
        {
            let h = me.here.lock().unwrap();
            s.visited = h.visit.is_some();
            s.input_ok = h.actor.allowed();
        }
        if let Some((ok, audio)) = me.other.lock().unwrap().clone() {
            s.other_input_ok = Some(ok);
            s.mac_audio = audio;
        }
        if me.is_mac {
            s.mac_audio = me.sound.health();
        }
        me.sound.status(s);
    }

    fn shutdown(&self) {
        let me = &self.0;
        #[cfg(windows)]
        platform::remote_files::withdraw();
        let busy = me.capture.away() || me.here.lock().unwrap().visit.is_some();
        me.go_back(None);
        me.let_go();
        me.sound.stop();
        if busy {
            // Let the farewell reach the other laptop before the connection closes.
            thread::sleep(Duration::from_millis(60));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        log: Vec<String>,
        at: Point,
        frozen: bool,
    }

    impl Actor for Fake {
        const IS_MAC: bool = true;
        fn screens(&self) -> Vec<Rect> {
            vec![Rect { l: 0.0, t: 0.0, r: 1500.0, b: 1000.0 }]
        }
        fn pointer(&self) -> Point {
            self.at
        }
        fn move_to(&mut self, p: Point, _: f64, _: f64) {
            if !self.frozen {
                self.at = p;
            }
        }
        fn button(&mut self, at: Point, b: u8, down: bool) {
            self.log.push(format!("b{b}{}@{},{}", if down { "+" } else { "-" }, at.0, at.1));
        }
        fn wheel(&mut self, _: i32, _: i32) {}
        fn key(&mut self, k: u16, down: bool, _: bool) {
            self.log.push(format!("k{k}{}", if down { "+" } else { "-" }));
        }
        fn wake(&mut self) {}
        fn allowed(&self) -> bool {
            true
        }
        fn present(&self) -> bool {
            true
        }
    }

    fn visited() -> Visited<Fake> {
        Visited { actor: Fake::default(), visit: None }
    }

    #[test]
    fn pointer_follows_and_leaves_where_it_came_in() {
        let mut s = visited();
        s.enter(1, Side::Right, None);
        assert_eq!(s.actor.at, (750.0, 500.0));
        s.enter(1, Side::Right, Some(32768));
        assert_eq!((s.actor.at.0, s.actor.at.1.round()), (5.0, 500.0));
        assert_eq!(s.travel(1, 100, 50), None);
        assert_eq!(s.travel(1, 100, 50), None, "same totals mean no movement");
        assert_eq!((s.actor.at.0, s.actor.at.1.round()), (105.0, 550.0));
        assert_eq!(s.travel(2, 900, 900), None, "another visit's movement");
        assert_eq!(s.travel(1, 100, 5000), None);
        assert_eq!(s.actor.at.1, 999.0, "stops at the bottom");
        assert!(s.travel(1, -900, 4600).is_some());
    }

    #[test]
    fn a_laptop_that_ignores_us_cannot_hold_the_mouse() {
        let pause = |s: &mut Visited<Fake>| s.visit.as_mut().unwrap().last -= Duration::from_secs(1);
        let mut s = visited();
        s.actor.frozen = true;
        s.enter(1, Side::Right, None);
        // 750 pixels to the edge, in short strokes with pauses.
        let left = (1..=20).find(|i| {
            pause(&mut s);
            s.travel(1, -50 * i, 0).is_some()
        });
        assert_eq!(left, Some(16));

        // A pointer that does obey is followed when the laptop's own mouse moves it.
        let mut s = visited();
        s.enter(1, Side::Right, None);
        s.actor.at = (20.0, 300.0);
        pause(&mut s);
        assert_eq!(s.travel(1, 10, 0), None);
        assert_eq!(s.actor.at, (30.0, 300.0));
    }

    #[test]
    fn dragging_does_not_leave_and_leaving_releases() {
        let mut s = visited();
        s.enter(1, Side::Right, Some(0));
        let v = s.visit.as_mut().unwrap();
        v.buttons.insert(0);
        v.keys.extend([55, 8]);
        assert_eq!(s.travel(1, -500, 10), None);
        assert_eq!(s.actor.at, (0.0, 10.0));
        assert_eq!(s.leave(), Some(1));
        assert_eq!(s.actor.log, ["b0-@0,10", "k8-", "k55-"]);
        assert_eq!(s.leave(), None);
        assert_eq!(s.actor.log.len(), 3);
    }
}
