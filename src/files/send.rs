//! Gives the other laptop the files that were copied here. It can only ever get those.
use super::list::{Walk, modified, plain};
use super::{Files, Share};
use crate::net::line::{Line, MAX_MESSAGE};
use crate::platform;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::time::{Duration, Instant};

#[derive(Serialize, Deserialize, Debug)]
pub struct Ask {
    pub offer: u64,
    /// `None`: just the list. Otherwise every file from this one on, starting at this position in it.
    pub from: Option<(u32, u64)>,
}

/// First byte of every message in a file connection.
pub const LIST: u8 = 1;
pub const SKIPPED: u8 = 2;
pub const BYTES: u8 = 3;
/// A file is complete: its number.
pub const END: u8 = 4;
/// A file cannot be read: its number and why. The next one follows.
pub const FAILED: u8 = 5;
pub const DONE: u8 = 6;
/// The selection is not known any more.
pub const GONE: u8 = 7;

pub fn serve(files: &Files, mut line: Line) -> Result<()> {
    platform::lower_thread_priority();
    let ask: Ask = postcard::from_bytes(line.recv()?)?;
    let Some(share) = files.share(ask.offer) else {
        line.send(&[GONE])?;
        line.finish();
        return Ok(());
    };
    match ask.from {
        None => send_list(share.walk(), &mut line)?,
        Some((first, offset)) => {
            files.link().with(|c, _, _| c.set_busy(true));
            let r = send_files(files, &share, first, offset, &mut line);
            files.link().with(|c, _, _| c.set_busy(false));
            r?;
        }
    }
    line.send(&[DONE])?;
    line.finish();
    Ok(())
}

fn send_list(w: &Walk, line: &mut Line) -> Result<()> {
    let mut m = vec![LIST];
    for (_, e) in &w.entries {
        let e = postcard::to_stdvec(e)?;
        if m.len() + e.len() > MAX_MESSAGE {
            line.send(&m)?;
            m.truncate(1);
        }
        if e.len() < MAX_MESSAGE {
            m.extend(e);
        }
    }
    line.send(&m)?;
    // Enough to explain, without flooding.
    for s in w.skipped.iter().take(1000) {
        let s: String = s.chars().take(2000).collect();
        line.send(&[&[SKIPPED], s.as_bytes()].concat())?;
    }
    Ok(())
}

fn send_files(files: &Files, share: &Share, first: u32, mut offset: u64, line: &mut Line) -> Result<()> {
    let mut pace = Pace::new(Instant::now());
    let mut buf = vec![0u8; MAX_MESSAGE];
    buf[0] = BYTES;
    for (i, (path, e)) in share.walk().entries.iter().enumerate().skip(first as usize) {
        if e.dir {
            continue;
        }
        let start = std::mem::take(&mut offset);
        let number = (i as u32).to_le_bytes();
        let changed = "it changed while it was being copied";
        let mut send = || -> Result<std::result::Result<(), String>> {
            let mut f: Box<dyn Read> = if let Some(p) = &share.picture {
                Box::new(p.get(start as usize..).unwrap_or_default())
            } else {
                let opened = File::open(path).and_then(|mut f| {
                    let m = f.metadata()?;
                    f.seek(SeekFrom::Start(start))?;
                    Ok((f, m))
                });
                let (f, m) = match opened {
                    Ok(x) => x,
                    Err(e) => return Ok(Err(plain(&e))),
                };
                if m.len() != e.size || modified(&m) != e.modified {
                    return Ok(Err(changed.into()));
                }
                Box::new(f)
            };
            let mut left = e.size.saturating_sub(start);
            while left > 0 {
                let want = left.min(MAX_MESSAGE as u64 - 1) as usize;
                let n = match f.read(&mut buf[1..want + 1]) {
                    Ok(0) => return Ok(Err(changed.into())),
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Ok(Err(plain(&e))),
                };
                line.send(&buf[..n + 1])?;
                left -= n as u64;
                let now = Instant::now();
                if pace.is_due(now) {
                    let (delicate, rtts) = files.link().with(|c, now, _| (c.is_delicate(now), c.rtts(now, Duration::from_millis(400))));
                    pace.adjust(now, delicate, rtts);
                }
                let wait = pace.sent(now, n);
                if !wait.is_zero() {
                    line.flush()?;
                    std::thread::sleep(wait);
                }
            }
            Ok(Ok(()))
        };
        match send()? {
            Ok(()) => line.send(&[&[END], &number[..]].concat())?,
            Err(why) => line.send(&[&[FAILED], &number[..], why.as_bytes()].concat())?,
        }
        if files.share(share.id).is_none() {
            bail!("not offered any more");
        }
    }
    Ok(())
}

