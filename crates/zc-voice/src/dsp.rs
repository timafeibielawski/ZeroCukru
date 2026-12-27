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

    /// Passes a band around `hz` (0 dB at the centre), cuts the rest.
    pub fn band_pass(hz: f32, q: f32) -> Self {
        let w = std::f32::consts::TAU * hz / RATE;
        let alpha = w.sin() / (2.0 * q);
        let c = w.cos();
        Self::new([alpha, 0.0, -alpha], 1.0 + alpha, [-2.0 * c, 1.0 - alpha])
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
    /// How loud the speech is before gain, in dB, over the last second or
    /// so. Following this and not each syllable keeps the volume from
    /// pumping inside a sentence.
    speech_db: Option<f32>,
}

/// Speech level aimed for, in dBFS (RMS): loud enough to sit well among
/// other voices, with room for peaks.
const AGC_TARGET_DB: f32 = -20.0;
const AGC_MAX_DB: f32 = 20.0;
const AGC_MIN_DB: f32 = -12.0;
/// Per 20 ms frame: turns up slowly, down faster.
const AGC_UP_DB: f32 = 0.12;
const AGC_DOWN_DB: f32 = 0.6;
/// A burst this far over the target (shouting) is brought down at once.
const AGC_BURST_DB: f32 = 6.0;
const AGC_BURST_DOWN_DB: f32 = 3.0;
/// How the speech level follows louder and softer frames: the loud
/// syllables set it, soft ones and word endings barely lower it.
const AGC_RISE: f32 = 0.2;
const AGC_FALL: f32 = 0.02;
/// Share of what is missing made up per frame, so it eases into place.
const AGC_EASE: f32 = 0.08;
/// Turning speech up also turns up the noise under it: the boost is kept
/// to what the room allows, none at all when speech stands less than this
/// far over the noise floor, the full range from this plus `AGC_MAX_DB`.
const AGC_MIN_SNR_DB: f32 = 12.0;

impl Default for AutoGain {
    fn default() -> Self {
        Self {
            gain_db: 0.0,
            speech_db: None,
        }
    }
}

impl AutoGain {
    pub fn gain_db(&self) -> f32 {
        self.gain_db
    }

    /// `speech` says whether this frame is someone talking.
    pub fn process(&mut self, frame: &mut [f32], speech: bool) {
        self.process_in_noise(frame, speech, 0.0);
    }

    /// Like `process`, with the room's noise floor (rms, before gain; 0 if
    /// unknown): the boost never lifts speech to less than
    /// `AGC_MIN_SNR_DB` over the noise.
    pub fn process_in_noise(&mut self, frame: &mut [f32], speech: bool, floor: f32) {
        let before = self.gain_db;
        if speech {
            let raw = db(crate::rms(frame));
            let was = self.speech_db.unwrap_or(raw);
            let k = if raw > was { AGC_RISE } else { AGC_FALL };
            let speech_db = was + k * (raw - was);
            self.speech_db = Some(speech_db);
            let now = AGC_TARGET_DB - (raw + self.gain_db);
            let want = AGC_TARGET_DB - (speech_db + self.gain_db);
            self.gain_db += if now < -AGC_BURST_DB {
                now.max(-AGC_BURST_DOWN_DB)
            } else {
                (want * AGC_EASE).clamp(-AGC_DOWN_DB, AGC_UP_DB)
            };
            self.gain_db = self.gain_db.clamp(AGC_MIN_DB, AGC_MAX_DB);
            if floor > 0.0 {
                let snr = raw - db(floor);
                let cap = (snr - AGC_MIN_SNR_DB).clamp(0.0, AGC_MAX_DB);
                // Only ever stops turning up; never forces the gain below 0.
                self.gain_db = self.gain_db.min(cap.max(before.min(0.0)));
            }
        }
        // Glide across the frame: no steps.
        let n = frame.len() as f32;
        for (i, v) in frame.iter_mut().enumerate() {
            let g = before + (self.gain_db - before) * (i as f32 + 1.0) / n;
            *v *= undb(g);
        }
    }
}

/// Turns the sound down between words, where noise suppression leaves its
/// remains: they are only noticed when nobody talks over them.
pub struct PauseDuck {
    hold: u32,
    gain: f32,
}

