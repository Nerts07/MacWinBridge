//! Catches the Mac's trackpad, mouse and keyboard with an event tap, which sees every event before
//! any program does and can hold it back.
//!
//! macOS switches a tap off when it answers too slowly, so the callback only does arithmetic. If
//! this program ends, the tap ends with it and the Mac behaves as if it had never been there.
use super::input::{OURS, allowed, modifier_flag, screens};
use crate::config::Config;
use crate::edge::{self, Rect};
use crate::input::{Capture, Captured, Fate, Keys};
use crate::keymap::{self, CAPS, MEDIA, ToWindows};
use crate::log;
use crate::net::wire::Side;
use anyhow::Result;
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSEvent;
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, CGPoint, kCFRunLoopCommonModes};
use objc2_core_graphics::*;
use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::*};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

/// The B key.
const B: u16 = 11;
/// The V key.
const V: u16 = 9;
const FN: u16 = 63;
/// "System defined" events carry the media keys. Core Graphics has no name for them.
const SYSTEM: CGEventType = CGEventType(14);
const MEDIA_SUBTYPE: i16 = 8;

type OnPaste = Box<dyn Fn() -> bool + Send + Sync>;

struct State {
    tx: mpsc::Sender<Captured>,
    edge: Side,
    corner: f64,
    speed: f64,
    scroll: f64,
    windows: ToWindows,
    screens: Vec<Rect>,
    looked: Instant,

    away: bool,
    epoch: u32,
    travel: (f64, f64),
    /// Where the pointer was before it went to Windows. It waits there, hidden.
    home: CGPoint,
    keys: Keys<u16>,
    buttons_there: u8,
    wheel_rest: (f64, f64),
    /// Bridge is pasting; the V key's repeats and release vanish.
    pasting: bool,
}

pub struct Hooks {
    st: Mutex<State>,
    allowed: AtomicBool,
    x: AtomicI32,
    y: AtomicI32,
    moved: AtomicBool,
    on_paste: OnceLock<OnPaste>,
}

impl Hooks {
    pub fn start(tx: mpsc::Sender<Captured>) -> Result<Arc<Hooks>> {
        let st = State {
            tx,
            edge: Side::Left,
            corner: 0.0,
            speed: 1.0,
            scroll: 1.0,
            windows: ToWindows::default(),
            screens: vec![],
            looked: Instant::now(),
            away: false,
            epoch: 0,
            travel: (0.0, 0.0),
            home: CGPoint::new(0.0, 0.0),
            keys: Keys::default(),
            buttons_there: 0,
            wheel_rest: (0.0, 0.0),
            pasting: false,
        };
        let h = Arc::new(Hooks { st: Mutex::new(st), allowed: AtomicBool::new(false), x: AtomicI32::new(0), y: AtomicI32::new(0), moved: AtomicBool::new(false), on_paste: OnceLock::new() });
        let me = h.clone();
        thread::Builder::new().name("input hooks".into()).spawn(move || me.run())?;
        Ok(h)
    }

    /// Keeps a tap alive for as long as the program runs.
    fn run(self: Arc<Self>) {
        super::raise_thread_priority();
        allow_hiding_the_pointer();
        let mut asked_to_listen = false;
        loop {
            if !allowed() {
                thread::sleep(Duration::from_secs(1));
                continue;
            }
            let Some(tap) = self.make_tap() else {
                // Usually the permission above covers this too, but not on every version of macOS.
                if !std::mem::replace(&mut asked_to_listen, true) {
                    log!("macOS does not let Bridge see input yet; asking for Input Monitoring");
                    CGRequestListenEventAccess();
                }
                thread::sleep(Duration::from_secs(2));
                continue;
            };
            let Some(source) = CFMachPort::new_run_loop_source(None, Some(&tap), 0) else { return };
            let Some(here) = CFRunLoop::current() else { return };
            here.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
            log!("mouse and keyboard are ready");
            self.st.lock().unwrap().send(Captured::Permitted);
            // Asleep unless something happens. The pauses are for noticing that the tap has died.
            while CFMachPort::is_valid(&tap) && allowed() {
                CFRunLoop::run_in_mode(unsafe { objc2_core_foundation::kCFRunLoopDefaultMode }, 5.0, false);
                if !CGEvent::tap_is_enabled(&tap) {
                    CGEvent::tap_enable(&tap, true);
                }
            }
            log!("macOS took the permission for mouse and keyboard away");
            self.come_back(None, None);
            here.remove_source(Some(&source), unsafe { kCFRunLoopCommonModes });
            CFMachPort::invalidate(&tap);
            self.st.lock().unwrap().send(Captured::Permitted);
        }
    }

