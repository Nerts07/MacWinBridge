//! Moves the Mac's pointer and presses its keys.
use crate::edge::{Point, Rect};
use crate::keymap::*;
use crate::input::Actor;
use anyhow::{Context, Result};
use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFRetained, CFString, CGPoint};
use objc2_core_graphics::*;
use objc2_foundation::NSPoint;
use std::sync::Mutex;
use std::time::Instant;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: *const CFDictionary<CFString, CFBoolean>) -> u8;
    static kAXTrustedCheckOptionPrompt: *const CFString;
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionDeclareUserActivity(name: *const CFString, kind: i32, id: *mut u32) -> i32;
    fn IOServiceMatching(name: *const std::ffi::c_char) -> *mut std::ffi::c_void;
    /// Takes over the dictionary from `IOServiceMatching`.
    fn IOServiceGetMatchingService(port: u32, matching: *mut std::ffi::c_void) -> u32;
    fn IORegistryEntryCreateCFProperty(entry: u32, key: *const CFString, allocator: *const std::ffi::c_void, options: u32) -> *mut CFBoolean;
    fn IOObjectRelease(object: u32) -> i32;
}

pub fn allowed() -> bool {
    unsafe { AXIsProcessTrusted() != 0 }
}

/// False on Macs without a lid.
fn lid_closed() -> bool {
    unsafe {
        let power = IOServiceGetMatchingService(0, IOServiceMatching(c"IOPMrootDomain".as_ptr()));
        if power == 0 {
            return false;
        }
        let key = CFString::from_static_str("AppleClamshellState");
        let state = IORegistryEntryCreateCFProperty(power, &*key, std::ptr::null(), 0);
        IOObjectRelease(power);
        std::ptr::NonNull::new(state).is_some_and(|s| CFRetained::from_raw(s).as_bool())
    }
}

/// When macOS announced that it goes to sleep or shuts down.
static ASLEEP: Mutex<Option<Instant>> = Mutex::new(None);

pub fn set_asleep(on: bool) {
    *ASLEEP.lock().unwrap() = on.then(Instant::now);
}

/// If the news of waking up got lost, or a shutdown was called off, a lit screen counts as awake.
/// Otherwise Bridge would sleep forever.
fn is_asleep() -> bool {
    let mut a = ASLEEP.lock().unwrap();
    if a.is_some_and(|t| t.elapsed().as_secs() >= 15) && !CGDisplayIsAsleep(CGMainDisplayID()) {
        *a = None;
    }
    a.is_some()
}

/// Whether there is a screen to work on. A closed MacBook has one only with an external display. A
/// screen that merely sleeps counts, because the mouse wakes it.
pub fn present() -> bool {
    if is_asleep() {
        return false;
    }
    let mut ids = [0u32; 16];
    let mut n = 0;
    unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) };
    let closed = lid_closed();
    ids[..n as usize].iter().any(|id| !(closed && CGDisplayIsBuiltin(*id)))
}

/// Shows Apple's dialog, and puts Bridge into the Accessibility list.
pub fn ask_for_permission() {
    if allowed() {
        return;
    }
    unsafe {
        let key = &*kAXTrustedCheckOptionPrompt;
        AXIsProcessTrustedWithOptions(&*CFDictionary::from_slices(&[key], &[CFBoolean::new(true)]));
    }
    CGRequestPostEventAccess();
}

/// Marks our own events, so that the capture does not take them for the user's.
pub const OURS: i64 = 0x0B71D6E;

pub fn screens() -> Vec<Rect> {
    let mut ids = [0u32; 16];
    let mut n = 0;
    unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) };
    ids[..n as usize]
        .iter()
        .map(|id| CGDisplayBounds(*id))
        .map(|r| Rect { l: r.origin.x, t: r.origin.y, r: r.origin.x + r.size.width, b: r.origin.y + r.size.height })
        .collect()
}

// Event flags: the general bit plus the bit that tells left from right.
const CAPS_FLAG: u64 = 0x10000;
const FN_FLAG: u64 = 0x800000;
const KEYPAD_FLAG: u64 = 0x200000;

