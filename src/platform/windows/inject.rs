//! Moves the Windows pointer and presses Windows keys for the Mac.
use super::hooks;
use crate::edge::{Point, Rect};
use crate::input::Actor;
use crate::keymap::EXTENDED;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, XBUTTON1, XBUTTON2};

/// Marks our own events, so that the hooks do not take them for the user's.
pub const OURS: usize = 0x0B71D6E;

pub struct WinActor;

fn send(i: INPUT) {
    unsafe { SendInput(&[i], size_of::<INPUT>() as i32) };
}

fn mouse(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) {
    send(INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: OURS } } });
}

/// Windows wants positions as 0..=65535 across all screens together. Aiming at the middle of the
/// pixel makes rounding hit exactly it.
fn absolute(v: f64, from: f64, to: f64) -> i32 {
    ((v.floor() - from + 0.5) * 65536.0 / (to - from)).floor() as i32
}

impl Actor for WinActor {
    const IS_MAC: bool = false;

    fn screens(&self) -> Vec<Rect> {
        hooks::screens()
    }

    fn pointer(&self) -> Point {
        let mut p = POINT::default();
        let _ = unsafe { GetCursorPos(&mut p) };
        (p.x as f64, p.y as f64)
    }

    fn move_to(&mut self, p: Point, _: f64, _: f64) {
        let s = hooks::screens();
        let (l, t) = s.iter().fold((f64::MAX, f64::MAX), |a, s| (a.0.min(s.l), a.1.min(s.t)));
        let (r, b) = s.iter().fold((f64::MIN, f64::MIN), |a, s| (a.0.max(s.r), a.1.max(s.b)));
        mouse(absolute(p.0, l, r), absolute(p.1, t, b), 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK);
    }

    fn button(&mut self, _: Point, button: u8, down: bool) {
        // Windows has already been told where the pointer is, and counts double clicks itself.
        let (flags, data) = match (button, down) {
            (0, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (0, false) => (MOUSEEVENTF_LEFTUP, 0),
            (1, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (1, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (2, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (2, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (3 | 4, _) => (if down { MOUSEEVENTF_XDOWN } else { MOUSEEVENTF_XUP }, if button == 3 { XBUTTON1 } else { XBUTTON2 } as i32),
            _ => return,
        };
        mouse(0, 0, data, flags);
    }

    fn wheel(&mut self, dx: i32, dy: i32) {
        if dy != 0 {
            mouse(0, 0, dy, MOUSEEVENTF_WHEEL);
        }
        if dx != 0 {
            mouse(0, 0, dx, MOUSEEVENTF_HWHEEL);
        }
    }

    fn key(&mut self, code: u16, down: bool, _: bool) {
        let mut flags = KEYEVENTF_SCANCODE;
        if code & EXTENDED != 0 {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !down {
            flags |= KEYEVENTF_KEYUP;
        }
        send(INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: code & 0xFF, dwFlags: flags, time: 0, dwExtraInfo: OURS } } });
    }

    /// Our events count as activity, which is all it takes.
    fn wake(&mut self) {}

    fn allowed(&self) -> bool {
        true
    }

    fn present(&self) -> bool {
        !hooks::locked()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pixel_can_be_hit() {
        // How Windows turns the value back into a pixel.
        for (from, to) in [(0.0, 1920.0), (-2560.0, 1920.0), (0.0, 1080.0), (0.0, 5760.0)] {
            for px in from as i32..to as i32 {
                let v = absolute(px as f64, from, to) as i64;
                assert!((0..=65535).contains(&v));
                assert_eq!((v * (to - from) as i64 / 65536) as i32 + from as i32, px);
            }
        }
    }
}
