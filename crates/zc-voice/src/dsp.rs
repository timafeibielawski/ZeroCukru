//! The smaller microphone effects calling apps run: a rumble filter,
//! automatic volume, "voice focus" (presence lift plus a gentle
//! compressor), a noise floor for the gate, and a final safety limiter.
//! All work on 48 kHz mono in -1..1.

const RATE: f32 = 48_000.0;

fn db(x: f32) -> f32 {
    20.0 * x.max(1e-9).log10()
}

fn undb(d: f32) -> f32 {
    10f32.powf(d / 20.0)
}

/// A second-order filter (RBJ cookbook), transposed direct form II.
#[derive(Clone)]
pub struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}

impl Biquad {
    fn new(b: [f32; 3], a0: f32, a: [f32; 2]) -> Self {
        Self {
            b: b.map(|v| v / a0),
            a: a.map(|v| v / a0),
            z: [0.0; 2],
        }
    }

    /// Cuts below `hz`, Butterworth (no bump at the corner).
    pub fn high_pass(hz: f32) -> Self {
        let w = std::f32::consts::TAU * hz / RATE;
        let alpha = w.sin() / (2.0 * std::f32::consts::FRAC_1_SQRT_2);
        let c = w.cos();
        Self::new(
            [(1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0],
            1.0 + alpha,
            [-2.0 * c, 1.0 - alpha],
        )
    }

    /// Lifts (or cuts) a band around `hz` by `gain_db`.
    pub fn peak(hz: f32, q: f32, gain_db: f32) -> Self {
        let a = undb(gain_db / 2.0);
        let w = std::f32::consts::TAU * hz / RATE;
        let alpha = w.sin() / (2.0 * q);
        let c = w.cos();
        Self::new(
            [1.0 + alpha * a, -2.0 * c, 1.0 - alpha * a],
            1.0 + alpha / a,
            [-2.0 * c, 1.0 - alpha / a],
        )
    }

    pub fn process(&mut self, x: &mut [f32]) {
        for v in x {
            let y = self.b[0] * *v + self.z[0];
            self.z[0] = self.b[1] * *v - self.a[0] * y + self.z[1];
            self.z[1] = self.b[2] * *v - self.a[1] * y;
            *v = y;
        }
    }
}

/// Automatic volume: brings speech to an even level, whether the mic is
/// quiet or hot, close or far. It only learns from frames that are
/// speech, so it doesn't turn up background noise in pauses.
pub struct AutoGain {
    gain_db: f32,
}

/// Speech level aimed for, in dBFS (RMS): loud enough to sit well among
/// other voices, with room for peaks.
const AGC_TARGET_DB: f32 = -20.0;
const AGC_MAX_DB: f32 = 20.0;
const AGC_MIN_DB: f32 = -12.0;
/// Per 20 ms frame: turns up slowly, down faster.
const AGC_UP_DB: f32 = 0.12;
const AGC_DOWN_DB: f32 = 0.6;

impl Default for AutoGain {
    fn default() -> Self {
        Self { gain_db: 0.0 }
    }
}

impl AutoGain {
    pub fn gain_db(&self) -> f32 {
        self.gain_db
    }

    /// `speech` says whether this frame is someone talking.
    pub fn process(&mut self, frame: &mut [f32], speech: bool) {
        let before = self.gain_db;
        if speech {
            let level = db(crate::rms(frame)) + self.gain_db;
            let want = AGC_TARGET_DB - level;
            self.gain_db += want.clamp(-AGC_DOWN_DB, AGC_UP_DB);
            self.gain_db = self.gain_db.clamp(AGC_MIN_DB, AGC_MAX_DB);
        }
        // Glide across the frame: no steps.
        let n = frame.len() as f32;
        for (i, v) in frame.iter_mut().enumerate() {
            let g = before + (self.gain_db - before) * (i as f32 + 1.0) / n;
            *v *= undb(g);
        }
    }
}

/// "Voice focus": lifts the presence band (where consonants and clarity
/// live), trims boxiness, and evens out loud and soft syllables with a
/// gentle compressor, so speech cuts through game sound and music.
pub struct VoiceFocus {
    boxy: Biquad,
    presence: Biquad,
    env: f32,
}

const COMP_THRESHOLD_DB: f32 = -24.0;
const COMP_RATIO: f32 = 3.0;
const COMP_KNEE_DB: f32 = 6.0;
const COMP_MAKEUP_DB: f32 = 3.0;

impl Default for VoiceFocus {
    fn default() -> Self {
        Self {
            boxy: Biquad::peak(350.0, 1.0, -2.0),
            presence: Biquad::peak(3_000.0, 0.9, 3.5),
            env: 0.0,
        }
    }
}

impl VoiceFocus {
    pub fn process(&mut self, frame: &mut [f32]) {
        self.boxy.process(frame);
        self.presence.process(frame);
        let attack = (-1.0 / (0.005 * RATE)).exp();
        let release = (-1.0 / (0.120 * RATE)).exp();
        for v in frame.iter_mut() {
            let x = v.abs();
            let k = if x > self.env { attack } else { release };
            self.env = k * self.env + (1.0 - k) * x;
            let over = db(self.env) - COMP_THRESHOLD_DB;
            // Soft knee: the ratio eases in over the knee.
            let cut = if over <= -COMP_KNEE_DB / 2.0 {
                0.0
            } else if over < COMP_KNEE_DB / 2.0 {
                let t = over + COMP_KNEE_DB / 2.0;
                (1.0 - 1.0 / COMP_RATIO) * t * t / (2.0 * COMP_KNEE_DB)
            } else {
                (1.0 - 1.0 / COMP_RATIO) * over
            };
            *v *= undb(COMP_MAKEUP_DB - cut);
        }
    }
}

/// The background level: follows the quietest stretches, rising slowly
/// and falling fast. The gate treats only sound well above it as loud
/// enough, so a noisy room doesn't hold it open.
pub struct NoiseFloor {
    floor: f32,
}

impl Default for NoiseFloor {
    fn default() -> Self {
        Self { floor: 1e-4 }
    }
}

impl NoiseFloor {
    /// Takes a frame's level; says whether it stands out of the noise
    /// (about 10 dB over it).
    pub fn push(&mut self, level: f32) -> bool {
        if level < self.floor {
            self.floor = 0.7 * self.floor + 0.3 * level.max(1e-5);
        } else {
            // About +3 dB a second.
            self.floor *= 1.007;
        }
        level > self.floor * 3.2
    }

