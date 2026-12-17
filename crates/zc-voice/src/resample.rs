//! Linear resampler for converting between the device rate and 48 kHz.
//! Speech and the radio sound fine with it at 44.1 ↔ 48 kHz.

pub struct Resampler {
    channels: usize,
    /// Input frames per output frame.
    step: f64,
    /// Position of the next output frame, in input frames; -1 is `prev`.
    pos: f64,
    prev: Vec<f32>,
}

impl Resampler {
    pub fn new(from_rate: u32, to_rate: u32, channels: usize) -> Self {
        Self {
            channels,
            step: from_rate as f64 / to_rate as f64,
            pos: -1.0,
            prev: vec![0.0; channels],
        }
    }

    pub fn is_passthrough(&self) -> bool {
        self.step == 1.0
    }

    /// Converts interleaved input; output length follows the rate ratio.
    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        if self.is_passthrough() {
            return input.to_vec();
        }
        let ch = self.channels;
        let n = input.len() / ch;
        if n == 0 {
            return vec![];
        }
        let mut out = Vec::with_capacity(((n as f64 / self.step) as usize + 2) * ch);
        let get = |i: isize, c: usize| {
            if i < 0 {
                self.prev[c]
            } else {
                input[i as usize * ch + c]
            }
        };
        while self.pos < n as f64 - 1.0 {
            let i0 = self.pos.floor();
            let frac = (self.pos - i0) as f32;
            let i0 = i0 as isize;
            for c in 0..ch {
                out.push(get(i0, c) * (1.0 - frac) + get(i0 + 1, c) * frac);
            }
            self.pos += self.step;
        }
        self.pos -= n as f64;
        self.prev.copy_from_slice(&input[(n - 1) * ch..n * ch]);
        out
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
        // 1 s of 44.1 kHz becomes about 1 s of 48 kHz.
        assert!((47_990..=48_010).contains(&total), "{total}");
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
                .all(|s| (s - 0.25).abs() < 1e-6)
        );
    }
}