    fn make_tap(self: &Arc<Self>) -> Option<CFRetained<CFMachPort>> {
        use CGEventType as T;
        let kinds = [T::LeftMouseDown, T::LeftMouseUp, T::RightMouseDown, T::RightMouseUp, T::OtherMouseDown, T::OtherMouseUp, T::MouseMoved, T::LeftMouseDragged, T::RightMouseDragged, T::OtherMouseDragged, T::ScrollWheel, T::KeyDown, T::KeyUp, T::FlagsChanged, SYSTEM];
        let mask = kinds.iter().fold(0u64, |m, k| m | 1 << k.0);
        // `self` lives as long as the program, so the pointer stays valid.
        let me = Arc::as_ptr(self) as *mut c_void;
        unsafe { CGEvent::tap_create(CGEventTapLocation::SessionEventTap, CGEventTapPlacement::HeadInsertEventTap, CGEventTapOptions::Default, mask, Some(on_event), me) }
    }

    fn enter(&self, st: &mut State, pos: Option<u16>) -> bool {
        if st.away || !self.allowed.load(Relaxed) {
            return false;
        }
        let p = CGEvent::location(CGEvent::new(None).as_deref());
        st.home = p;
        st.travel = (0.0, 0.0);
        st.wheel_rest = (0.0, 0.0);
        st.buttons_there = 0;
        st.windows.reset();
        self.x.store(0, SeqCst);
        self.y.store(0, SeqCst);
        st.keys.entered(|code| CGEventSource::key_state(CGEventSourceStateID::CombinedSessionState, code as u16));
        // 0 means "any stay" in `come_back`.
        st.epoch = st.epoch.wrapping_add(1).max(1);
        st.away = true;
        CGDisplayHideCursor(CGMainDisplayID());
        st.send(Captured::Enter { epoch: st.epoch, side: st.edge, pos });
        true
    }

    fn exit(&self, st: &mut State, pos: Option<u16>) {
        if !std::mem::take(&mut st.away) {
            return;
        }
        st.send(Captured::Exit { epoch: st.epoch });
        let p = match pos {
            Some(p) => {
                let p = edge::arrival(&screens(), st.edge, p, 5.0);
                CGPoint::new(p.0, p.1)
            }
            None => st.home,
        };
        CGWarpMouseCursorPosition(p);
        CGDisplayShowCursor(CGMainDisplayID());
    }

    /// Returns true if the Mac must not see the event.
    fn event(&self, kind: CGEventType, e: &CGEvent) -> bool {
        let mut st = self.st.lock().unwrap();
        let st = &mut *st;
        let int = |f| CGEvent::integer_value_field(Some(e), f);
        let float = |f| CGEvent::double_value_field(Some(e), f);
        match kind {
            CGEventType::MouseMoved | CGEventType::LeftMouseDragged | CGEventType::RightMouseDragged | CGEventType::OtherMouseDragged => {
                let (dx, dy) = (float(CGEventField::MouseEventDeltaX), float(CGEventField::MouseEventDeltaY));
                if st.away {
                    st.travel.0 += dx * st.speed;
                    st.travel.1 += dy * st.speed;
                    self.x.store(st.travel.0.round() as i64 as i32, SeqCst);
                    self.y.store(st.travel.1.round() as i64 as i32, SeqCst);
                    if !self.moved.swap(true, SeqCst) {
                        st.send(Captured::Move);
                    }
                    // The pointer moves even though nobody sees the event. Put it back.
                    CGWarpMouseCursorPosition(st.home);
                    return true;
                }
                // Dragging has other event types, so no button is held here.
                kind == CGEventType::MouseMoved && self.allowed.load(Relaxed) && self.crossed(st, CGEvent::location(Some(e)), dx, dy)
            }
            CGEventType::ScrollWheel => {
                if st.away {
                    let smooth = int(CGEventField::ScrollWheelEventIsContinuous) != 0;
                    let (up, left) = if smooth {
                        // Pixels. 60 of them are about one notch of a wheel, see `MacInput::wheel`.
                        (int(CGEventField::ScrollWheelEventPointDeltaAxis1) as f64 * 2.0, int(CGEventField::ScrollWheelEventPointDeltaAxis2) as f64 * 2.0)
                    } else {
                        (int(CGEventField::ScrollWheelEventDeltaAxis1) as f64 * 120.0, int(CGEventField::ScrollWheelEventDeltaAxis2) as f64 * 120.0)
                    };
                    let step = |d: f64, rest: &mut f64| {
                        *rest += d;
                        let whole = rest.trunc();
                        *rest -= whole;
                        whole as i32
                    };
                    let dy = step(up * st.scroll, &mut st.wheel_rest.1);
                    let dx = step(-left * st.scroll, &mut st.wheel_rest.0);
                    if (dx, dy) != (0, 0) {
                        st.mouse_with_command();
                        st.send(Captured::Wheel { dx, dy });
                    }
                }
                st.away
            }
            CGEventType::LeftMouseDown => self.button(st, 0, true),
            CGEventType::LeftMouseUp => self.button(st, 0, false),
            CGEventType::RightMouseDown => self.button(st, 1, true),
            CGEventType::RightMouseUp => self.button(st, 1, false),
            CGEventType::OtherMouseDown => self.button(st, int(CGEventField::MouseEventButtonNumber) as u8, true),
            CGEventType::OtherMouseUp => self.button(st, int(CGEventField::MouseEventButtonNumber) as u8, false),
            CGEventType::KeyDown => self.key(st, int(CGEventField::KeyboardEventKeycode) as u16, true, int(CGEventField::KeyboardEventAutorepeat) != 0),
            CGEventType::KeyUp => self.key(st, int(CGEventField::KeyboardEventKeycode) as u16, false, false),
            CGEventType::FlagsChanged => {
                let code = int(CGEventField::KeyboardEventKeycode) as u16;
                if code == CAPS {
                    // Reported once per press, not when it is released.
                    if st.away && let Some(code) = st.windows.code(CAPS) {
                        st.send(Captured::Key { code, down: true, repeat: false });
                        st.send(Captured::Key { code, down: false, repeat: false });
                    }
                    return st.away;
                }
                // The low bits tell left from right, and so whether it is this key that is down.
                let Some(bit) = modifier_flag(code).map(|f| f & 0xFFFF) else { return st.away && code == FN };
                self.key(st, code, CGEvent::flags(Some(e)).0 & bit != 0, false)
            }
            SYSTEM => self.media(st, e),
            _ => false,
        }
    }

