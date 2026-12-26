//! Turns packets that arrive early, late or never into a steady stream.
//!
//! The delay follows the network: the worst lateness of the last ten seconds plus a small margin.
//! The two laptops' audio clocks never agree exactly, so playback speed is trimmed by up to 0.5 %
//! (inaudible) to keep the amount of buffered sound constant.
use super::resample::{Sinc, TAPS};
use crate::net::wire::{AUDIO_FRAMES, Audio};

const SLOTS: u64 = 256;
const FRAMES: u64 = AUDIO_FRAMES as u64;
/// Fade around gaps so they do not click.
const FADE: usize = 64;
const MAX_TRIM: f64 = 0.005;
/// A silence longer than this in the packet stream starts a new stretch of sound.
const PAUSE_US: u64 = 400_000;

struct Slot {
    seq: u64,
    pcm: Box<[[f32; 2]; AUDIO_FRAMES]>,
}

struct Missing {
    seq: u64,
    asked_us: u64,
    tries: u8,
}

#[derive(Default, Clone, Copy, Debug)]
pub struct Stats {
    pub received: u64,
    /// Asked for again.
    pub resent: u64,
    /// Never made it in time: an audible gap.
    pub lost: u64,
    pub underruns: u64,
}

pub struct Jitter {
    rate: u32,
    slots: Vec<Slot>,
    /// One past the newest packet.
    head: u64,
    /// Playback position in source frames.
    play: f64,
    playing: bool,
    /// Ran out of sound. Only a gap if more follows soon; otherwise the sound simply ended.
    ran_dry: bool,
    last_us: u64,
    missing: Vec<Missing>,
    /// (second, least, greatest) transit time per second, for the last ten seconds.
    transit: Vec<(u64, i64, i64)>,
    fill: f64,
    max_delay: f64,
    sinc: Option<(u32, u32, Sinc)>,
    pub stats: Stats,
}

impl Jitter {
    pub fn new(max_delay_ms: u32) -> Self {
        let empty = || Slot { seq: u64::MAX, pcm: Box::new([[0.0; 2]; AUDIO_FRAMES]) };
        Jitter {
            rate: 48000,
            slots: (0..SLOTS).map(|_| empty()).collect(),
            head: 0,
            play: 0.0,
            playing: false,
            ran_dry: false,
            last_us: 0,
            missing: vec![],
            transit: vec![],
            fill: 0.0,
            max_delay: max_delay_ms as f64 / 1000.0,
            sinc: None,
            stats: Stats::default(),
        }
    }

    fn restart(&mut self, seq: u64, rate: u32) {
        self.rate = rate;
        self.slots.iter_mut().for_each(|s| s.seq = u64::MAX);
        self.head = seq;
        self.play = (seq * FRAMES) as f64;
        self.playing = false;
        self.ran_dry = false;
        self.missing.clear();
        self.transit.clear();
    }