/// Frames after the last word before turning down (160 ms), so short gaps
/// and soft endings stay whole.
const PAUSE_HOLD: u32 = 8;
/// How far (-14 dB).
const PAUSE_GAIN: f32 = 0.2;

impl Default for PauseDuck {
    fn default() -> Self {
        Self { hold: 0, gain: 1.0 }
    }
}

impl PauseDuck {
    /// `talking` says whether this frame is speech.
    pub fn process(&mut self, frame: &mut [f32], talking: bool) {
        self.hold = if talking {
            PAUSE_HOLD
        } else {
            self.hold.saturating_sub(1)
        };
        let to = if self.hold > 0 { 1.0 } else { PAUSE_GAIN };
        glide(frame, &mut self.gain, to);
    }
}

/// Moves `gain` towards `to` over the frame: up within 5 ms, down over
/// about 60 ms.
fn glide(frame: &mut [f32], gain: &mut f32, to: f32) {
    let up = 1.0 / (0.005 * RATE);
    let down = 1.0 / (0.060 * RATE);
    for v in frame {
        *gain += (to - *gain).clamp(-down, up);
        *v *= *gain;
    }
}

/// Keeps the person at the mic and turns down what is clearly further away:
/// a TV, someone else in the room, the far end's echo. It learns how loud
/// its owner talks and goes by how much quieter a sound is.
pub struct NearVoice {
    own_db: Option<f32>,
    hold: u32,
    gain: f32,
}

/// This far under the owner's voice counts as further away; at
/// `NEAR_GONE_DB` it is turned down all the way.
const NEAR_DB: f32 = 15.0;
const NEAR_GONE_DB: f32 = 27.0;
/// All the way (-18 dB).
const NEAR_CUT_DB: f32 = 18.0;
/// Frames kept whole after a near one (240 ms): soft word endings.
const NEAR_HOLD: u32 = 12;
/// The learned level comes down this fast (about 0.5 dB a second), should
/// the owner sit back or talk softer from now on.
const NEAR_FALL_DB: f32 = 0.01;

impl Default for NearVoice {
    fn default() -> Self {
        Self {
            own_db: None,
            hold: 0,
            gain: 1.0,
        }
    }
}

impl NearVoice {
    /// `level` is the frame's loudness before any gain; `talking` whether
    /// it is speech, whoever's.
    pub fn process(&mut self, frame: &mut [f32], level: f32, talking: bool) {
        let level = db(level);
        if talking {
            self.own_db = Some(match self.own_db {
                Some(own) if level > own => own + 0.1 * (level - own),
                Some(own) => own - NEAR_FALL_DB.min(own - level),
                None => level,
            });
        }
        let under = self.own_db.map_or(0.0, |own| own - level);
        self.hold = if under < NEAR_DB {
            NEAR_HOLD
        } else {
            self.hold.saturating_sub(1)
        };
        let to = if self.hold > 0 {
            1.0
        } else {
            let t = ((under - NEAR_DB) / (NEAR_GONE_DB - NEAR_DB)).clamp(0.0, 1.0);
            undb(-NEAR_CUT_DB * t)
        };
        glide(frame, &mut self.gain, to);
    }
}

/// The tone half of "voice focus": lifts the presence band (where
/// consonants and clarity live), trims boxiness, and evens out loud and
/// soft syllables with a gentle compressor, so speech cuts through game
/// sound and music. [`NearVoice`] is the other half.
pub struct VoiceFocus {
    boxy: Biquad,
    presence: Biquad,
    deess: DeEsser,
    env: f32,
}

/// Sibilance (the "s" and "sh" sounds, 5-9 kHz) is turned down only when
/// it is strong: a dynamic cut, so ordinary speech is left alone.
pub struct DeEsser {
    /// Two band-pass stages: steep enough that voiced sound at 4 kHz and
    /// below does not reach the detector.
    band: [Biquad; 2],
    env: f32,
}

/// Band level (linear, about -26 dBFS) above which it starts acting.
const DEESS_THRESHOLD: f32 = 0.05;
/// Deepest cut of the band, as a gain (about -8 dB).
const DEESS_MIN_GAIN: f32 = 0.4;

