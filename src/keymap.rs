//! Physical Windows keys (set 1 scan codes) to Mac virtual key codes, and back.
//!
//! Keys map by position, so the controlled laptop's own keyboard layout decides what is typed.
//! That goes for the modifiers too: Ctrl is Control, Win is Option, and Alt is Command. The one
//! exception is Command on a Mac keyboard, see `ToWindows`.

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

/// Volume keys: they stay on Windows, because that is where the sound comes out.
pub fn stays_local(scan: u16, ext: bool) -> bool {
    ext && matches!(scan, 0x20 | 0x2E | 0x30)
}

pub fn to_mac(scan: u16, ext: bool) -> Option<u16> {
    Some(if ext {
        match scan {
            0x1C => 76,
            0x1D => RIGHT_CONTROL,
            0x35 => 75,
            0x37 => 105, // Print Screen: F13
            0x38 => RIGHT_CMD,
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
            0x5B => OPTION,
            0x5C => RIGHT_OPTION,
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
            0x1D => CONTROL,
            0x38 => CMD,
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
fn to_windows() -> std::collections::HashMap<u16, u16> {
    let mut m = std::collections::HashMap::new();
    for (ext, flag) in [(false, 0), (true, EXTENDED)] {
        for scan in 1..0x80 {
            if let Some(mac) = to_mac(scan, ext) {
                m.insert(mac, scan | flag);
            }
        }
    }
    // Apple's keyboards call their track keys "fast" and "rewind".
    for (mac, scan) in [(MEDIA, 0x30), (MEDIA + 1, 0x2E), (MEDIA + 7, 0x20), (MEDIA + 19, 0x19), (MEDIA + 20, 0x10)] {
        m.insert(mac, scan | EXTENDED);
    }
    m
}

const WIN_CTRL: u16 = 0x1D;
const WIN_ALT: u16 = 0x38;

/// Turns what is typed on a Mac keyboard into Windows keys.
///
/// Command has two meanings there: with Tab it switches programs, which is Alt on Windows, and with
/// everything else it is what Ctrl is on Windows (Command+C, Command+V). Which one it is shows only
/// with the next key, so nothing is sent before that.
pub struct ToWindows {
    codes: std::collections::HashMap<u16, u16>,
    /// Command keys that are down.
    held: Vec<u16>,
    /// What Command currently is on Windows.
    acting: Option<u16>,
}

/// Windows key code, down, repeat.
pub type Press = (u16, bool, bool);

impl Default for ToWindows {
    fn default() -> Self {
        ToWindows { codes: to_windows(), held: vec![], acting: None }
    }
}

impl ToWindows {
    pub fn code(&self, mac: u16) -> Option<u16> {
        self.codes.get(&mac).copied()
    }

    pub fn key(&mut self, mac: u16, down: bool, repeat: bool) -> Vec<Press> {
        if mac == CMD || mac == RIGHT_CMD {
            self.held.retain(|k| *k != mac);
            if down {
                self.held.push(mac);
            }
            let ended = if self.held.is_empty() { self.acting.take() } else { None };
            return ended.map(|k| (k, false, false)).into_iter().collect();
        }
        let Some(code) = self.code(mac) else { return vec![] };
        let mut out = vec![];
        if down && !self.held.is_empty() && !is_modifier(mac, true) {
            const TAB: u16 = 48;
            const F4: u16 = 118;
            // Arrows, Return and Escape belong to the list of programs while that is open.
            const IN_THE_LIST: [u16; 6] = [123, 124, 125, 126, 36, 53];
            let alt = mac == TAB || mac == F4 || (self.acting == Some(WIN_ALT) && IN_THE_LIST.contains(&mac));
            out = self.act_as(if alt { WIN_ALT } else { WIN_CTRL });
        }
        out.push((code, down, repeat));
        out
    }

    /// Before a click or the wheel: Command+click selects several, like Ctrl+click.
    pub fn mouse(&mut self) -> Vec<Press> {
        if self.held.is_empty() { vec![] } else { self.act_as(WIN_CTRL) }
    }

    fn act_as(&mut self, code: u16) -> Vec<Press> {
        let before = self.acting.replace(code);
        if before == Some(code) {
            return vec![];
        }
        before.map(|k| (k, false, false)).into_iter().chain([(code, true, false)]).collect()
    }

    /// At the start of every stay on Windows.
    pub fn reset(&mut self) {
        self.held.clear();
        self.acting = None;
    }
}

pub fn is_modifier(code: u16, mac: bool) -> bool {
    if mac { (54..=62).contains(&code) } else { [0x1D, 0x11D, 0x2A, 0x36, 0x38, 0x138, 0x15B, 0x15C].contains(&code) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn well_known_keys() {
        let m = to_mac;
        for (scan, mac) in [(0x01, 53), (0x02, 18), (0x0B, 29), (0x0E, 51), (0x0F, 48), (0x10, 12), (0x1C, 36), (0x1E, 0), (0x2C, 6), (0x2D, 7), (0x2E, 8), (0x2F, 9), (0x32, 46), (0x35, 44), (0x36, 60), (0x39, 49), (0x3B, 122), (0x44, 109), (0x47, 89), (0x53, 65), (0x56, 10), (0x57, 103), (0x58, 111)] {
            assert_eq!(m(scan, false), Some(mac), "scan {scan:#x}");
        }
        assert_eq!(m(0x48, true), Some(126));
        assert_eq!(m(0x54, false), None);
        assert_eq!(m(0xFF, false), None);
    }

    #[test]
    fn modifiers() {
        for (scan, ext, mac) in [(0x1D, false, CONTROL), (0x5B, true, OPTION), (0x38, false, CMD), (0x1D, true, RIGHT_CONTROL), (0x5C, true, RIGHT_OPTION), (0x38, true, RIGHT_CMD)] {
            assert_eq!(to_mac(scan, ext), Some(mac));
        }
    }

    #[test]
    fn there_and_back() {
        let w = to_windows();
        for (mac, scan) in [(CMD, 0x38), (CONTROL, 0x1D), (OPTION, 0x15B), (SHIFT, 0x2A), (8, 0x2E), (123, 0x14B), (36, 0x1C), (76, 0x11C), (51, 0x0E), (117, 0x153), (122, 0x3B), (MEDIA_PLAY, 0x122), (MEDIA, 0x130)] {
            assert_eq!(w.get(&mac), Some(&scan), "Mac key {mac}");
        }
        for (mac, scan) in &w {
            if *mac < MEDIA {
                assert_eq!(to_mac(scan & 0xFF, scan & EXTENDED != 0), Some(*mac));
            }
        }
        // Every letter, digit and arrow of a Mac keyboard has a counterpart.
        assert!((0..=50).filter(|k| ![10, 52].contains(k)).all(|k| w.contains_key(&k)));
    }

    #[test]
    fn no_two_keys_collide() {
        let mut seen = std::collections::HashMap::new();
        for ext in [false, true] {
            for scan in 0..0x80 {
                if let Some(k) = to_mac(scan, ext) {
                    assert_eq!(seen.insert(k, (scan, ext)), None, "Mac key {k}");
                }
            }
        }
    }

    #[test]
    fn command_means_ctrl_or_alt() {
        let mut k = ToWindows::default();
        let mut press = |mac, down| k.key(mac, down, false).into_iter().map(|(c, d, _)| (c, d)).collect::<Vec<_>>();
        const C: u16 = 0x2E;
        const TAB: u16 = 0x0F;
        // Command+C, then Command+V without letting go in between.
        assert_eq!(press(CMD, true), []);
        assert_eq!(press(8, true), [(WIN_CTRL, true), (C, true)]);
        assert_eq!(press(8, false), [(C, false)]);
        assert_eq!(press(9, true), [(0x2F, true)]);
        assert_eq!(press(9, false), [(0x2F, false)]);
        // On to the list of programs, a step back in it, and a choice.
        assert_eq!(press(48, true), [(WIN_CTRL, false), (WIN_ALT, true), (TAB, true)]);
        assert_eq!(press(48, false), [(TAB, false)]);
        assert_eq!(press(123, true), [(0x14B, true)]);
        assert_eq!(press(CMD, false), [(WIN_ALT, false)]);
        // Tapped alone it does nothing, where Alt would open a menu.
        assert_eq!((press(CMD, true), press(CMD, false)), (vec![], vec![]));
        // Shift stays Shift, and Control is Ctrl as always.
        assert_eq!((press(CMD, true), press(SHIFT, true)), (vec![], vec![(0x2A, true)]));
        assert_eq!(press(6, true), [(WIN_CTRL, true), (0x2C, true)]);
        assert_eq!((press(CMD, false), press(CONTROL, true)), (vec![(WIN_CTRL, false)], vec![(0x1D, true)]));
        k.key(CMD, true, false);
        assert_eq!(k.mouse(), [(WIN_CTRL, true, false)]);
        assert_eq!(k.mouse(), []);
        k.reset();
        assert_eq!(k.mouse(), []);
    }
}