pub fn modifier_flag(code: u16) -> Option<u64> {
    Some(match code {
        CMD => 0x100000 | 0x08,
        RIGHT_CMD => 0x100000 | 0x10,
        SHIFT => 0x20000 | 0x02,
        RIGHT_SHIFT => 0x20000 | 0x04,
        OPTION => 0x80000 | 0x20,
        RIGHT_OPTION => 0x80000 | 0x40,
        CONTROL => 0x40000 | 0x01,
        RIGHT_CONTROL => 0x40000 | 0x2000,
        _ => return None,
    })
}

/// Flags a real keyboard adds by itself. System shortcuts such as Control+arrow need them.
fn key_flags(code: u16) -> u64 {
    match code {
        123..=126 => FN_FLAG | KEYPAD_FLAG,
        // Function keys, Home, End, Page Up, Page Down, forward delete, Help, menu
        96..=101 | 103 | 105 | 107 | 109..=111 | 113..=122 => FN_FLAG,
        65 | 67 | 69 | 71 | 75 | 76 | 78 | 82..=89 | 91 | 92 => KEYPAD_FLAG,
        _ => 0,
    }
}

struct Click {
    button: u8,
    at: Point,
    when: Instant,
    count: i64,
}

pub struct MacInput {
    source: CFRetained<CGEventSource>,
    /// Modifiers held down through us.
    held: Vec<u16>,
    caps: bool,
    buttons: Vec<u8>,
    click: Option<Click>,
    activity: u32,
    wheel_rest: (f64, f64),
}

// All access goes through one lock, see `desk::Visited`.
unsafe impl Send for MacInput {}

impl MacInput {
    pub fn new() -> Result<Self> {
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState).context("macOS gives no event source")?;
        // By default the Mac's own mouse and keyboard would be deaf for 0.25 s after each of our events.
        CGEventSource::set_local_events_suppression_interval(Some(&source), 0.0);
        CGEventSource::set_user_data(Some(&source), OURS);
        Ok(MacInput { source, held: vec![], caps: false, buttons: vec![], click: None, activity: 0, wheel_rest: (0.0, 0.0) })
    }

    fn flags(&self) -> CGEventFlags {
        let caps = if self.caps { CAPS_FLAG } else { 0 };
        CGEventFlags(self.held.iter().filter_map(|c| modifier_flag(*c)).fold(caps, |a, f| a | f))
    }

    fn post(&self, e: &CGEvent) {
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(e));
    }

    /// Play, next and previous are not keys to macOS but "system defined" events.
    fn media(&self, code: u16, down: bool) {
        let key = (code - MEDIA) as isize;
        let state: isize = if down { 0xA } else { 0xB };
        autoreleasepool(|_| {
            let e = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
                NSEventType::SystemDefined,
                NSPoint::new(0.0, 0.0),
                NSEventModifierFlags((state as usize) << 8),
                0.0,
                0,
                None,
                8,
                (key << 16) | (state << 8),
                -1,
            );
            if let Some(e) = e.and_then(|e| e.CGEvent()) {
                self.post(&e);
            }
        });
    }
}

fn cg(p: Point) -> CGPoint {
    CGPoint::new(p.0, p.1)
}

fn mouse_button(b: u8) -> CGMouseButton {
    // Beyond the first two, the number is what counts: 2 middle, 3 back, 4 forward.
    CGMouseButton(b as u32)
}

impl Actor for MacInput {
    const IS_MAC: bool = true;

    fn screens(&self) -> Vec<Rect> {
        screens()
    }

    fn pointer(&self) -> Point {
        let p = CGEvent::location(CGEvent::new(None).as_deref());
        (p.x, p.y)
    }

    fn move_to(&mut self, p: Point, dx: f64, dy: f64) {
        let (kind, button) = match self.buttons.first() {
            None => (CGEventType::MouseMoved, 0),
            Some(0) => (CGEventType::LeftMouseDragged, 0),
            Some(1) => (CGEventType::RightMouseDragged, 1),
            Some(b) => (CGEventType::OtherMouseDragged, *b),
        };
        let Some(e) = CGEvent::new_mouse_event(Some(&self.source), kind, cg(p), mouse_button(button)) else { return };
        // Games and 3D programs read the movement, not the position.
        CGEvent::set_integer_value_field(Some(&e), CGEventField::MouseEventDeltaX, dx as i64);
        CGEvent::set_integer_value_field(Some(&e), CGEventField::MouseEventDeltaY, dy as i64);
        CGEvent::set_flags(Some(&e), self.flags());
        self.post(&e);
    }

