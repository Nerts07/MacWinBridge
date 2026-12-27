//! Packet layout. The outer byte says what a datagram is; everything after the header is encrypted.
//!
//! ```text
//! LINK_INIT  [1][sender u32][noise message 1]            Windows -> Mac
//! LINK_REPLY [2][receiver u32][sender u32][noise msg 2]  Mac -> Windows
//! DATA       [3][receiver u32][counter u64][ciphertext]
//! PAIR_INIT  [4][noise message 1]
//! PAIR_REPLY [5][noise message 2]
//! ```
use serde::{Deserialize, Serialize};

pub const LINK_INIT: u8 = 1;
pub const LINK_REPLY: u8 = 2;
pub const DATA: u8 = 3;
pub const PAIR_INIT: u8 = 4;
pub const PAIR_REPLY: u8 = 5;

/// Largest plaintext we build. Stays under a 1500-byte MTU with all headers.
pub const MAX_PLAIN: usize = 1300;

/// Stereo frames per audio packet: 5 ms at 48 kHz.
pub const AUDIO_FRAMES: usize = 240;

/// Reliable channel for input and control, and one for clipboard so it cannot hold up keys.
pub const CH_INPUT: u8 = 0;
pub const CH_BULK: u8 = 1;
pub const CHANNELS: usize = 2;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum Frame {
    /// Consecutive reliable messages starting at sequence number `first`.
    Rel { ch: u8, first: u32, items: Vec<serde_bytes::ByteBuf> },
    /// Mouse travel since `Enter`, as running totals. A lost one is healed by the next.
    Mouse(Mouse),
    Ping { t: u64 },
    Pong { t: u64 },
    Audio(Audio),
    /// Audio packets that never arrived; please send again.
    AudioNack { seqs: Vec<u32> },
    Bye,
    /// Like `Bye`, but expected back: the sender is going to sleep.
    Asleep,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Default)]
pub struct Mouse {
    pub epoch: u32,
    pub seq: u32,
    pub x: i32,
    pub y: i32,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Audio {
    pub seq: u32,
    pub rate: u32,
    /// Interleaved stereo, 16-bit little endian.
    pub pcm: serde_bytes::ByteBuf,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    pub fn opposite(self) -> Side {
        match self {
            Side::Left => Side::Right,
            Side::Right => Side::Left,
            Side::Top => Side::Bottom,
            Side::Bottom => Side::Top,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Side::Left => "left",
            Side::Right => "right",
            Side::Top => "top",
            Side::Bottom => "bottom",
        }
    }
}

impl std::str::FromStr for Side {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "left" => Ok(Side::Left),
            "right" => Ok(Side::Right),
            "top" | "up" | "above" => Ok(Side::Top),
            "bottom" | "down" | "below" => Ok(Side::Bottom),
            _ => Err("use left, right, top or bottom".into()),
        }
    }
}

/// Reliable messages: delivered once, in order. `epoch` counts visits to the Mac, so a message
/// that arrives after the visit ended is recognised and ignored.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum Msg {
    Hello { version: String, name: String },
    /// The sender's mouse and keyboard now control the receiver. `side` is where the receiver sits,
    /// `pos` 0..=65535 along that edge; `None` means the middle of the screen (hotkey or command).
    Enter { epoch: u32, side: Side, pos: Option<u16> },
    /// The sender took them back; let go of everything.
    Exit { epoch: u32 },
    /// The receiver of `Enter` sends the pointer back: it was pushed over the shared edge, or (`None`) by command.
    Leave { epoch: u32, pos: Option<u16> },
    /// `code` is what the receiver understands: see `keymap::to_mac` and `keymap::to_windows`.
    Key { epoch: u32, code: u16, down: bool, repeat: bool },
    /// 0 left, 1 right, 2 middle, 3 back, 4 forward. Carries the travel so the click lands exactly.
    Button { epoch: u32, button: u8, down: bool, x: i32, y: i32 },
    /// 120 units per wheel notch. Positive is up / right.
    Wheel { epoch: u32, dx: i32, dy: i32 },
    ClipStart { id: u32, len: u32 },
    ClipData { id: u32, #[serde(with = "serde_bytes")] data: Vec<u8> },
    /// Windows asks for sound, or for silence.
    AudioWanted { on: bool },
    /// A laptop reports on itself, for `bridge status` and `bridge doctor`.
    Health { input_ok: bool, audio: AudioHealth },
    /// Files were copied. Only this description travels until someone pastes them.
    Offer(Offer),
    /// `bridge paste` wants to know what is on the other clipboard.
    AskOffer,
    NoOffer,
    /// Windows asks the Mac to open a file connection.
    Listen { id: u64 },
    /// The Mac has opened one.
    Dial { id: u64, port: u16, key: [u8; 32] },
    /// Where the Mac sits, seen from Windows. Windows sends it after connecting, either side when it changes.
    Side(Side),
    /// Whether someone could use the sender right now: false when it is locked.
    /// The mouse must not go there then.
    Present(bool),
    /// A picture was copied, for example a screenshot. Like `Offer`, but fetched at once into the clipboard.
    Picture(Offer),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Offer {
    pub id: u64,
    /// The first file or folder.
    pub name: String,
    /// How many were selected.
    pub items: u32,
    /// Total size, if it was quick to find out.
    pub bytes: Option<u64>,
    /// Sent because of switching laptops, as opposed to an answer to `AskOffer`.
    pub by_switch: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub enum AudioHealth {
    #[default]
    Off,
    /// Capture runs, but every sample so far was silent. Normal if nothing plays, or a missing permission.
    Silent,
    Working,
    Failed(String),
}

pub fn encode<T: Serialize>(v: &T) -> Vec<u8> {
    postcard::to_stdvec(v).expect("serialising to memory cannot fail")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_audio_packet_fits() {
        let f = Frame::Audio(Audio { seq: u32::MAX, rate: 48000, pcm: vec![0xFF; AUDIO_FRAMES * 4].into() });
        assert!(encode(&f).len() + 8 <= MAX_PLAIN);
    }
}
