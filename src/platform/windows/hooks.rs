//! Catches the mouse and keyboard. One thread owns all of it: the hooks, the edge detection and a
//! hidden window that hears about screen changes, locking and waking up.
//!
//! Windows waits for a hook before it moves the pointer, so callbacks only do arithmetic and hand
//! the result to another thread.
use super::inject::OURS;
use crate::config::Config;
use crate::edge::{self, Rect};
use crate::input::{Capture, Captured, Fate, Keys};
use crate::keymap;
use crate::net::wire::Side;
use anyhow::{Context, Result, anyhow};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering::*};
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
use windows::Win32::Security::TOKEN_QUERY;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::*;
use windows::Win32::System::RemoteDesktop::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, w};

/// Standing still for this long makes a place the one to come back to.
const RESTING: Duration = Duration::from_millis(400);

const SWITCH: u32 = WM_APP + 1;
const COME_BACK: u32 = WM_APP + 2;
const RELOAD: u32 = WM_APP + 3;

static THREAD: AtomicU32 = AtomicU32::new(0);
static ALLOWED: AtomicBool = AtomicBool::new(false);
static AWAY: AtomicBool = AtomicBool::new(false);
/// An administrator window was in front, which Windows shields from programs like this one.
static BLOCKED: AtomicBool = AtomicBool::new(false);
static LOCKED: AtomicBool = AtomicBool::new(false);
static X: AtomicI32 = AtomicI32::new(0);
static Y: AtomicI32 = AtomicI32::new(0);
static MOVED: AtomicBool = AtomicBool::new(false);
static SETTINGS: Mutex<Option<(Config, Side)>> = Mutex::new(None);
/// Where the pointer belongs while it is parked.
static HOME: Mutex<(i32, i32)> = Mutex::new((0, 0));
static SCREENS: Mutex<Vec<Rect>> = Mutex::new(Vec::new());

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

type KeyId = (u16, bool);

struct State {
    tx: mpsc::Sender<Captured>,
    window: HWND,
    hooks: Vec<HHOOK>,
    screens: Vec<Rect>,
    side: Side,
    corner: f64,
    speed: f64,
    scroll: f64,

    away: bool,
    epoch: u32,
    travel: (f64, f64),
    /// Where the pointer was before it went to the Mac. That is where it comes back.
    home: POINT,
    /// Where the pointer last rested, that is, before the current movement began.
    rest: POINT,
    last_move: Instant,
    /// Tagged with the virtual key.
    keys: Keys<KeyId>,
    buttons_here: u8,
    buttons_there: u8,
    wheel_rest: (f64, f64),
}

// ---- Interface for other threads ----

/// Handle to the one thread that does it all.
pub struct Hooks;

impl Hooks {
    pub fn start(tx: mpsc::Sender<Captured>) -> Result<Hooks> {
        let (ready_tx, ready) = mpsc::channel();
        thread::Builder::new().name("input hooks".into()).spawn(move || match setup(tx) {
            Ok(()) => {
                let _ = ready_tx.send(Ok(()));
                run();
            }
            Err(e) => drop(ready_tx.send(Err(e))),
        })?;
        ready.recv().map_err(|_| anyhow!("input thread ended"))??;
        Ok(Hooks)
    }
}

impl Capture for Hooks {
    fn allow(&self, on: bool) {
        ALLOWED.store(on, Relaxed);
    }

    fn away(&self) -> bool {
        AWAY.load(Relaxed)
    }

    fn travel(&self) -> (i32, i32) {
        // Reset first: a movement right after this raises a new notice.
        MOVED.store(false, SeqCst);
        (X.load(SeqCst), Y.load(SeqCst))
    }

    fn switch(&self) {
        post(SWITCH, 0, 0);
    }

    fn come_back(&self, epoch: Option<u32>, _: Option<u16>) {
        post(COME_BACK, epoch.map_or(0, |e| e as usize), 0);
    }

    fn reload(&self, cfg: &Config, edge: Side) {
        *SETTINGS.lock().unwrap() = Some((cfg.clone(), edge));
        post(RELOAD, 0, 0);
    }

    fn note(&self) -> Option<String> {
        BLOCKED.load(Relaxed).then(|| "Did not switch: an administrator window was active, and Windows hides its keys. Click another window first.".into())
    }
}

pub fn screens() -> Vec<Rect> {
    SCREENS.lock().unwrap().clone()
}