    /// Stores a packet. Returns sequence numbers worth asking for again.
    pub fn push(&mut self, a: &Audio, now_us: u64) -> Vec<u32> {
        let seq = a.seq as u64;
        if a.pcm.len() != AUDIO_FRAMES * 4 || !(8_000..=192_000).contains(&a.rate) {
            return vec![];
        }
        let ahead = seq as i64 - self.head as i64;
        if a.rate != self.rate || now_us > self.last_us + PAUSE_US || ahead.unsigned_abs() > SLOTS / 2 {
            self.restart(seq, a.rate);
        }
        self.last_us = now_us;
        if std::mem::take(&mut self.ran_dry) {
            self.stats.underruns += 1;
        }
        let was_missing = self.missing.iter().position(|m| m.seq == seq).map(|i| self.missing.swap_remove(i)).is_some();
        if ((seq + 1) * FRAMES) as f64 <= self.play {
            return vec![]; // Its moment has passed.
        }
        let slot = &mut self.slots[(seq % SLOTS) as usize];
        if slot.seq == seq {
            return vec![];
        }
        slot.seq = seq;
        for (f, b) in slot.pcm.iter_mut().zip(a.pcm.chunks_exact(4)) {
            let s = |i| i16::from_le_bytes([b[i], b[i + 1]]) as f32 / 32768.0;
            *f = [s(0), s(2)];
        }
        self.stats.received += 1;
        if was_missing {
            self.stats.resent += 1;
        }

        // Transit time up to an unknown constant; only differences matter.
        let transit = now_us as i64 - (seq * FRAMES * 1_000_000 / self.rate as u64) as i64;
        let second = now_us / 1_000_000;
        match self.transit.last_mut() {
            Some(t) if t.0 == second => (t.1, t.2) = (t.1.min(transit), t.2.max(transit)),
            _ => {
                self.transit.retain(|t| t.0 + 10 > second);
                self.transit.push((second, transit, transit));
            }
        }

        if seq >= self.head {
            self.missing.extend((self.head..seq).map(|seq| Missing { seq, asked_us: 0, tries: 0 }));
            self.head = seq + 1;
        }
        let played = (self.play / FRAMES as f64) as u64;
        self.missing.retain(|m| m.seq >= played && m.tries < 4);
        let mut ask = vec![];
        for m in &mut self.missing {
            if m.tries == 0 || now_us > m.asked_us + 12_000 {
                m.tries += 1;
                m.asked_us = now_us;
                ask.push(m.seq as u32);
            }
        }
        ask
    }

    fn target(&self, chunk: f64) -> f64 {
        let lo = self.transit.iter().map(|t| t.1).min().unwrap_or(0);
        let hi = self.transit.iter().map(|t| t.2).max().unwrap_or(0);
        let packet = FRAMES as f64 / self.rate as f64;
        ((hi - lo) as f64 / 1e6 + 0.003 + packet).min(self.max_delay) + chunk
    }

    /// Sound currently waiting to be played.
    pub fn delay_ms(&self) -> u32 {
        if self.playing { (self.fill * 1000.0) as u32 } else { 0 }
    }

    fn has(&self, seq: u64) -> bool {
        self.slots[(seq % SLOTS) as usize].seq == seq
    }

    fn frame(&self, i: i64) -> [f32; 2] {
        let Ok(i) = u64::try_from(i) else { return [0.0; 2] };
        let (seq, k) = (i / FRAMES, (i % FRAMES) as usize);
        if !self.has(seq) {
            return [0.0; 2];
        }
        let f = self.slots[(seq % SLOTS) as usize].pcm[k];
        let gain = if k < FADE && !(seq > 0 && self.has(seq - 1)) {
            k as f32 / FADE as f32
        } else if k >= AUDIO_FRAMES - FADE && !self.has(seq + 1) {
            (AUDIO_FRAMES - k) as f32 / FADE as f32
        } else {
            return f;
        };
        [f[0] * gain, f[1] * gain]
    }

