//! How terminal commands talk to the background program: one JSON line each way.
use crate::net::wire::{AudioHealth, Side};
use crate::platform;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read, Write};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum Request {
    Status,
    /// On the Mac: make a code. On Windows: use one.
    Pair { code: Option<String>, ip: Option<std::net::Ipv4Addr> },
    Unpair,
    Side(Side),
    Switch,
    Audio(bool),
    Volume(u8),
    Clipboard(bool),
    /// Copy the files that are on the other laptop's clipboard into this folder.
    Paste(std::path::PathBuf),
    /// The same, into the folder that is open in Finder.
    PasteHere,
    CancelFiles,
    Pause(bool),
    Autostart(bool),
    /// Start measuring the network for a few seconds; results appear in `Status`.
    Measure,
    Stop,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct Response {
    pub error: Option<String>,
    pub text: String,
    pub status: Option<Status>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct Status {
    pub version: String,
    pub is_mac: bool,
    pub paired_with: Option<String>,
    pub pairing: bool,
    pub connected: bool,
    pub peer_addr: Option<String>,
    /// Round trips in microseconds over the last ten seconds, oldest first. Windows only.
    pub rtts_us: Vec<u32>,
    pub paused: bool,
    /// This laptop's mouse and keyboard control the other one.
    pub away: bool,
    /// The other laptop's mouse and keyboard control this one.
    pub visited: bool,
    pub side: Option<Side>,
    pub audio: bool,
    pub volume: u8,
    /// Sound arriving right now, and how much of it is buffered.
    pub audio_delay_ms: Option<u32>,
    pub audio_lost: u64,
    pub audio_resent: u64,
    pub audio_gaps: u64,
    pub clipboard: bool,
    /// The copy that is under way, or the last one.
    pub files: Option<crate::files::JobStatus>,
    /// Files on the other laptop that can be pasted here.
    pub pasteable: Option<String>,
    pub autostart: bool,
    /// The other laptop went to sleep, and Bridge waits for it.
    pub other_asleep: bool,
    /// The other laptop is locked.
    pub other_closed: bool,
    /// Whether the system lets Bridge use mouse and keyboard, here and there.
    pub input_ok: bool,
    pub other_input_ok: Option<bool>,
    pub mac_audio: AudioHealth,
    pub networks: Vec<String>,
    /// What to type on the other laptop to reach this one.
    pub address: Option<std::net::Ipv4Addr>,
    pub on_wifi: bool,
    pub notes: Vec<String>,
    pub cpu_ms: u64,
    pub uptime_ms: u64,
}

/// A connected client. Reads give up after a while so nobody can block the program.
pub trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

const MAX_LINE: u64 = 1 << 20;

/// Sends one request to the running program.
pub fn call(req: &Request) -> Result<Response> {
    let mut s = platform::ipc_connect().context("Bridge is not running")?;
    s.write_all((serde_json::to_string(req)? + "\n").as_bytes())?;
    s.flush()?;
    let mut line = String::new();
    BufReader::new(s.take(MAX_LINE)).read_line(&mut line)?;
    let r: Response = serde_json::from_str(&line).context("the running program answered strangely; is it another version?")?;
    match r.error {
        Some(e) => bail!(e),
        None => Ok(r),
    }
}

pub fn is_running() -> bool {
    platform::ipc_connect().is_ok()
}

pub fn status() -> Result<Status> {
    call(&Request::Status)?.status.context("no status in the answer")
}

/// Answers one client.
pub fn serve(s: &mut dyn Stream, answer: &dyn Fn(Request) -> Result<Response>) {
    let mut line = String::new();
    if BufReader::new((&mut *s).take(MAX_LINE)).read_line(&mut line).is_err() || line.is_empty() {
        return;
    }
    let r = serde_json::from_str(&line)
        .context("unknown command; is the running program another version?")
        .and_then(answer)
        .unwrap_or_else(|e| Response { error: Some(format!("{e:#}")), ..Default::default() });
    let _ = s.write_all((serde_json::to_string(&r).unwrap_or_default() + "\n").as_bytes());
    let _ = s.flush();
}