    /// Did this movement push over the edge that leads to Windows?
    fn crossed(&self, st: &mut State, at: CGPoint, dx: f64, dy: f64) -> bool {
        if st.screens.is_empty() || st.looked.elapsed() > Duration::from_secs(3) {
            st.screens = screens();
            st.looked = Instant::now();
        }
        // Only when the pointer is already at the edge and pushed further.
        let at_edge = |s: &Rect| match st.edge {
            Side::Left => at.x < s.l + 1.5,
            Side::Right => at.x > s.r - 2.5,
            Side::Top => at.y < s.t + 1.5,
            Side::Bottom => at.y > s.b - 2.5,
        };
        let p = edge::clamp(&st.screens, (at.x, at.y));
        if !st.screens.iter().any(|s| s.contains(p) && at_edge(s)) {
            return false;
        }
        match edge::crossing(&st.screens, p, (p.0 + dx, p.1 + dy), st.edge, st.corner) {
            Some(pos) => self.enter(st, Some(pos)),
            None => false,
        }
    }

    fn button(&self, st: &mut State, button: u8, down: bool) -> bool {
        let bit = 1u8 << (button & 7);
        if down && st.away {
            st.buttons_there |= bit;
        } else if !down && st.buttons_there & bit != 0 {
            st.buttons_there &= !bit;
            if !st.away {
                return true; // Pressed on Windows, which has already let go.
            }
        } else {
            return false;
        }
        if down {
            st.mouse_with_command();
        }
        let (x, y) = (self.x.load(SeqCst), self.y.load(SeqCst));
        st.send(Captured::Button { button, down, x, y });
        true
    }

    fn key(&self, st: &mut State, code: u16, down: bool, repeat: bool) -> bool {
        let held = |a: u16, b: u16| st.keys.is_down(a) || st.keys.is_down(b);
        let (control, option) = (held(keymap::CONTROL, keymap::RIGHT_CONTROL), held(keymap::OPTION, keymap::RIGHT_OPTION));
        let (cmd, shift) = (held(keymap::CMD, keymap::RIGHT_CMD), held(keymap::SHIFT, keymap::RIGHT_SHIFT));
        if code == B && down && !repeat && control && option {
            if st.away {
                self.exit(st, None);
                st.keys.eat(code);
                return true;
            }
            if self.enter(st, None) {
                st.keys.eat(code);
                return true;
            }
        }
        if code == V && !st.away {
            if down && !repeat {
                st.pasting = cmd && !control && !option && !shift && self.on_paste.get().is_some_and(|f| f());
            }
            if st.pasting {
                st.pasting = down;
                return true;
            }
        }
        let fate = if down { st.keys.down(code, code as u32, st.away, false) } else { st.keys.up(code, st.away) };
        if let Fate::Send { repeat } = fate {
            for p in st.windows.key(code, down, repeat) {
                st.press(p);
            }
        }
        fate != Fate::Local
    }

