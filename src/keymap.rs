//! Physical Windows keys (set 1 scan codes) to Mac virtual key codes, and back.
//!
//! Keys map by position, so the controlled laptop's own keyboard layout decides what is typed.
use serde::{Deserialize, Serialize};

pub const MEDIA: u16 = 0x100;
pub const MEDIA_PLAY: u16 = MEDIA + 16;
pub const MEDIA_NEXT: u16 = MEDIA + 17;
pub const MEDIA_PREV: u16 = MEDIA + 18;

pub const CMD: u16 = 55;
pub const RIGHT_CMD: u16 = 54;
pub const SHIFT: u16 = 56;
pub const RIGHT_SHIFT: u16 = 60;
pub const OPTION: u16 = 58;
pub const RIGHT_OPTION: u16 = 61;
pub const CONTROL: u16 = 59;
pub const RIGHT_CONTROL: u16 = 62;
pub const CAPS: u16 = 57;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Shortcuts {
    /// Both habits work on the Mac: Ctrl+C copies, and Alt+Tab switches programs. Ctrl and the left Alt
    /// are Cmd, Win is Control, and the right Alt (AltGr) is Option.
    #[default]
    CtrlIsCmd,
    /// Keys sit where a Mac has them. Alt = Cmd, Win = Option, Ctrl = Control.
    MacPosition,
}

/// Volume keys: they stay on Windows, because that is where the sound comes out.
pub fn stays_local(scan: u16, ext: bool) -> bool {
    ext && matches!(scan, 0x20 | 0x2E | 0x30)
}

pub fn to_mac(scan: u16, ext: bool, shortcuts: Shortcuts) -> Option<u16> {
    let (ctrl, win, alt) = match shortcuts {
        Shortcuts::CtrlIsCmd => ([CMD, RIGHT_CMD], [CONTROL, RIGHT_CONTROL], [RIGHT_CMD, RIGHT_OPTION]),
        Shortcuts::MacPosition => ([CONTROL, RIGHT_CONTROL], [OPTION, RIGHT_OPTION], [CMD, RIGHT_CMD]),
    };
    Some(if ext {
        match scan {
            0x1C => 76,
            0x1D => ctrl[1],
            0x35 => 75,
            0x37 => 105, // Print Screen: F13
            0x38 => alt[1],
            0x45 => 71, // Num Lock: Clear
            0x47 => 115,
            0x48 => 126,
            0x49 => 116,
            0x4B => 123,
            0x4D => 124,
            0x4F => 119,
            0x50 => 125,
            0x51 => 121,
            0x52 => 114, // Insert: Help
            0x53 => 117,
            0x5B => win[0],
            0x5C => win[1],
            0x5D => 110,
            0x10 => MEDIA_PREV,
            0x19 => MEDIA_NEXT,
            0x22 => MEDIA_PLAY,
            _ => return None,
        }
    } else {
        // Index is the scan code; 255 marks keys without a counterpart.
        #[rustfmt::skip]
        const PLAIN: [u8; 0x59] = [
            255, 53, 18, 19, 20, 21, 23, 22, 26, 28, 25, 29, 27, 24, 51, 48, // Esc 1..0 - = Backspace Tab
            12, 13, 14, 15, 17, 16, 32, 34, 31, 35, 33, 30, 36, 255, 0, 1,   // Q..P [ ] Enter Ctrl A S
            2, 3, 5, 4, 38, 40, 37, 41, 39, 50, 56, 42, 6, 7, 8, 9,          // D..L ; ' ` Shift \ Z X C V
            11, 45, 46, 43, 47, 44, 60, 67, 255, 49, 57, 122, 120, 99, 118, 96, // B N M , . / Shift KP* Alt Space Caps F1..F5
            97, 98, 100, 101, 109, 113, 107, 89, 91, 92, 78, 86, 87, 88, 69, 83, // F6..F10 Pause ScrollLock KP7..KP1
            84, 85, 82, 65, 255, 255, 10, 103, 111,                           // KP2 KP3 KP0 KP. - - ISO F11 F12
        ];
        match scan {
            0x1D => ctrl[0],
            0x38 => alt[0],
            _ => match *PLAIN.get(scan as usize)? {
                255 => return None,
                k => k as u16,
            },
        }
    })
}

/// Windows key codes travel as the scan code, plus this for the "extended" keys.
pub const EXTENDED: u16 = 0x100;