impl Default for DeEsser {
    fn default() -> Self {
        Self {
            band: [
                Biquad::band_pass(6_700.0, 1.6),
                Biquad::band_pass(6_700.0, 1.6),
            ],
            env: 0.0,
        }
    }
}

impl DeEsser {
    pub fn process(&mut self, frame: &mut [f32]) {
        let mut band = frame.to_vec();
        for stage in &mut self.band {
            stage.process(&mut band);
        }
        let attack = (-1.0 / (0.001 * RATE)).exp();
        let release = (-1.0 / (0.030 * RATE)).exp();
        for (v, s) in frame.iter_mut().zip(band) {
            let x = s.abs();
            let k = if x > self.env { attack } else { release };
            self.env = k * self.env + (1.0 - k) * x;
            if self.env > DEESS_THRESHOLD {
                let g = (DEESS_THRESHOLD / self.env).powf(0.6).max(DEESS_MIN_GAIN);
                *v -= s * (1.0 - g);
            }
        }
    }
}

const COMP_THRESHOLD_DB: f32 = -24.0;
const COMP_RATIO: f32 = 3.0;
const COMP_KNEE_DB: f32 = 6.0;
/// Makeup is kept small: auto volume has already set the level, and the
/// presence lift adds a little; more would push peaks into the limiter.
const COMP_MAKEUP_DB: f32 = 3.0;
const PRESENCE_DB: f32 = 3.5;

impl Default for VoiceFocus {
    fn default() -> Self {
        Self {
            boxy: Biquad::peak(350.0, 1.0, -2.0),
            presence: Biquad::peak(3_000.0, 0.9, PRESENCE_DB),
            deess: DeEsser::default(),
            env: 0.0,
        }
    }
}

impl VoiceFocus {
    /// The change of tone alone.
    pub(crate) fn tone(&mut self, frame: &mut [f32]) {
        self.boxy.process(frame);
        self.presence.process(frame);
    }

