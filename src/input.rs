//! Mouse and keyboard, as both laptops see them: catching input here, and acting on input from there.
use crate::config::Config;
use crate::edge::{Point, Rect};
use crate::net::wire::Side;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;

/// What the capture reports. Between `Enter` and `Exit`, input belongs to the other laptop.
#[derive(Debug, PartialEq)]
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub enum Captured {
    /// `side` is where the other laptop sits. `pos` is `None` for the hotkey or a command.
    Enter { epoch: u32, side: Side, pos: Option<u16> },
    Exit { epoch: u32 },
    /// `Capture::travel` changed. Sent once until it is read, however fast the mouse reports.
    Move,
    Button { button: u8, down: bool, x: i32, y: i32 },
    Wheel { dx: i32, dy: i32 },
    Key { code: u16, down: bool, repeat: bool },
    /// This laptop woke up or was unlocked.
    Resumed,
    /// This laptop was locked.
    Locked,
    /// The system now lets us see and control input.
    Permitted,
}

/// Catches the mouse and keyboard of this laptop.
pub trait Capture: Send + Sync + 'static {
    /// Whether going to the other laptop makes sense right now.
    fn allow(&self, on: bool);
    /// Input is going to the other laptop.
    fn away(&self) -> bool;
    /// Mouse movement since `Enter`.
    fn travel(&self) -> (i32, i32);
    /// Go to the other laptop, or come back.
    fn switch(&self);
    /// Back to this laptop: at `pos` along the edge if the pointer was pushed over it, else where it was.
    /// `epoch` guards against ending a newer stay; `None` ends any.
    fn come_back(&self, epoch: Option<u32>, pos: Option<u16>);
    /// `edge` is the side of this laptop where the other one sits.
    fn reload(&self, cfg: &Config, edge: Side);
    /// Something the user should know, for `bridge status`.
    fn note(&self) -> Option<String> {
        None
    }
    /// Asked when paste is pressed on this laptop's own keyboard. True: Bridge does it, hide the key.
    fn on_paste(&self, _: Box<dyn Fn() -> bool + Send + Sync>) {}
}

/// Acts on this laptop as if someone used its mouse and keyboard.
pub trait Actor: Send + 'static {
    /// Which kind of key codes it takes.
    const IS_MAC: bool;
    /// When the other laptop takes over by hotkey, the pointer stays where it is instead of going to the
    /// middle of the screen.
    const KEEPS_PLACE: bool = false;
    fn screens(&self) -> Vec<Rect>;
    fn pointer(&self) -> Point;
    fn move_to(&mut self, p: Point, dx: f64, dy: f64);
    fn button(&mut self, at: Point, button: u8, down: bool);
    /// 120 units per wheel notch, positive is up and right.
    fn wheel(&mut self, dx: i32, dy: i32);
    fn key(&mut self, code: u16, down: bool, repeat: bool);
    /// Someone is here: light up the screen, do not start the screen saver.
    fn wake(&mut self);
    /// Whether the system lets us control it.
    fn allowed(&self) -> bool;
    /// Whether there is a screen to work on: not with the lid closed, for example.
    fn present(&self) -> bool;
    /// Help the user to allow it.
    fn ask_permission(&self) {}
}

/// What to do with a key event.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Fate {
    /// This laptop gets it.
    Local,
    /// Nobody gets it.
    Hide,
    /// The other laptop gets it.
    Send { repeat: bool },
}

/// Remembers where each key went down, so that its release goes to the same laptop. Otherwise a
/// switch in the middle of a key press would leave a key stuck on one of them.
pub struct Keys<K> {
    here: HashMap<K, u32>,
    there: HashSet<K>,
    /// Used up by the hotkey: repeats and release vanish.
    eaten: HashSet<K>,
}

impl<K> Default for Keys<K> {
    fn default() -> Self {
        Keys { here: HashMap::new(), there: HashSet::new(), eaten: HashSet::new() }
    }
}

impl<K: Eq + Hash + Copy> Keys<K> {
    /// `tag` comes back in `entered`. `stays` marks keys that always belong to this laptop.
    pub fn down(&mut self, k: K, tag: u32, away: bool, stays: bool) -> Fate {
        if self.eaten.contains(&k) || (!away && self.there.contains(&k)) || (away && !stays && self.here.contains_key(&k)) {
            return Fate::Hide;
        }
        if away && !stays {
            return Fate::Send { repeat: !self.there.insert(k) };
        }
        self.here.insert(k, tag);
        Fate::Local
    }

    pub fn up(&mut self, k: K, away: bool) -> Fate {
        if self.eaten.remove(&k) {
            Fate::Hide
        } else if self.here.remove(&k).is_some() {
            Fate::Local
        } else if self.there.remove(&k) {
            if away { Fate::Send { repeat: false } } else { Fate::Hide }
        } else {
            Fate::Local
        }
    }

    pub fn eat(&mut self, k: K) {
        self.here.remove(&k);
        self.there.remove(&k);
        self.eaten.insert(k);
    }

    pub fn is_down(&self, k: K) -> bool {
        self.here.contains_key(&k) || self.there.contains(&k)
    }

    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn is_eaten(&self, k: K) -> bool {
        self.eaten.contains(&k)
    }

    /// Going to the other laptop. Releases can be missed, for example while the screen was locked,
    /// so only keys that are really still down count.
    pub fn entered(&mut self, still_down: impl Fn(u32) -> bool) {
        self.here.retain(|_, tag| still_down(*tag));
        self.there.clear();
    }

    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub fn clear(&mut self) {
        *self = Keys::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEND: Fate = Fate::Send { repeat: false };

    #[test]
    fn a_release_follows_its_press() {
        let mut k = Keys::default();
        // Held while switching: the release belongs here, repeats go nowhere.
        assert_eq!(k.down('a', 0, false, false), Fate::Local);
        k.entered(|_| true);
        assert_eq!(k.down('a', 0, true, false), Fate::Hide);
        assert_eq!(k.up('a', true), Fate::Local);
        assert_eq!(k.down('a', 0, true, false), SEND);
        assert_eq!(k.down('a', 0, true, false), Fate::Send { repeat: true });
        // Held while coming back: this laptop never sees it.
        assert_eq!(k.down('a', 0, false, false), Fate::Hide);
        assert_eq!(k.up('a', false), Fate::Hide);
        assert_eq!(k.down('a', 0, false, false), Fate::Local);
    }

    #[test]
    fn the_hotkey_types_nothing_however_long_it_is_held() {
        let mut k = Keys::default();
        k.down('b', 0, false, false);
        k.eat('b');
        k.entered(|_| true);
        for _ in 0..3 {
            assert_eq!(k.down('b', 0, true, false), Fate::Hide);
        }
        assert_eq!(k.up('b', true), Fate::Hide);
        assert_eq!(k.down('b', 0, true, false), SEND);
    }

    #[test]
    fn some_keys_never_leave_and_missed_releases_are_forgotten() {
        let mut k = Keys::default();
        k.down('x', 7, false, false);
        k.entered(|tag| tag != 7);
        assert_eq!(k.down('x', 7, true, false), SEND);
        assert_eq!(k.down('v', 0, true, true), Fate::Local);
        assert_eq!(k.down('v', 0, true, true), Fate::Local);
        assert_eq!(k.up('v', true), Fate::Local);
    }
}