/// The pointer, or where it belongs while it is parked.
pub fn pointer() -> (i32, i32) {
    if AWAY.load(SeqCst) {
        return *HOME.lock().unwrap();
    }
    let mut p = POINT::default();
    let _ = unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

pub fn locked() -> bool {
    LOCKED.load(Relaxed)
}

fn post(msg: u32, w: usize, l: isize) {
    let _ = unsafe { PostThreadMessageW(THREAD.load(Relaxed), msg, WPARAM(w), LPARAM(l)) };
}

// ---- The thread ----

fn setup(tx: mpsc::Sender<Captured>) -> Result<()> {
    unsafe {
        THREAD.store(GetCurrentThreadId(), Relaxed);
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL)?;
        let module = GetModuleHandleW(None)?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: module.into(),
            lpszClassName: w!("BridgeInput"),
            ..Default::default()
        };
        RegisterClassExW(&class);
        let window = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("BridgeInput"), w!("Bridge"), WS_POPUP, 0, 0, 0, 0, None, None, Some(module.into()), None)?;
        let _ = WTSRegisterSessionNotification(window, NOTIFY_FOR_THIS_SESSION);
        let mut s = State {
            tx,
            window,
            hooks: vec![],
            screens: vec![],
            side: Side::Right,
            corner: 0.0,
            speed: 1.0,
            scroll: 1.0,
            away: false,
            epoch: 0,
            travel: (0.0, 0.0),
            home: POINT::default(),
            rest: POINT::default(),
            last_move: Instant::now(),
            keys: Keys::default(),
            buttons_here: 0,
            buttons_there: 0,
            wheel_rest: (0.0, 0.0),
        };
        s.reload();
        s.find_screens();
        s.hook().context("Windows refused the input hooks")?;
        STATE.set(Some(s));
    }
    Ok(())
}

fn run() {
    let mut m = MSG::default();
    while unsafe { GetMessageW(&mut m, None, 0, 0) }.0 > 0 {
        if m.hwnd.is_invalid() {
            with_state(|s| match m.message {
                SWITCH if s.away => s.exit(),
                SWITCH => {
                    s.enter(None);
                }
                COME_BACK if s.away && (m.wParam.0 == 0 || m.wParam.0 == s.epoch as usize) => s.exit(),
                RELOAD => s.reload(),
                _ => {}
            });
        }
        unsafe { DispatchMessageW(&m) };
    }
}

/// Windows may call back into this thread while it is inside one of its functions. Such a nested
/// call gets `None` and lets the event pass.
fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok()?.as_mut().map(f))
}

unsafe extern "system" fn window_proc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_DISPLAYCHANGE => {
            with_state(State::find_screens);
        }
        WM_WTSSESSION_CHANGE if w.0 as u32 == WTS_SESSION_LOCK => {
            LOCKED.store(true, Relaxed);
            with_state(|s| {
                if s.away {
                    s.exit();
                }
                s.send(Captured::Locked);
            });
        }
        WM_WTSSESSION_CHANGE if w.0 as u32 == WTS_SESSION_UNLOCK => {
            LOCKED.store(false, Relaxed);
            with_state(State::refresh);
        }
        WM_POWERBROADCAST if w.0 as u32 == PBT_APMRESUMEAUTOMATIC => {
            with_state(State::refresh);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(h, msg, w, l) }
}

unsafe extern "system" fn mouse_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let e = unsafe { &*(l.0 as *const MSLLHOOKSTRUCT) };
        if e.dwExtraInfo != OURS && with_state(|s| s.mouse(w.0 as u32, e)) == Some(true) {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, w, l) }
}

unsafe extern "system" fn key_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let e = unsafe { &*(l.0 as *const KBDLLHOOKSTRUCT) };
        if e.dwExtraInfo != OURS && with_state(|s| s.key(e)) == Some(true) {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, w, l) }
}

impl State {
    fn send(&self, i: Captured) {
        let _ = self.tx.send(i);
    }

    fn reload(&mut self) {
        if let Some((c, edge)) = SETTINGS.lock().unwrap().as_ref() {
            self.side = *edge;
            self.corner = c.corner as f64;
            self.speed = c.mouse_speed;
            self.scroll = c.scroll_speed;
        }
    }