    pub fn process(&mut self, frame: &mut [f32]) {
        self.tone(frame);
        self.deess.process(frame);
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
    fn the_tv_in_the_room_goes_down_and_the_owner_stays() {
        let mut n = NearVoice::default();
        let mut say = |amp: f32, frames: usize| {
            let mut last = 0.0;
            for _ in 0..frames {
                let mut f = tone(300.0, amp, 960);
                let level = crate::rms(&f);
                n.process(&mut f, level, true);
                last = db(crate::rms(&f) / level);
            }
            last
        };
        assert!(say(0.2, 100).abs() < 0.1, "the owner");
        // 12 dB softer is still the owner, leaning back.
        assert!(say(0.05, 50).abs() < 0.1, "softer");
        // 30 dB softer is someone else.
        assert!(say(0.006, 50) < -12.0, "the TV");
        assert!(say(0.2, 2).abs() < 0.5, "the owner again");
    }

    #[test]
    fn pauses_are_turned_down_words_are_not() {
        let mut p = PauseDuck::default();
        let mut run = |talking: bool, frames: usize| {
            let mut last = 0.0;
            for _ in 0..frames {
                let mut f = tone(300.0, 0.1, 960);
                p.process(&mut f, talking);
                last = db(crate::rms(&f) / crate::rms(&tone(300.0, 0.1, 960)));
            }
            last
        };
        assert!(run(true, 5).abs() < 0.1);
        // A gap inside a sentence.
        assert!(run(false, 5).abs() < 0.1);
        assert!(run(false, 20) < -12.0);
        assert!(run(true, 2).abs() < 0.1);
    }

    /// Loud and soft syllables keep their difference: the volume follows
    /// the sentence, not the syllable.
    #[test]
    fn auto_volume_does_not_pump() {
        let mut agc = AutoGain::default();
        let (mut low, mut high) = (f32::MAX, f32::MIN);
        for i in 0..1_000 {
            // Syllables 160 ms long, 12 dB apart.
            let amp = if i / 8 % 2 == 0 { 0.1 } else { 0.025 };
            agc.process(&mut tone(220.0, amp, 960), true);
            if i > 600 {
                low = low.min(agc.gain_db());
                high = high.max(agc.gain_db());
            }
        }
        assert!(high - low < 1.0, "moves {:.1} dB", high - low);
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
    fn auto_volume_does_not_boost_into_noise() {
        // Quiet speech (-37 dBFS) over a floor 11 dB below it: the room
        // allows no boost at all.
        let mut agc = AutoGain::default();
        for _ in 0..500 {
            agc.process_in_noise(&mut tone(220.0, 0.02, 960), true, 0.0045);
        }
        assert!(agc.gain_db() < 0.5, "{}", agc.gain_db());
        // The same speech in a quiet room is turned up.
        let mut agc = AutoGain::default();
        for _ in 0..500 {
            agc.process_in_noise(&mut tone(220.0, 0.02, 960), true, 0.0001);
        }
        assert!(agc.gain_db() > 8.0, "{}", agc.gain_db());
        // A medium room allows a medium boost, never more than the SNR does.
        let mut agc = AutoGain::default();
        for _ in 0..500 {
            agc.process_in_noise(&mut tone(220.0, 0.02, 960), true, 0.0016);
        }
        let g = agc.gain_db();
        assert!(g > 1.0 && g < 12.0, "{g}");
    }

    #[test]
    fn a_shout_is_brought_down_within_a_few_frames() {
        let mut agc = AutoGain::default();
        for _ in 0..500 {
            agc.process(&mut tone(220.0, 0.02, 960), true);
        }
        let boosted = agc.gain_db();
        assert!(boosted > 10.0);
        // 35 dB louder at once.
        let mut frames = 0;
        while agc.gain_db() > 0.0 && frames < 100 {
            agc.process(&mut tone(220.0, 0.9, 960), true);
            frames += 1;
        }
        assert!(
            frames <= 8,
            "{frames} frames to come down from {boosted:.1} dB"
        );
    }

    #[test]
    fn de_esser_leaves_speech_without_hiss_alone() {
        // Voiced sound, nothing up at 5-9 kHz.
        let voiced = |x: &mut [f32]| {
            let mut d = DeEsser::default();
            d.process(x);
        };
        for hz in [150.0, 400.0, 1_000.0, 2_500.0, 4_000.0] {
            let g = gain_db(&mut |x| voiced(x), hz);
            assert!(g.abs() < 0.5, "{hz} Hz changed by {g} dB");
        }
        // A weak 7 kHz (below the threshold) is also left alone.
        let mut x = tone(7_000.0, 0.02, 48_000);
        DeEsser::default().process(&mut x);
        let g = db(crate::rms(&x[24_000..]) / crate::rms(&tone(7_000.0, 0.02, 24_000)));
        assert!(g.abs() < 0.5, "{g}");
    }

    #[test]
    fn de_esser_tames_strong_sibilance() {
        let mut x = tone(7_000.0, 0.4, 48_000);
        DeEsser::default().process(&mut x);
        let g = db(crate::rms(&x[24_000..]) / crate::rms(&tone(7_000.0, 0.4, 24_000)));
        assert!(g < -3.0 && g > -9.0, "{g}");
    }

    #[test]
    fn focus_chain_with_a_shout_rarely_reaches_the_limiter() {
        // Auto volume, voice focus and the limiter in a row on speech that
        // goes from soft to a shout: peaks stay under the limiter's knee
        // apart from the first frames of the burst.
        let mut agc = AutoGain::default();
        let mut focus = VoiceFocus::default();
        let mut over = 0;
        let mut total = 0;
        for i in 0..1_500 {
            let amp = if i < 700 {
                0.03
            } else if i < 760 {
                0.6
            } else {
                0.1
            };
            let mut f = tone(220.0, amp, 960);
            agc.process(&mut f, true);
            focus.process(&mut f);
            total += 1;
            if f.iter().any(|v| v.abs() > 0.9) {
                over += 1;
            }
        }
        assert!(
            over * 100 < total * 4,
            "{over} of {total} frames hit the limiter"
        );
    }

    #[test]
    fn limiter_never_clips() {
        let mut x = vec![3.0, -2.0, 0.5, 0.95];
        soft_limit(&mut x);
        assert!(x.iter().all(|v| v.abs() <= 1.0));
        assert_eq!(x[2], 0.5);
    }
}
