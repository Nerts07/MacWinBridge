//! Sound that has to survive Wi-Fi: buffering and resampling, independent of any audio device.
pub mod jitter;
pub mod resample;

use crate::net::wire::{AUDIO_FRAMES, Audio};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// Counts on when capture restarts, so the other side never mistakes new sound for old.
static SEQ: AtomicU32 = AtomicU32::new(0);

/// Cuts captured sound into packets and stays quiet during silence.
pub struct Packetizer {
    pcm: Vec<u8>,
    loud: bool,
    /// Consecutive silent packets.
    silent: u32,
    pub heard_anything: bool,
}

impl Default for Packetizer {
    fn default() -> Self {
        Packetizer { pcm: Vec::with_capacity(AUDIO_FRAMES * 4), loud: false, silent: u32::MAX, heard_anything: false }
    }
}

impl Packetizer {
    /// `samples` are interleaved stereo.
    pub fn push(&mut self, samples: &[f32], rate: u32, mut send: impl FnMut(Audio)) {
        for s in samples {
            let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            self.loud |= v != 0;
            self.pcm.extend_from_slice(&v.to_le_bytes());
            if self.pcm.len() < AUDIO_FRAMES * 4 {
                continue;
            }
            let pcm = std::mem::replace(&mut self.pcm, Vec::with_capacity(AUDIO_FRAMES * 4));
            self.silent = if std::mem::take(&mut self.loud) { 0 } else { self.silent.saturating_add(1) };
            self.heard_anything |= self.silent == 0;
            // One second of silence is still sent, so short pauses do not restart playback.
            if self.silent < rate / AUDIO_FRAMES as u32 {
                send(Audio { seq: SEQ.fetch_add(1, Relaxed), rate, pcm: pcm.into() });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_costs_nothing() {
        let mut p = Packetizer::default();
        let mut n = 0;
        p.push(&vec![0.0; 48000], 48000, |_| n += 1);
        assert_eq!(n, 0, "never started");
        p.push(&vec![0.5; 960], 48000, |_| n += 1);
        assert_eq!(n, 2);
        p.push(&vec![0.0; 48000 * 2 * 5], 48000, |_| n += 1);
        assert_eq!(n, 2 + 199, "stops after a second");
    }
}