    fn button(&mut self, at: Point, button: u8, down: bool) {
        if down {
            // macOS leaves counting double and triple clicks to whoever makes the event.
            let count = match &self.click {
                Some(c) if c.button == button && c.when.elapsed().as_secs_f64() < NSEvent::doubleClickInterval() && (c.at.0 - at.0).abs() < 4.0 && (c.at.1 - at.1).abs() < 4.0 => c.count + 1,
                _ => 1,
            };
            self.click = Some(Click { button, at, when: Instant::now(), count });
            self.buttons.push(button);
        } else {
            self.buttons.retain(|b| *b != button);
        }
        let kind = match (button, down) {
            (0, true) => CGEventType::LeftMouseDown,
            (0, false) => CGEventType::LeftMouseUp,
            (1, true) => CGEventType::RightMouseDown,
            (1, false) => CGEventType::RightMouseUp,
            (_, true) => CGEventType::OtherMouseDown,
            (_, false) => CGEventType::OtherMouseUp,
        };
        let Some(e) = CGEvent::new_mouse_event(Some(&self.source), kind, cg(at), mouse_button(button)) else { return };
        let count = self.click.as_ref().filter(|c| c.button == button).map_or(1, |c| c.count);
        CGEvent::set_integer_value_field(Some(&e), CGEventField::MouseEventClickState, count);
        CGEvent::set_flags(Some(&e), self.flags());
        self.post(&e);
    }

    fn wheel(&mut self, dx: i32, dy: i32) {
        // One notch (120) scrolls about as far as it does on Windows.
        const PIXELS_PER_NOTCH: f64 = 60.0;
        let step = |d: i32, rest: &mut f64| {
            *rest += d as f64 * PIXELS_PER_NOTCH / 120.0;
            let whole = rest.trunc();
            *rest -= whole;
            whole as i32
        };
        let y = step(dy, &mut self.wheel_rest.1);
        let x = step(dx, &mut self.wheel_rest.0);
        if (x, y) == (0, 0) {
            return;
        }
        // To macOS, positive means left.
        let Some(e) = CGEvent::new_scroll_wheel_event2(Some(&self.source), CGScrollEventUnit::Pixel, 2, y, -x, 0) else { return };
        CGEvent::set_flags(Some(&e), self.flags());
        self.post(&e);
    }

    fn key(&mut self, code: u16, down: bool, repeat: bool) {
        if code >= MEDIA {
            return self.media(code, down);
        }
        let modifier = modifier_flag(code).is_some();
        if modifier || code == CAPS {
            if repeat {
                return;
            }
            if code == CAPS {
                self.caps ^= down;
            } else if down {
                self.held.push(code);
            } else {
                self.held.retain(|c| *c != code);
            }
        }
        let Some(e) = CGEvent::new_keyboard_event(Some(&self.source), code, down) else { return };
        if modifier || code == CAPS {
            CGEvent::set_type(Some(&e), CGEventType::FlagsChanged);
        } else if repeat {
            CGEvent::set_integer_value_field(Some(&e), CGEventField::KeyboardEventAutorepeat, 1);
        }
        CGEvent::set_flags(Some(&e), CGEventFlags(self.flags().0 | key_flags(code)));
        self.post(&e);
    }

    fn wake(&mut self) {
        let name = CFString::from_static_str("Bridge: controlled from another laptop");
        unsafe { IOPMAssertionDeclareUserActivity(&*name, 0, &mut self.activity) };
    }

    fn allowed(&self) -> bool {
        allowed()
    }

    fn present(&self) -> bool {
        present()
    }

    fn ask_permission(&self) {
        ask_for_permission();
        // The dialog appears only once, so also show the place where it can be switched on.
        let page = "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
        let _ = std::process::Command::new("/usr/bin/open").arg(page).spawn();
    }
}
