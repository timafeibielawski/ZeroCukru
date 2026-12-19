//! Band-limited resampler (windowed sinc) between a device's rate and
//! 48 kHz. A linear one dulls and roughens voices at 44.1 ↔ 48 kHz; this one
//! keeps the top end clean and filters out what would alias.

/// Taps on each side of the output point.
const HALF: usize = 16;
const TAPS: usize = HALF * 2;
/// Fractional positions the filter is tabulated for.
const PHASES: usize = 512;

pub struct Resampler {
    channels: usize,
    /// Input frames per output frame.
    step: f64,
    /// Position of the next output frame within `buf`, in frames.
    pos: f64,
    /// Interleaved input not yet fully used, starting with `HALF` frames of
    /// history.
    buf: Vec<f32>,
    /// `PHASES` rows of `TAPS` weights, each row summing to 1.
    table: Vec<f32>,
}

impl Resampler {
    pub fn new(from_rate: u32, to_rate: u32, channels: usize) -> Self {
        let step = from_rate as f64 / to_rate as f64;
        // Going down in rate, cut below the new Nyquist frequency.
        let cutoff = (1.0 / step).min(1.0) * 0.94;
        let mut table = Vec::with_capacity(PHASES * TAPS);
        for p in 0..PHASES {
            let frac = p as f64 / PHASES as f64;
            let start = table.len();
            for k in 0..TAPS {
                // Tap k sits at input frame (i0 - HALF + 1 + k).
                let x = (k as f64 - (HALF as f64 - 1.0)) - frac;
                let t = x / HALF as f64;
                let window = if t.abs() >= 1.0 {
                    0.0
                } else {
                    let a = std::f64::consts::PI * t;
                    0.42 + 0.5 * a.cos() + 0.08 * (2.0 * a).cos()
                };
                table.push((sinc(cutoff * x) * window) as f32);
            }
            let sum: f32 = table[start..].iter().sum();
            for w in &mut table[start..] {
                *w /= sum;
            }
        }
        Self {
            channels,
            step,
            pos: HALF as f64,
            buf: vec![0.0; HALF * channels],
            table,
        }
    }

    pub fn is_passthrough(&self) -> bool {
        self.step == 1.0
    }

    /// Converts interleaved input; output length follows the rate ratio
    /// (after a delay of `HALF` input frames at the start).
    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        if self.is_passthrough() {
            return input.to_vec();
        }
        let ch = self.channels;
        self.buf.extend_from_slice(input);
        let frames = self.buf.len() / ch;
        let mut out =
            Vec::with_capacity(((input.len() / ch) as f64 / self.step) as usize * ch + ch * 2);
        while self.pos + (HALF as f64) < frames as f64 {
            let i0 = self.pos.floor() as usize;
            let phase = (((self.pos - i0 as f64) * PHASES as f64) as usize).min(PHASES - 1);
            let weights = &self.table[phase * TAPS..(phase + 1) * TAPS];
            let first = i0 + 1 - HALF;
            for c in 0..ch {
                let mut acc = 0.0f32;
                for (k, w) in weights.iter().enumerate() {
                    acc += self.buf[(first + k) * ch + c] * w;
                }
                out.push(acc);
            }
            self.pos += self.step;
        }
        // Keep only the history the next call still needs.
        let keep_from = (self.pos.floor() as usize).saturating_sub(HALF);
        if keep_from > 0 {
            self.buf.drain(..keep_from * ch);
            self.pos -= keep_from as f64;
        }
        out
    }
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-9 {
        1.0
    } else {
        let a = std::f64::consts::PI * x;
        a.sin() / a
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_length_follows_the_ratio() {
        let mut r = Resampler::new(44_100, 48_000, 2);
        let mut total = 0;
        for _ in 0..100 {
            total += r.process(&vec![0.5; 441 * 2]).len() / 2;
        }
        // 1 s of 44.1 kHz becomes about 1 s of 48 kHz, less the filter's
        // short start-up delay.
        assert!((47_960..=48_010).contains(&total), "{total}");
        let mut same = Resampler::new(48_000, 48_000, 1);
        assert_eq!(same.process(&[1.0, 2.0]), vec![1.0, 2.0]);
    }

    #[test]
    fn constant_signal_stays_constant() {
        let mut r = Resampler::new(48_000, 44_100, 1);
        r.process(&[0.25; 480]);
        assert!(
            r.process(&[0.25; 480])
                .iter()
                .all(|s| (s - 0.25).abs() < 1e-5)
        );
    }

    /// Whatever size the device hands over, the seams between callbacks must
    /// be inaudible: a smooth tone in, a smooth tone out (no clicks).
    #[test]
    fn chunk_seams_leave_no_clicks() {
        let tone = |n: usize, rate: f32| -> Vec<f32> {
            (0..n)
                .map(|i| {
                    let t = i as f32 / rate;
                    0.4 * (t * 440.0 * std::f32::consts::TAU).sin()
                        + 0.2 * (t * 2_210.0 * std::f32::consts::TAU).sin()
                })
                .collect()
        };
        for (from, to) in [
            (44_100, 48_000),
            (48_000, 44_100),
            (32_000, 48_000),
            (96_000, 48_000),
            (16_000, 48_000),
            (48_000, 16_000),
        ] {
            for chunk in [97, 160, 441, 480, 512, 1_000, 1_024, 1_764] {
                let input = tone(from as usize * 2, from as f32);
                let mut r = Resampler::new(from, to, 1);
                let mut out = vec![];
                for c in input.chunks(chunk) {
                    out.extend(r.process(c));
                }
                let found = crate::sim::clicks(&out[200..], 0.001);
                assert!(
                    found.is_empty(),
                    "{from}->{to} in chunks of {chunk}: {} clicks, first {:?}",
                    found.len(),
                    found.first()
                );
            }
        }
    }

    #[test]
    fn a_tone_passes_and_too_high_a_tone_is_filtered() {
        let tone = |freq: f32, rate: f32, n: usize| -> Vec<f32> {
            (0..n)
                .map(|i| (i as f32 * freq / rate * std::f32::consts::TAU).sin())
                .collect()
        };
        // 1 kHz survives 48 → 44.1 kHz at full strength.
        let mut r = Resampler::new(48_000, 44_100, 1);
        let out = r.process(&tone(1_000.0, 48_000.0, 9_600));
        let level = crate::rms(&out[1_000..]);
        assert!((level - 0.707).abs() < 0.02, "{level}");
        // 23 kHz can't exist at 44.1 kHz; it must not fold back as noise.
        let mut r = Resampler::new(48_000, 44_100, 1);
        let out = r.process(&tone(23_000.0, 48_000.0, 9_600));
        let level = crate::rms(&out[1_000..]);
        assert!(level < 0.05, "{level}");
    }
}