    pub fn floor(&self) -> f32 {
        self.floor
    }
}

/// Keeps the sent sound out of clipping after all the gain: a soft knee
/// from 0.9 up, never past 1.
pub fn soft_limit(frame: &mut [f32]) {
    for v in frame {
        let a = v.abs();
        if a > 0.9 {
            *v = v.signum() * (0.9 + 0.1 * ((a - 0.9) / 0.1).tanh());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, amp: f32, len: usize) -> Vec<f32> {
        (0..len)
            .map(|i| amp * (std::f32::consts::TAU * hz * i as f32 / RATE).sin())
            .collect()
    }

    fn gain_db(f: &mut dyn FnMut(&mut [f32]), hz: f32) -> f32 {
        let mut x = tone(hz, 0.1, 48_000);
        f(&mut x);
        db(crate::rms(&x[24_000..]) / crate::rms(&tone(hz, 0.1, 24_000)))
    }

    #[test]
    fn rumble_goes_voice_stays() {
        let mut hp = Biquad::high_pass(100.0);
        assert!(gain_db(&mut |x| hp.process(x), 30.0) < -15.0);
        let mut hp = Biquad::high_pass(100.0);
        assert!(gain_db(&mut |x| hp.process(x), 1_000.0).abs() < 0.2);
    }

    #[test]
    fn presence_is_lifted() {
        let mut p = Biquad::peak(3_000.0, 0.9, 3.5);
        let lift = gain_db(&mut |x| p.process(x), 3_000.0);
        assert!((lift - 3.5).abs() < 0.2, "{lift}");
        let mut p = Biquad::peak(3_000.0, 0.9, 3.5);
        assert!(gain_db(&mut |x| p.process(x), 200.0).abs() < 0.3);
    }

    #[test]
    fn quiet_and_loud_speech_meet() {
        // -40 to -7 dBFS: within reach of the gain limits.
        for amp in [0.014, 0.6] {
            let mut agc = AutoGain::default();
            let mut last = 0.0;
            for _ in 0..500 {
                let mut f = tone(220.0, amp, 960);
                agc.process(&mut f, true);
                last = db(crate::rms(&f));
            }
            assert!((last - AGC_TARGET_DB).abs() < 1.0, "{amp}: {last}");
        }
        // Pauses don't pull the gain up.
        let mut agc = AutoGain::default();
        for _ in 0..500 {
            agc.process(&mut tone(220.0, 0.001, 960), false);
        }
        assert_eq!(agc.gain_db(), 0.0);
    }

    #[test]
    fn compressor_evens_out() {
        let mut f = VoiceFocus::default();
        let mut soft = tone(1_000.0, 0.02, 48_000);
        f.process(&mut soft);
        let mut f = VoiceFocus::default();
        let mut loud = tone(1_000.0, 0.5, 48_000);
        f.process(&mut loud);
        let spread = db(crate::rms(&loud[24_000..])) - db(crate::rms(&soft[24_000..]));
        // 28 dB apart going in, clearly less coming out.
        assert!(spread < 20.0, "{spread}");
    }

    #[test]
    fn floor_follows_the_room() {
        let mut n = NoiseFloor::default();
        // About 13 s to climb from silence to the fan.
        for _ in 0..800 {
            n.push(0.01);
        }
        // A steady fan is learned and no longer counts as loud.
        assert!(!n.push(0.01));
        assert!(n.push(0.1));
    }

    #[test]
    fn limiter_never_clips() {
        let mut x = vec![3.0, -2.0, 0.5, 0.95];
        soft_limit(&mut x);
        assert!(x.iter().all(|v| v.abs() <= 1.0));
        assert_eq!(x[2], 0.5);
    }
}
