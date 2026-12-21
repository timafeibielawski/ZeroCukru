//! Keeps one track's sound continuous where frames do not follow one
//! another: after a pause, after concealed or dropped frames, after a
//! resync. A step between the end of one frame and the start of the next
//! is a click; this bleeds the step out over about 5 ms, which is the same
//! as giving the new sound a very short attack. Frames that do continue the
//! sound are left bit for bit as they are.

/// 5 ms at 48 kHz, for a gentle raised-cosine join after silence or a gap.
const RAMP: usize = 240;
/// Smallest step worth smoothing (about -48 dBFS).
const STEP: f32 = 0.004;
/// How many times rougher than its surroundings a step must be to count as
/// a click; sibilants and noisy music raise their own surroundings.
const TIMES: f32 = 6.0;
/// Samples either side that say how rough the sound is.
const REACH: usize = 48;

/// Stereo, interleaved, like everything the jitter buffer hands out.
pub(crate) struct Join {
    /// The last two samples played on each channel (older, newest).
    tail: [[f32; 2]; 2],
    /// How rough the sound was just before, per channel.
    rough: [f32; 2],
}

impl Join {
    pub fn new() -> Self {
        Self {
            tail: [[0.0; 2]; 2],
            rough: [0.0; 2],
        }
    }

    /// The track went quiet: the next sound starts from nothing.
    pub fn silence(&mut self) {
        *self = Self::new();
    }

    /// Smooths the start of `pcm` into whatever played before it.
    pub fn frame(&mut self, pcm: &mut [f32]) {
        let n = pcm.len() / 2;
        if n < REACH.max(RAMP) {
            return;
        }
        for c in 0..2 {
            let [older, newest] = self.tail[c];
            let expected = newest + (newest - older);
            let jump = pcm[c] - expected;
            if jump.abs() > STEP {
                let next_rough = roughness(pcm, c, 0..REACH);
                if jump.abs() > TIMES * self.rough[c].max(next_rough) {
                    for i in 0..RAMP {
                        // Raised cosine, 1 down to 0.
                        let w =
                            0.5 + 0.5 * (std::f32::consts::PI * (i + 1) as f32 / RAMP as f32).cos();
                        pcm[i * 2 + c] -= jump * w;
                    }
                }
            }
            self.tail[c] = [pcm[(n - 2) * 2 + c], pcm[(n - 1) * 2 + c]];
            self.rough[c] = roughness(pcm, c, n - REACH..n);
        }
    }
}

/// RMS of the second difference of channel `c` over `range` (in frames).
fn roughness(pcm: &[f32], c: usize, range: std::ops::Range<usize>) -> f32 {
    let at = |i: usize| pcm[i * 2 + c];
    let mut sum = 0.0;
    let mut count = 0;
    for i in range.start.max(2)..range.end {
        let d = at(i) - 2.0 * at(i - 1) + at(i - 2);
        sum += d * d;
        count += 1;
    }
    (sum / count.max(1) as f32).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opus::FRAME;

    /// Plays `signal` (mono, copied to both channels) through a `Join` in
    /// 20 ms frames, as the jitter buffer would: a frame of pure silence is
    /// the buffer saying nothing (`None`), and frames in `dropped` are never
    /// played, so the sound resumes out of step. Returns what went in and
    /// what came out, one entry per frame played.
    fn through(signal: &[f32], dropped: &[usize]) -> (Vec<f32>, Vec<f32>) {
        let mut j = Join::new();
        let (mut before, mut after) = (vec![], vec![]);
        for (i, f) in signal.as_chunks::<FRAME>().0.iter().enumerate() {
            if dropped.contains(&i) {
                continue;
            }
            if f.iter().all(|s| *s == 0.0) {
                j.silence();
                before.extend(f);
                after.extend(f);
                continue;
            }
            let mut pcm: Vec<f32> = f.iter().flat_map(|s| [*s, *s]).collect();
            before.extend(f);
            j.frame(&mut pcm);
            after.extend(pcm.iter().step_by(2));
        }
        (before, after)
    }

    fn vowel(n: usize, f0: f32, amp: f32) -> Vec<f32> {
        (0..n)
            .map(|i| {
                let t = i as f32 / 48_000.0;
                amp * ((t * f0 * std::f32::consts::TAU).sin()
                    + 0.5 * (t * 2.0 * f0 * std::f32::consts::TAU).sin()
                    + 0.25 * (t * 3.0 * f0 * std::f32::consts::TAU).sin())
            })
            .collect()
    }

    #[test]
    fn sound_that_continues_is_left_alone() {
        for (f0, amp) in [(110.0, 0.1), (220.0, 0.5), (1_500.0, 0.3), (6_000.0, 0.4)] {
            let sig = vowel(FRAME * 30, f0, amp);
            let (before, after) = through(&sig, &[]);
            assert_eq!(before, after, "f0 {f0}: a steady tone was changed");
        }
        // Noise (a sibilant, music) too: its own roughness is no click.
        let mut r = 1u32;
        let noise: Vec<f32> = (0..FRAME * 30)
            .map(|_| {
                r = r.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                0.3 * ((r >> 8) as f32 / (1 << 24) as f32 - 0.5)
            })
            .collect();
        let (before, after) = through(&noise, &[]);
        assert_eq!(before, after, "noise was changed");
    }

    #[test]
    fn a_start_from_nothing_gets_a_two_ms_attack() {
        // A vowel that begins mid-cycle at frame 5, after silence.
        let sig = vowel(FRAME * 12, 153.0, 0.4);
        let mut silent = sig.clone();
        silent[..FRAME * 5].fill(0.0);
        let (before, after) = through(&silent, &[]);
        let start = FRAME * 5;
        assert!(before[start].abs() > 0.05, "test needs a hard start");
        // The first sample is now (nearly) nothing, and the sound has caught
        // up with itself within the ramp.
        assert!(after[start].abs() < 0.01, "{}", after[start]);
        assert!(
            (after[start + RAMP + 8] - before[start + RAMP + 8]).abs() < 1e-3,
            "{} vs {}",
            after[start + RAMP + 8],
            before[start + RAMP + 8]
        );
        // And no click is left for the detector to find.
        assert!(crate::sim::clicks(&before[FRAME * 3..], 0.004).len() == 1);
        assert!(crate::sim::clicks(&after[FRAME * 3..], 0.004).is_empty());
    }

    #[test]
    fn frames_left_out_in_the_middle_of_a_sound_do_not_click() {
        let sig = vowel(FRAME * 20, 180.0, 0.3);
        let (before, after) = through(&sig, &[8, 9]);
        // Without smoothing the sound resumes out of phase: a step as big as
        // the sound itself.
        let step = |x: &[f32]| {
            crate::sim::clicks(&x[FRAME * 3..], 0.004)
                .iter()
                .map(|c| c.size)
                .fold(0f32, f32::max)
        };
        assert!(step(&before) > 0.2, "{}", step(&before));
        // With it, only a slight corner in the waveform is left (the slope
        // differs; the level no longer jumps).
        assert!(step(&after) < 0.05, "{}", step(&after));
    }
}