    fn hook(&mut self) -> windows::core::Result<()> {
        unsafe {
            for h in self.hooks.drain(..) {
                let _ = UnhookWindowsHookEx(h);
            }
            let module = GetModuleHandleW(None)?;
            self.hooks.push(SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(module.into()), 0)?);
            self.hooks.push(SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_proc), Some(module.into()), 0)?);
        }
        Ok(())
    }

    /// After sleep or the lock screen: key releases were missed, and hooks may have been dropped.
    fn refresh(&mut self) {
        self.keys.clear();
        self.buttons_here = 0;
        self.buttons_there = 0;
        self.find_screens();
        if let Err(e) = self.hook() {
            crate::log!("cannot restore the input hooks: {e}");
        }
        self.send(Captured::Resumed);
    }

    fn find_screens(&mut self) {
        unsafe extern "system" fn add(_: HMONITOR, _: HDC, r: *mut RECT, list: LPARAM) -> BOOL {
            let (r, list) = unsafe { (&*r, &mut *(list.0 as *mut Vec<Rect>)) };
            list.push(Rect { l: r.left as f64, t: r.top as f64, r: r.right as f64, b: r.bottom as f64 });
            true.into()
        }
        let mut v: Vec<Rect> = vec![];
        let _ = unsafe { EnumDisplayMonitors(None, None, Some(add), LPARAM(&raw mut v as isize)) };
        if !v.is_empty() {
            *SCREENS.lock().unwrap() = v.clone();
            self.screens = v;
        }
    }

    /// Hands mouse and keyboard to the Mac. False if that is not possible now.
    fn enter(&mut self, pos: Option<u16>) -> bool {
        if self.away || !ALLOWED.load(Relaxed) {
            return false;
        }
        let blocked = admin_window_in_front() && !unsafe { SetForegroundWindow(self.window) }.as_bool();
        if BLOCKED.swap(blocked, Relaxed) != blocked && blocked {
            crate::log!("not switching: an administrator window is active");
        }
        if blocked {
            return false;
        }
        unsafe {
            let _ = GetCursorPos(&mut self.home);
            if pos.is_some() {
                // Pushed over the edge. The user was working where that push began, not at the edge.
                let p = edge::clamp(&self.screens, (self.rest.x as f64, self.rest.y as f64));
                self.home = POINT { x: p.0 as i32, y: p.1 as i32 };
            }
            *HOME.lock().unwrap() = (self.home.x, self.home.y);
            // Out of the way in the last pixel, where the arrow is not visible.
            let last = self.screens.iter().copied().max_by(|a, b| (a.r + a.b).total_cmp(&(b.r + b.b)));
            if let Some(r) = last {
                let _ = SetCursorPos(r.r as i32 - 1, r.b as i32 - 1);
            }
            SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
            self.keys.entered(|vk| GetAsyncKeyState(vk as i32) < 0);
        }
        self.buttons_there = 0;
        self.travel = (0.0, 0.0);
        self.wheel_rest = (0.0, 0.0);
        X.store(0, SeqCst);
        Y.store(0, SeqCst);
        // 0 means "any visit" in COME_BACK.
        self.epoch = self.epoch.wrapping_add(1).max(1);
        self.away = true;
        AWAY.store(true, Relaxed);
        self.send(Captured::Enter { epoch: self.epoch, side: self.side, pos });
        true
    }

    /// The pointer goes on where it was, however the user came back.
    fn exit(&mut self) {
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
            let _ = SetCursorPos(self.home.x, self.home.y);
        }
        self.away = false;
        self.last_move = Instant::now();
        self.rest = self.home;
        // After the pointer is in place, so that `pointer` never reports the parking spot.
        AWAY.store(false, SeqCst);
        self.send(Captured::Exit { epoch: self.epoch });
    }

    /// Returns true if Windows must not see the event.
    fn mouse(&mut self, msg: u32, e: &MSLLHOOKSTRUCT) -> bool {
        let high = (e.mouseData >> 16) as i16;
        let (button, down) = match msg {
            WM_MOUSEMOVE => return self.moved(e.pt),
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                if self.away {
                    let d = high as f64 * self.scroll;
                    let rest = &mut self.wheel_rest;
                    if msg == WM_MOUSEWHEEL { rest.1 += d } else { rest.0 += d }
                    let (dx, dy) = (rest.0.trunc(), rest.1.trunc());
                    *rest = (rest.0 - dx, rest.1 - dy);
                    self.send(Captured::Wheel { dx: dx as i32, dy: dy as i32 });
                }
                return self.away;
            }
            WM_LBUTTONDOWN => (0, true),
            WM_LBUTTONUP => (0, false),
            WM_RBUTTONDOWN => (1, true),
            WM_RBUTTONUP => (1, false),
            WM_MBUTTONDOWN => (2, true),
            WM_MBUTTONUP => (2, false),
            WM_XBUTTONDOWN => (2 + high as u8, true),
            WM_XBUTTONUP => (2 + high as u8, false),
            _ => return self.away,
        };
        let bit = 1u8 << (button & 7);
        if down {
            if self.away {
                self.buttons_there |= bit;
            } else {
                self.buttons_here |= bit;
                return false;
            }
        } else if self.buttons_there & bit != 0 {
            self.buttons_there &= !bit;
            if !self.away {
                return true; // Pressed on the Mac, which has already let go.
            }
        } else {
            self.buttons_here &= !bit;
            return false;
        }
        let (x, y) = (X.load(SeqCst), Y.load(SeqCst));
        self.send(Captured::Button { button, down, x, y });
        true
    }

    fn moved(&mut self, to: POINT) -> bool {
        if !self.away {
            if self.last_move.elapsed() > RESTING {
                let _ = unsafe { GetCursorPos(&mut self.rest) };
            }
            self.last_move = Instant::now();
        }
        if self.away {
            // The pointer stands still because these events are swallowed, so the difference to it
            // is exactly this movement, with the user's own Windows pointer speed applied.
            let mut at = POINT::default();
            if unsafe { GetCursorPos(&mut at) }.is_ok() {
                self.travel.0 += (to.x - at.x) as f64 * self.speed;
                self.travel.1 += (to.y - at.y) as f64 * self.speed;
                X.store(self.travel.0.round() as i64 as i32, SeqCst);
                Y.store(self.travel.1.round() as i64 as i32, SeqCst);
                if !MOVED.swap(true, SeqCst) {
                    self.send(Captured::Move);
                }
            }
            return true;
        }
        let p = (to.x as f64, to.y as f64);
        if self.buttons_here != 0 || self.screens.iter().any(|s| s.contains(p)) || !ALLOWED.load(Relaxed) {
            return false;
        }
        let mut at = POINT::default();
        if unsafe { GetCursorPos(&mut at) }.is_err() || self.pointer_is_captured() {
            return false;
        }
        match edge::crossing(&self.screens, (at.x as f64, at.y as f64), p, self.side, self.corner) {
            Some(pos) => self.enter(Some(pos)),
            None => false,
        }
    }

    /// Games lock the pointer into their window.
    fn pointer_is_captured(&self) -> bool {
        let mut c = RECT::default();
        if unsafe { GetClipCursor(&mut c) }.is_err() {
            return false;
        }
        let (l, t) = self.screens.iter().fold((0.0f64, 0.0f64), |a, s| (a.0.min(s.l), a.1.min(s.t)));
        let (r, b) = self.screens.iter().fold((0.0f64, 0.0f64), |a, s| (a.0.max(s.r), a.1.max(s.b)));
        c.left as f64 > l || c.top as f64 > t || (c.right as f64) < r || (c.bottom as f64) < b
    }

    fn key(&mut self, e: &KBDLLHOOKSTRUCT) -> bool {
        // Windows invents a left Ctrl in front of AltGr.
        if e.scanCode == 0x21D {
            return self.away;
        }
        let (mut scan, mut ext) = (e.scanCode as u16 & 0xFF, e.flags.contains(LLKHF_EXTENDED));
        if scan == 0 {
            // Typed by software, which often gives no physical key.
            let full = unsafe { MapVirtualKeyW(e.vkCode, MAPVK_VK_TO_VSC_EX) };
            (scan, ext) = (full as u16 & 0xFF, full >> 8 == 0xE0);
        }
        let id = (scan, ext);
        let code = keymap::to_mac(scan, ext);
        let down = !e.flags.contains(LLKHF_UP);

        if down && e.vkCode == 'B' as u32 && !self.keys.is_eaten(id) {
            let held = |k| self.keys.is_down((k, false)) || self.keys.is_down((k, true));
            if held(0x1D) && held(0x38) {
                if self.away {
                    self.exit();
                    self.keys.eat(id);
                    return true;
                }
                if self.enter(None) {
                    self.keys.eat(id);
                    return true;
                }
            }
        }
        let fate = if down { self.keys.down(id, e.vkCode, self.away, keymap::stays_local(scan, ext)) } else { self.keys.up(id, self.away) };
        if let (Fate::Send { repeat }, Some(code)) = (fate, code) {
            self.send(Captured::Key { code, down, repeat });
        }
        fate != Fate::Local
    }
}

/// Windows does not show us keys that go to a window with administrator rights. Switching then
/// would type into that window unseen.
fn admin_window_in_front() -> bool {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
        if pid == 0 {
            return false;
        }
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut token = HANDLE::default();
        let r = OpenProcessToken(p, TOKEN_QUERY, &mut token);
        if r.is_ok() {
            let _ = CloseHandle(token);
        }
        let _ = CloseHandle(p);
        r.is_err()
    }
}