/// The same table backwards: Mac key code to Windows scan code. Volume keys go along, because the
/// sound comes out of Windows.
pub fn to_windows(shortcuts: Shortcuts) -> std::collections::HashMap<u16, u16> {
    let mut m = std::collections::HashMap::new();
    for (ext, flag) in [(false, 0), (true, EXTENDED)] {
        for scan in 1..0x80 {
            if let Some(mac) = to_mac(scan, ext, shortcuts) {
                m.insert(mac, scan | flag);
            }
        }
    }
    if shortcuts == Shortcuts::CtrlIsCmd {
        // A Mac keyboard has all its keys, so nothing has to double up in this direction.
        m.insert(OPTION, 0x38);
        m.insert(RIGHT_CMD, 0x1D | EXTENDED);
    }
    // Apple's keyboards call their track keys "fast" and "rewind".
    for (mac, scan) in [(MEDIA, 0x30), (MEDIA + 1, 0x2E), (MEDIA + 7, 0x20), (MEDIA + 19, 0x19), (MEDIA + 20, 0x10)] {
        m.insert(mac, scan | EXTENDED);
    }
    m
}

pub fn is_modifier(code: u16, mac: bool) -> bool {
    if mac { (54..=62).contains(&code) } else { [0x1D, 0x11D, 0x2A, 0x36, 0x38, 0x138, 0x15B, 0x15C].contains(&code) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn well_known_keys() {
        let m = |s, e| to_mac(s, e, Shortcuts::CtrlIsCmd);
        for (scan, mac) in [(0x01, 53), (0x02, 18), (0x0B, 29), (0x0E, 51), (0x0F, 48), (0x10, 12), (0x1C, 36), (0x1E, 0), (0x2C, 6), (0x2D, 7), (0x2E, 8), (0x2F, 9), (0x32, 46), (0x35, 44), (0x36, 60), (0x39, 49), (0x3B, 122), (0x44, 109), (0x47, 89), (0x53, 65), (0x56, 10), (0x57, 103), (0x58, 111)] {
            assert_eq!(m(scan, false), Some(mac), "scan {scan:#x}");
        }
        assert_eq!(m(0x48, true), Some(126));
        assert_eq!(m(0x54, false), None);
        assert_eq!(m(0xFF, false), None);
    }

    #[test]
    fn modifiers() {
        assert_eq!(to_mac(0x1D, false, Shortcuts::CtrlIsCmd), Some(CMD));
        assert_eq!(to_mac(0x38, false, Shortcuts::CtrlIsCmd), Some(RIGHT_CMD));
        assert_eq!(to_mac(0x38, true, Shortcuts::CtrlIsCmd), Some(RIGHT_OPTION));
        assert_eq!(to_mac(0x5B, true, Shortcuts::CtrlIsCmd), Some(CONTROL));
        assert_eq!(to_mac(0x1D, false, Shortcuts::MacPosition), Some(CONTROL));
        assert_eq!(to_mac(0x38, false, Shortcuts::MacPosition), Some(CMD));
        assert_eq!(to_mac(0x38, true, Shortcuts::MacPosition), Some(RIGHT_CMD));
    }

    #[test]
    fn there_and_back() {
        let w = to_windows(Shortcuts::CtrlIsCmd);
        for (mac, scan) in [(CMD, 0x1D), (CONTROL, 0x15B), (OPTION, 0x38), (SHIFT, 0x2A), (8, 0x2E), (123, 0x14B), (36, 0x1C), (76, 0x11C), (51, 0x0E), (117, 0x153), (122, 0x3B), (MEDIA_PLAY, 0x122), (MEDIA, 0x130)] {
            assert_eq!(w.get(&mac), Some(&scan), "Mac key {mac}");
        }
        for (mac, scan) in &w {
            if *mac < MEDIA && *mac != OPTION {
                assert_eq!(to_mac(scan & 0xFF, scan & EXTENDED != 0, Shortcuts::CtrlIsCmd), Some(*mac));
            }
        }
        // Every letter, digit and arrow of a Mac keyboard has a counterpart.
        assert!((0..=50).filter(|k| ![10, 52].contains(k)).all(|k| w.contains_key(&k)));
        assert_eq!(to_windows(Shortcuts::MacPosition)[&CMD], 0x38);
    }

    #[test]
    fn no_two_keys_collide() {
        let mut seen = std::collections::HashMap::new();
        for ext in [false, true] {
            for scan in 0..0x80 {
                // The left Alt shares Cmd with the right Ctrl on purpose.
                if let Some(k) = to_mac(scan, ext, Shortcuts::CtrlIsCmd).filter(|_| (scan, ext) != (0x38, false)) {
                    assert_eq!(seen.insert(k, (scan, ext)), None, "Mac key {k}");
                }
            }
        }
    }
}
