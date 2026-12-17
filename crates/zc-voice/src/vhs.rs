//! A faint worn-tape colour on the voices you hear: softened top end, a
//! little warmth, the slow pitch wobble of an old VHS deck and a whisper of
//! hiss that only rides on speech. Kept just under what you'd notice; the
//! listener can turn it off.

use crate::opus::SAMPLE_RATE;

const CHANNELS: usize = 2;
/// Tape top end rolls off from here (Hz), twice, for a gentle 12 dB/octave.
const TOP: f32 = 9_000.0;
/// Rumble below this (Hz) goes.
const BOTTOM: f32 = 70.0;
/// Slow pitch drift ("wow") and fast shimmer ("flutter"): rate in Hz and
/// depth in ms of delay swing. Both stay near one cent of pitch.
const WOW: (f32, f32) = (0.55, 0.22);
const FLUTTER: (f32, f32) = (6.8, 0.018);
/// Delay the wobble swings around (ms); also the latency this adds.
const CENTER_MS: f32 = 0.6;
/// Tape saturation drive and how much of it is mixed in.
const DRIVE: f32 = 1.6;
const SATURATION: f32 = 0.25;
/// Hiss level relative to the speech it rides on.
const HISS: f32 = 0.012;
const RING: usize = 256;

pub struct Vhs {
    lp1: [f32; CHANNELS],
    lp2: [f32; CHANNELS],
    hp_in: [f32; CHANNELS],
    hp_out: [f32; CHANNELS],
    ring: [[f32; RING]; CHANNELS],
    write: usize,
    wow: f32,
    flutter: f32,
    envelope: f32,
    noise: u32,
    a_lp: f32,
    a_hp: f32,
}

impl Default for Vhs {
    fn default() -> Self {
        let rate = SAMPLE_RATE as f32;
        let dt = 1.0 / rate;
        let rc_lp = 1.0 / (std::f32::consts::TAU * TOP);
        let rc_hp = 1.0 / (std::f32::consts::TAU * BOTTOM);
        Self {
            lp1: [0.0; CHANNELS],
            lp2: [0.0; CHANNELS],
            hp_in: [0.0; CHANNELS],
            hp_out: [0.0; CHANNELS],
            ring: [[0.0; RING]; CHANNELS],
            write: 0,
            wow: 0.0,
            flutter: 0.0,
            envelope: 0.0,
            noise: 0x2545_f491,
            a_lp: dt / (rc_lp + dt),
            a_hp: rc_hp / (rc_hp + dt),
        }
    }
}

impl Vhs {
    /// Colours interleaved stereo 48 kHz audio in place.
    pub fn process(&mut self, buf: &mut [f32]) {
        let rate = SAMPLE_RATE as f32;
        let ms = rate / 1000.0;
        let tau = std::f32::consts::TAU;
        for frame in buf.as_chunks_mut::<CHANNELS>().0 {
            self.wow = (self.wow + WOW.0 / rate).fract();
            self.flutter = (self.flutter + FLUTTER.0 / rate).fract();
            let delay = (CENTER_MS
                + WOW.1 * (self.wow * tau).sin()
                + FLUTTER.1 * (self.flutter * tau).sin())
                * ms;
            let level = frame.iter().map(|s| s.abs()).fold(0.0, f32::max);
            // Fast attack, slow release, so hiss follows speech and is gone in
            // silence.
            let k = if level > self.envelope { 0.01 } else { 0.0005 };
            self.envelope += (level - self.envelope) * k;
            self.noise ^= self.noise << 13;
            self.noise ^= self.noise >> 17;
            self.noise ^= self.noise << 5;
            let hiss = (self.noise as f32 / u32::MAX as f32 - 0.5) * HISS * self.envelope;
            for (c, s) in frame.iter_mut().enumerate() {
                self.ring[c][self.write] = *s;
                // Read back `delay` samples ago, between two slots.
                let pos = self.write as f32 - delay;
                let pos = if pos < 0.0 { pos + RING as f32 } else { pos };
                let i = pos.floor() as usize % RING;
                let f = pos.fract();
                let x = self.ring[c][i] * (1.0 - f) + self.ring[c][(i + 1) % RING] * f;
                // Rumble out, then two gentle top-end poles.
                let hp = self.a_hp * (self.hp_out[c] + x - self.hp_in[c]);
                self.hp_in[c] = x;
                self.hp_out[c] = hp;
                self.lp1[c] += self.a_lp * (hp - self.lp1[c]);
                self.lp2[c] += self.a_lp * (self.lp1[c] - self.lp2[c]);
                let y = self.lp2[c];
                // Unity gain for quiet sounds; only peaks get rounded off.
                let warm = (y * DRIVE).tanh() / DRIVE;
                *s = y + (warm - y) * SATURATION + hiss;
            }
            self.write = (self.write + 1) % RING;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(freq: f32, n: usize) -> Vec<f32> {
        (0..n)
            .flat_map(|i| {
                let s = 0.3 * (i as f32 * freq / SAMPLE_RATE as f32 * std::f32::consts::TAU).sin();
                [s, s]
            })
            .collect()
    }

    #[test]
    fn speech_passes_nearly_untouched() {
        let mut v = Vhs::default();
        let mut buf = tone(500.0, 48_000);
        let before = crate::rms(&buf[48_000..]);
        v.process(&mut buf);
        let after = crate::rms(&buf[48_000..]);
        // Within about half a decibel.
        assert!((after / before - 1.0).abs() < 0.07, "{before} {after}");
    }

    #[test]
    fn top_end_is_softened_and_silence_stays_silent() {
        let mut v = Vhs::default();
        let mut buf = tone(16_000.0, 48_000);
        let before = crate::rms(&buf[48_000..]);
        v.process(&mut buf);
        assert!(crate::rms(&buf[48_000..]) < before * 0.5);
        let mut quiet = vec![0.0; 96_000];
        Vhs::default().process(&mut quiet);
        assert!(quiet.iter().all(|s| *s == 0.0));
    }
}