    /// Fills `out` (interleaved stereo). Returns false if there was nothing to play.
    pub fn pull(&mut self, out: &mut [f32], out_rate: u32) -> bool {
        let rate = self.rate as f64;
        let chunk = (out.len() / 2) as f64 / out_rate as f64;
        let target = self.target(chunk);
        let end = (self.head * FRAMES) as f64;
        let fill = (end - self.play) / rate;
        if !self.playing {
            if fill < target {
                out.fill(0.0);
                return false;
            }
            self.playing = true;
            self.fill = fill;
            self.play = end - target * rate;
        }
        self.fill += (fill - self.fill) * (chunk / 0.5).min(1.0);
        if self.fill > target + 0.08 && fill > target + 0.04 {
            // Far behind, typically after a network stall: catch up at once.
            self.play = end - target * rate;
            self.fill = target;
        }
        let base = rate / out_rate as f64;
        if self.sinc.as_ref().is_none_or(|s| (s.0, s.1) != (self.rate, out_rate)) {
            self.sinc = Some((self.rate, out_rate, Sinc::new(base)));
        }
        let step = base * (1.0 + ((self.fill - target) * 0.1).clamp(-MAX_TRIM, MAX_TRIM));

        let sinc = &self.sinc.as_ref().unwrap().2;
        let first_seq = (self.play / FRAMES as f64) as u64;
        let mut pos = self.play;
        let mut at = pos.floor() as i64;
        let mut window: [[f32; 2]; TAPS] = std::array::from_fn(|t| self.frame(at - (TAPS as i64 / 2 - 1) + t as i64));
        for o in out.chunks_exact_mut(2) {
            while at < pos.floor() as i64 {
                at += 1;
                window.copy_within(1.., 0);
                window[TAPS - 1] = self.frame(at + TAPS as i64 / 2);
            }
            o.copy_from_slice(&sinc.at(&window, pos.fract()));
            pos += step;
        }
        self.play = pos;
        let done = (pos / FRAMES as f64) as u64;
        self.stats.lost += (first_seq..done.min(self.head)).filter(|&s| !self.has(s)).count() as u64;
        if pos >= end {
            self.ran_dry = true;
            self.playing = false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    const HZ: f64 = 1000.0;

    fn packet(seq: u32, rate: u32) -> Audio {
        let pcm: Vec<u8> = (0..AUDIO_FRAMES)
            .flat_map(|i| {
                let t = (seq as usize * AUDIO_FRAMES + i) as f64 / rate as f64;
                let v = ((TAU * HZ * t).sin() * 16000.0) as i16;
                [v.to_le_bytes(), v.to_le_bytes()].concat()
            })
            .collect();
        Audio { seq, rate, pcm: pcm.into() }
    }

    /// Plays `secs` of a tone with packets delayed by `late(seq)` microseconds; `None` loses one.
    /// `skew` is how much faster the sender's clock runs.
    fn play(secs: f64, rate: u32, out_rate: u32, skew: f64, late: impl Fn(u32) -> Option<u64>) -> (Vec<f32>, Jitter) {
        let mut j = Jitter::new(150);
        let every = AUDIO_FRAMES as f64 / rate as f64 * 1e6 / (1.0 + skew);
        let n = (secs * 1e6 / every) as u32;
        let mut arrivals: Vec<(u64, u32)> = (0..n).filter_map(|s| late(s).map(|l| ((s as f64 * every) as u64 + l, s))).collect();
        arrivals.sort();
        let mut arrivals = arrivals.into_iter().peekable();
        let chunk = out_rate as usize / 100;
        let (mut all, mut buf) = (vec![], vec![0f32; chunk * 2]);
        for tick in 0..(secs * 100.0) as u64 {
            while let Some((t, s)) = arrivals.next_if(|a| a.0 <= tick * 10_000) {
                j.push(&packet(s, rate), t);
            }
            j.pull(&mut buf, out_rate);
            all.extend(buf.iter().step_by(2));
        }
        (all, j)
    }

    /// Tone power against everything else, in dB, over the last second.
    fn purity(x: &[f32], rate: f64, hz: f64) -> f64 {
        let x = &x[x.len() - rate as usize..];
        // Drift correction shifts the pitch a hair, so look in short pieces.
        let part = rate as usize / 20;
        let (mut tone, mut total) = (0.0, 0.0);
        for c in x.chunks_exact(part) {
            // Least squares fit of sine and cosine.
            let (mut ss, mut cc, mut sc, mut xs, mut xc) = (0.0, 0.0, 0.0, 0.0, 0.0);
            for (i, v) in c.iter().enumerate() {
                let (s, co) = (TAU * hz * i as f64 / rate).sin_cos();
                (ss, cc, sc) = (ss + s * s, cc + co * co, sc + s * co);
                (xs, xc) = (xs + *v as f64 * s, xc + *v as f64 * co);
                total += (*v as f64).powi(2);
            }
            let det = ss * cc - sc * sc;
            let (a, b) = ((xs * cc - xc * sc) / det, (xc * ss - xs * sc) / det);
            tone += a * a * ss + b * b * cc + 2.0 * a * b * sc;
        }
        10.0 * (tone / (total - tone).max(1e-12)).log10()
    }

    #[test]
    fn a_calm_network_means_clean_sound_and_a_short_delay() {
        let (x, j) = play(5.0, 48000, 48000, 0.0, |s| Some(1000 + (s as u64 * 7919) % 2000));
        assert_eq!((j.stats.lost, j.stats.underruns), (0, 0));
        assert!(j.delay_ms() < 30, "{} ms", j.delay_ms());
        let p = purity(&x, 48000.0, HZ);
        assert!(p > 40.0, "{p} dB");
    }

    #[test]
    fn other_sample_rates() {
        for (rate, out) in [(44100, 48000), (48000, 44100), (96000, 48000)] {
            let (x, j) = play(4.0, rate, out, 0.0, |_| Some(1000));
            assert_eq!(j.stats.underruns, 0);
            let p = purity(&x, out as f64, HZ);
            assert!(p > 40.0, "{rate} to {out}: {p} dB");
        }
    }

    #[test]
    fn clocks_that_disagree() {
        for skew in [-0.001, 0.001] {
            let (_, j) = play(20.0, 48000, 48000, skew, |s| Some(1000 + (s as u64 * 7919) % 2000));
            assert_eq!((j.stats.lost, j.stats.underruns), (0, 0), "skew {skew}");
            assert!((8..45).contains(&j.delay_ms()), "skew {skew}: {} ms", j.delay_ms());
        }
    }

    #[test]
    fn airdrop_spikes_only_hurt_until_the_buffer_adapts() {
        // Each second, everything sent within 90 ms arrives together at the end of them.
        let spike = |s: u32| Some(1000 + 90_000u64.saturating_sub((s as u64 * 5000 + 500_000) % 1_000_000));
        let (_, first) = play(3.0, 48000, 48000, 0.0, spike);
        let (_, later) = play(20.0, 48000, 48000, 0.0, spike);
        assert!(first.stats.underruns <= 2, "{:?}", first.stats);
        assert_eq!(later.stats.underruns, first.stats.underruns);
    }

    #[test]
    fn lost_packets_are_requested_and_gaps_do_not_click() {
        let mut j = Jitter::new(150);
        assert!(j.push(&packet(0, 48000), 0).is_empty());
        assert_eq!(j.push(&packet(3, 48000), 15_000), [1, 2]);
        assert!(j.push(&packet(4, 48000), 20_000).is_empty(), "asked only just now");
        assert_eq!(j.push(&packet(5, 48000), 30_000), [1, 2]);
        assert!(j.push(&packet(1, 48000), 31_000).is_empty());
        assert_eq!(j.stats.resent, 1);

        let (x, j) = play(4.0, 48000, 48000, 0.0, |s| (s % 50 != 49).then_some(1000));
        assert!(j.stats.lost > 10);
        let steepest = x.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        assert!(steepest < 0.08, "a jump of {steepest}");
    }

    #[test]
    fn sound_resumes_after_silence() {
        let mut j = Jitter::new(150);
        let mut buf = [0f32; 960];
        let mut heard = [0, 0];
        for (part, start) in [0u64, 5_000_000].into_iter().enumerate() {
            for i in 0..100u32 {
                let t = start + i as u64 * 5000;
                j.push(&packet(part as u32 * 100 + i, 48000), t);
                if i % 2 == 1 && j.pull(&mut buf, 48000) {
                    heard[part] += 1;
                }
            }
            for _ in 0..20 {
                j.pull(&mut buf, 48000);
            }
            assert!(!j.pull(&mut buf, 48000));
        }
        assert!(heard.iter().all(|h| *h >= 45), "{heard:?}");
        assert_eq!(j.stats.underruns, 0, "the end of a sound is not a gap");
    }
}
