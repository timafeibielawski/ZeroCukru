//! Mixes every sender's track into one stereo 48 kHz stream.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::jitter::JitterBuffer;
use crate::opus::{Decoder, FRAME};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrackKind {
    Voice,
    Radio,
    /// The sound of a screen share being watched.
    Screen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TrackKey {
    pub peer: [u8; 32],
    pub kind: TrackKind,
}

struct Track {
    jitter: JitterBuffer,
    level: f32,
    last_packet: Instant,
}

/// Tracks with no packets for this long are dropped.
const TRACK_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Mixer {
    tracks: HashMap<TrackKey, Track>,
    pub voice_volume: f32,
    pub radio_volume: f32,
    /// The sound of a watched screen share, apart from voices.
    pub screen_volume: f32,
    /// The stream has its own mute; deafen leaves it playing.
    pub screen_muted: bool,
    /// Silences voices and the radio, not a watched stream.
    pub deafened: bool,
    /// The limiter's current gain (1.0 = untouched).
    limit: f32,
}

/// Peaks are held under this; leaves room for resampling overshoot.
const CEILING: f32 = 0.89;
/// How fast the limiter lets go once it is loud no more (about 150 ms).
const RELEASE: f32 = 1.0 / (0.15 * 48_000.0);

impl Default for Mixer {
    fn default() -> Self {
        Self {
            tracks: HashMap::new(),
            voice_volume: 1.0,
            radio_volume: 0.6,
            screen_volume: 1.0,
            screen_muted: false,
            deafened: false,
            limit: 1.0,
        }
    }
}

impl Mixer {
    pub fn push(&mut self, key: TrackKey, seq: u32, packet: &[u8]) {
        let track = match self.tracks.entry(key) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => match JitterBuffer::new() {
                Ok(jitter) => e.insert(Track {
                    jitter,
                    level: 0.0,
                    last_packet: Instant::now(),
                }),
                Err(_) => return,
            },
        };
        track.last_packet = Instant::now();
        track.jitter.push(seq, packet.to_vec());
    }

    /// The next 20 ms: `FRAME * 2` interleaved stereo samples.
    pub fn mix(&mut self) -> Vec<f32> {
        let mut out = vec![0f32; FRAME * Decoder::CHANNELS];
        let mut voices = vec![0f32; FRAME * Decoder::CHANNELS];
        self.tracks
            .retain(|_, t| t.last_packet.elapsed() < TRACK_TIMEOUT);
        for (key, t) in self.tracks.iter_mut() {
            match t.jitter.pull() {
                Some(pcm) => {
                    t.level = crate::rms(&pcm).max(t.level * 0.8);
                    let (gain, bus, silent) = match key.kind {
                        TrackKind::Voice => (self.voice_volume, &mut voices, self.deafened),
                        TrackKind::Radio => (self.radio_volume, &mut out, self.deafened),
                        TrackKind::Screen => (self.screen_volume, &mut out, self.screen_muted),
                    };
                    if !silent {
                        for (o, s) in bus.iter_mut().zip(pcm) {
                            *o += s * gain;
                        }
                    }
                }
                None => t.level *= 0.6,
            }
        }
        for (o, v) in out.iter_mut().zip(voices) {
            *o += v;
        }
        self.limit_peaks(&mut out);
        out
    }

    /// Turns the whole mix down when it gets too loud and back up slowly,
    /// instead of bending each loud sample (that bending is what sounds
    /// like crackle). Both channels share one gain, so the image holds.
    fn limit_peaks(&mut self, out: &mut [f32]) {
        for pair in out.chunks_mut(Decoder::CHANNELS) {
            let peak = pair.iter().fold(0f32, |m, s| m.max(s.abs()));
            let need = if peak * self.limit > CEILING {
                CEILING / peak
            } else {
                1.0
            };
            if need < self.limit {
                self.limit = need;
            } else {
                self.limit += (1.0 - self.limit) * RELEASE;
            }
            for s in pair.iter_mut() {
                *s = (*s * self.limit).clamp(-1.0, 1.0);
            }
        }
    }

    /// Current loudness per track, for "who is talking" indicators.
    pub fn levels(&self) -> Vec<(TrackKey, f32)> {
        self.tracks.iter().map(|(k, t)| (*k, t.level)).collect()
    }

    pub fn clear(&mut self) {
        self.tracks.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limiter_keeps_loud_voices_under_full_scale_without_bending_them() {
        let mut m = Mixer::default();
        // A 400 Hz tone at twice full scale, then quiet.
        let mut t = 0usize;
        let mut tone = |amp: f32| {
            let mut f = vec![0f32; FRAME * Decoder::CHANNELS];
            for p in f.chunks_mut(2) {
                let v = amp * (t as f32 * 400.0 * std::f32::consts::TAU / 48_000.0).sin();
                p[0] = v;
                p[1] = v;
                t += 1;
            }
            f
        };
        let mut loud = vec![];
        for _ in 0..25 {
            let mut f = tone(2.0);
            m.limit_peaks(&mut f);
            loud.extend(f);
        }
        let peak = loud.iter().fold(0f32, |a, s| a.max(s.abs()));
        assert!(peak <= CEILING + 1e-4, "{peak}");
        // Settled, the tone keeps its shape: a scaled sine, not a squared one.
        let tail = &loud[loud.len() - 960..];
        let rms = (tail.iter().map(|s| s * s).sum::<f32>() / tail.len() as f32).sqrt();
        let p = tail.iter().fold(0f32, |a, s| a.max(s.abs()));
        assert!(
            (p / rms - std::f32::consts::SQRT_2).abs() < 0.05,
            "crest {}",
            p / rms
        );
        // And it comes back up once the loud part is over.
        for _ in 0..50 {
            let mut f = tone(0.5);
            m.limit_peaks(&mut f);
        }
        assert!(m.limit > 0.95, "{}", m.limit);
    }
}
