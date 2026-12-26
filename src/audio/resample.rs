//! Windowed-sinc interpolation at any position between samples.
use std::f64::consts::PI;

pub const TAPS: usize = 32;
const PHASES: usize = 256;

pub struct Sinc {
    /// `PHASES + 1` rows, so neighbouring phases can be blended.
    table: Vec<[f32; TAPS]>,
}

impl Sinc {
    /// `step` is input samples per output sample; above 1 the filter also prevents aliasing.
    pub fn new(step: f64) -> Self {
        let cutoff = 0.95 * (1.0 / step).min(1.0);
        let half = TAPS as f64 / 2.0;
        let table = (0..=PHASES)
            .map(|p| {
                let frac = p as f64 / PHASES as f64;
                let mut row = [0f64; TAPS];
                for (i, r) in row.iter_mut().enumerate() {
                    let x = i as f64 - (half - 1.0) - frac;
                    let sinc = if x.abs() < 1e-9 { cutoff } else { (PI * x * cutoff).sin() / (PI * x) };
                    // Blackman-Harris window
                    let w = ((x / half + 1.0) / 2.0).clamp(0.0, 1.0) * 2.0 * PI;
                    *r = sinc * (0.35875 - 0.48829 * w.cos() + 0.14128 * (2.0 * w).cos() - 0.01168 * (3.0 * w).cos());
                }
                let sum: f64 = row.iter().sum();
                row.map(|v| (v / sum) as f32)
            })
            .collect();
        Sinc { table }
    }

    /// `window[TAPS / 2 - 1]` is the sample at or just before the wanted position, `frac` the rest.
    #[inline]
    pub fn at(&self, window: &[[f32; 2]; TAPS], frac: f64) -> [f32; 2] {
        let p = frac * PHASES as f64;
        let i = (p as usize).min(PHASES - 1);
        let f = (p - i as f64) as f32;
        let (a, b) = (&self.table[i], &self.table[i + 1]);
        let mut out = [0f32; 2];
        for t in 0..TAPS {
            let k = a[t] + (b[t] - a[t]) * f;
            out[0] += window[t][0] * k;
            out[1] += window[t][1] * k;
        }
        out
    }
}