    fn media(&self, st: &mut State, e: &CGEvent) -> bool {
        if !st.away {
            return false;
        }
        autoreleasepool(|_| {
            let Some(n) = NSEvent::eventWithCGEvent(e).filter(|n| n.subtype().0 == MEDIA_SUBTYPE) else { return false };
            let data = n.data1();
            let (key, state) = (MEDIA + ((data >> 16) & 0xFF) as u16, (data >> 8) & 0xFF);
            // Brightness and the like stay on the Mac.
            let Some(code) = st.windows.code(key) else { return false };
            st.send(Captured::Key { code, down: state == 0xA, repeat: data & 1 != 0 });
            true
        })
    }
}

impl State {
    fn press(&self, (code, down, repeat): keymap::Press) {
        self.send(Captured::Key { code, down, repeat });
    }

    fn mouse_with_command(&mut self) {
        for p in self.windows.mouse() {
            self.press(p);
        }
    }

    fn send(&self, c: Captured) {
        let _ = self.tx.send(c);
    }
}

impl Capture for Hooks {
    fn allow(&self, on: bool) {
        self.allowed.store(on, Relaxed);
    }

    fn away(&self) -> bool {
        self.st.lock().unwrap().away
    }

    fn travel(&self) -> (i32, i32) {
        // Reset first: a movement right after this raises a new notice.
        self.moved.store(false, SeqCst);
        (self.x.load(SeqCst), self.y.load(SeqCst))
    }

    fn switch(&self) {
        let mut st = self.st.lock().unwrap();
        if st.away {
            self.exit(&mut st, None);
        } else if allowed() {
            self.enter(&mut st, None);
        }
    }

    fn come_back(&self, epoch: Option<u32>, pos: Option<u16>) {
        let mut st = self.st.lock().unwrap();
        if epoch.is_none_or(|e| e == st.epoch) {
            self.exit(&mut st, pos);
        }
    }

    fn reload(&self, cfg: &Config, edge: Side) {
        let mut st = self.st.lock().unwrap();
        st.edge = edge;
        st.corner = cfg.corner as f64;
        st.speed = cfg.mouse_speed;
        st.scroll = cfg.scroll_speed;
    }

    fn on_paste(&self, f: OnPaste) {
        let _ = self.on_paste.set(f);
    }
}

unsafe extern "C-unwind" fn on_event(_: CGEventTapProxy, kind: CGEventType, e: NonNull<CGEvent>, me: *mut c_void) -> *mut CGEvent {
    let (me, event) = unsafe { (&*(me as *const Hooks), e.as_ref()) };
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        // The run loop switches the tap on again. Until then this Mac must work normally.
        me.come_back(None, None);
        if let Some(l) = CFRunLoop::current() {
            l.stop();
        }
        return e.as_ptr();
    }
    // What Bridge itself does for the other laptop passes through here as well.
    let ours = CGEvent::integer_value_field(Some(event), CGEventField::EventSourceUserData) == OURS;
    if !ours && me.event(kind, event) { ptr::null_mut() } else { e.as_ptr() }
}

/// Only the program in front may normally hide the pointer. This setting has no official name, but
/// every program of this kind relies on it; without it the pointer merely stays visible.
fn allow_hiding_the_pointer() {
    use objc2_core_foundation::{CFBoolean, CFString};
    type Connection = unsafe extern "C" fn() -> i32;
    type SetProperty = unsafe extern "C" fn(i32, i32, *const CFString, *const CFBoolean) -> i32;
    unsafe {
        let find = |name: &std::ffi::CStr| libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr());
        let (connection, set) = (find(c"_CGSDefaultConnection"), find(c"CGSSetConnectionProperty"));
        if connection.is_null() || set.is_null() {
            log!("the pointer stays visible while Windows is controlled");
            return;
        }
        let connection = std::mem::transmute::<*mut c_void, Connection>(connection)();
        let set = std::mem::transmute::<*mut c_void, SetProperty>(set);
        let name = CFString::from_static_str("SetsCursorInBackground");
        set(connection, connection, &*name, CFBoolean::new(true));
        // How long the pointer rests after it was put back. Zero would make it jitter.
        if let Some(s) = CGEventSource::new(CGEventSourceStateID::CombinedSessionState) {
            CGEventSource::set_local_events_suppression_interval(Some(&s), 0.05);
            std::mem::forget(s);
        }
    }
}