/// Holds files back while someone would notice.
///
/// A sender that fills the Wi-Fi to the brim makes every packet queue, including the mouse. So while
/// the Mac is being controlled or sound plays, this watches the round-trip time and slows down when
/// it rises above the best value seen. Otherwise files go as fast as they can.
pub struct Pace {
    /// Bytes per second.
    rate: f64,
    delicate: bool,
    best: Option<Duration>,
    window: (Instant, u64),
    /// How far ahead of the allowed rate we are.
    ahead: f64,
    last: Instant,
}

impl Pace {
    const START: f64 = 8e6;
    const LEAST: f64 = 1.5e6;
    const STEP: Duration = Duration::from_millis(100);

    pub fn new(now: Instant) -> Self {
        Pace { rate: Self::START, delicate: true, best: None, window: (now, 0), ahead: 0.0, last: now }
    }

    pub fn is_due(&self, now: Instant) -> bool {
        now >= self.window.0 + Self::STEP
    }

    pub fn adjust(&mut self, now: Instant, delicate: bool, mut rtts: Vec<Duration>) {
        let real = self.window.1 as f64 / (now - self.window.0).as_secs_f64();
        self.window = (now, 0);
        self.delicate = delicate;
        if rtts.is_empty() {
            return;
        }
        rtts.sort();
        // The middle one, so that a single AirDrop hiccup is not mistaken for a queue.
        let typical = rtts[rtts.len() / 2];
        let best = self.best.map_or(rtts[0], |b| b.min(rtts[0]));
        self.best = Some(best);
        let queue = typical.saturating_sub(best);
        if queue > Duration::from_millis(12) {
            self.rate = (self.rate.min(real.max(Self::LEAST)) * 0.7).max(Self::LEAST);
        } else if queue < Duration::from_millis(5) {
            // Not beyond what the network really takes, or slowing down would come too late.
            self.rate = (self.rate * 1.2).min((real * 1.5).max(Self::START));
        }
    }

    /// Counts what was sent, and says how long to wait.
    pub fn sent(&mut self, now: Instant, n: usize) -> Duration {
        self.window.1 += n as u64;
        self.ahead = (self.ahead - (now - self.last).as_secs_f64()).max(-0.02) + n as f64 / self.rate;
        self.last = now;
        if !self.delicate {
            self.ahead = 0.0;
        }
        // Sleeping has a cost, so not for every tiny lead.
        if self.ahead > 0.004 { Duration::from_secs_f64(self.ahead.min(0.1)) } else { Duration::ZERO }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the pace against a network that takes `capacity` bytes per second and queues the rest.
    /// Returns average speed and the typical queueing delay over the last seconds.
    fn run(capacity: f64, delicate: bool) -> (f64, Duration) {
        let t0 = Instant::now();
        let mut now = t0;
        let mut p = Pace::new(t0);
        let (mut queue, mut sent, mut delays) = (0.0f64, 0.0, vec![]);
        // TCP itself keeps at most this much under way.
        let limit = 4e6f64;
        while now < t0 + Duration::from_secs(10) {
            let n = 65000;
            let full = (queue + n as f64 - limit).max(0.0) / capacity;
            let wait = p.sent(now, n).as_secs_f64().max(full).max(n as f64 / 1e9);
            queue += n as f64;
            now += Duration::from_secs_f64(wait);
            queue = (queue - wait * capacity).max(0.0);
            let delay = Duration::from_secs_f64(0.003 + queue / capacity);
            if now > t0 + Duration::from_secs(3) {
                sent += n as f64;
                delays.push(delay);
            }
            if p.is_due(now) {
                p.adjust(now, delicate, vec![delay; 3]);
            }
        }
        delays.sort();
        (sent / 7.0, delays[delays.len() / 2])
    }

    #[test]
    fn files_make_room_for_the_mouse() {
        for capacity in [5e6, 30e6, 100e6] {
            let (speed, delay) = run(capacity, true);
            println!("{:.0} MB/s network, controlled: {:.0} MB/s, {delay:?}", capacity / 1e6, speed / 1e6);
            assert!(speed > capacity * 0.6, "wastes the network: {speed}");
            assert!(delay < Duration::from_millis(18), "{delay:?}");
            let (speed, _) = run(capacity, false);
            assert!(speed > capacity * 0.95, "nobody would notice, so use it all: {speed}");
        }
    }
}
