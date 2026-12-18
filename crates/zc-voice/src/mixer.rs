//! Mixes every sender's track into one stereo 48 kHz stream.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::jitter::JitterBuffer;
use crate::opus::{Decoder, FRAME};
use crate::vhs::Vhs;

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
    /// The faint worn-tape colour on voices (not on the radio).
    pub vhs: bool,
    tape: Vhs,
}

impl Default for Mixer {
    fn default() -> Self {
        Self {
            tracks: HashMap::new(),
            voice_volume: 1.0,
            radio_volume: 0.6,
            screen_volume: 1.0,
            screen_muted: false,
            deafened: false,
            vhs: false,
            tape: Vhs::default(),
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
        // The tape effect runs even on silence, so its wobble and filters
        // never jump when someone starts talking.
        if self.vhs {
            self.tape.process(&mut voices);
        }
        for (o, v) in out.iter_mut().zip(voices) {
            *o += v;
        }
        // Soft limit instead of hard clipping when several people talk.
        for s in out.iter_mut() {
            if s.abs() > 0.9 {
                *s = s.signum() * (0.9 + 0.1 * ((s.abs() - 0.9) * 10.0).tanh());
            }
        }
        out
    }

    /// Current loudness per track, for "who is talking" indicators.
    pub fn levels(&self) -> Vec<(TrackKey, f32)> {
        self.tracks.iter().map(|(k, t)| (*k, t.level)).collect()
    }

    pub fn clear(&mut self) {
        self.tracks.clear();
    }
}
