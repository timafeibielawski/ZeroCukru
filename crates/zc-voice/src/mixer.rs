//! Mixes every sender's track into one stereo 48 kHz stream.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::jitter::JitterBuffer;
use crate::opus::{Decoder, FRAME};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrackKind {
    Voice,
    Radio,
    /// Audio preview played only on this device.
    Preview,
    /// The sound of a stream being watched; one person can have several.
    Screen(u8),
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
    /// The last 20 ms played, mixed to one channel; streams only.
    wave: Vec<f32>,
}

/// Tracks with no packets for this long are dropped.
const TRACK_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Mixer {
    tracks: HashMap<TrackKey, Track>,
    /// Per-listener volume for each voice sender (1.0 = unchanged).
    pub peer_voice_volume: HashMap<[u8; 32], f32>,
    /// Where each voice sits, from -1 (left) to 1 (right); see [`seats`].
    pub voice_pan: HashMap<[u8; 32], f32>,
    pub voice_volume: f32,
    pub radio_volume: f32,
    /// The sound of a watched screen share, apart from voices.
    pub screen_volume: f32,
    /// Streams with a volume of their own, by sharer and number, in place
    /// of `screen_volume`.
    pub peer_screen_volume: HashMap<([u8; 32], u8), f32>,
    /// The stream has its own mute; deafen leaves it playing.
    pub screen_muted: bool,
    /// Silences voices and the radio, not a watched stream.
    pub deafened: bool,
    /// A cue (someone joined or left the call) still to be played:
    /// interleaved stereo samples and how far in we are.
    chime: std::sync::Arc<Vec<f32>>,
    chime_at: usize,
    limiter: Limiter,
}

/// Peaks are held under this; leaves room for resampling overshoot.
const CEILING: f32 = 0.89;
/// How fast the limiter lets go once it is loud no more (about 150 ms).
const RELEASE: f32 = 1.0 / (0.15 * 48_000.0);
/// The limiter hears this far ahead (5 ms), so it can glide the gain down
/// before a loud start instead of snapping it on the first loud sample
/// (that snap clicked at the start of words with the volume up).
const LOOKAHEAD: usize = 240;

/// A look-ahead peak limiter: the target gain of each sample is held as a
/// minimum over the look-ahead window, then averaged over the same window,
/// so the gain ramps down smoothly and is already low enough when the
/// peak, delayed by the window, comes out. It lets go slowly.
struct Limiter {
    /// Delayed stereo samples.
    delay: std::collections::VecDeque<[f32; 2]>,
    /// Sliding minimum of the target gains: (index, gain).
    mins: std::collections::VecDeque<(u64, f32)>,
    /// The last LOOKAHEAD held minimums and their sum.
    held: std::collections::VecDeque<f32>,
    sum: f64,
    index: u64,
    gain: f32,
}

impl Default for Limiter {
    fn default() -> Self {
        Self {
            delay: std::iter::repeat_n([0.0; 2], LOOKAHEAD - 1).collect(),
            mins: Default::default(),
            held: std::iter::repeat_n(1.0, LOOKAHEAD).collect(),
            sum: LOOKAHEAD as f64,
            index: 0,
            gain: 1.0,
        }
    }
}

impl Limiter {
    fn process(&mut self, out: &mut [f32]) {
        for pair in out.chunks_mut(2) {
            let (l, r) = (pair[0], pair.get(1).copied().unwrap_or(pair[0]));
            let peak = l.abs().max(r.abs());
            let target = if peak > CEILING { CEILING / peak } else { 1.0 };
            // Sliding minimum over the last LOOKAHEAD targets.
            while self.mins.back().is_some_and(|m| m.1 >= target) {
                self.mins.pop_back();
            }
            self.mins.push_back((self.index, target));
            while self
                .mins
                .front()
                .is_some_and(|m| m.0 + LOOKAHEAD as u64 <= self.index)
            {
                self.mins.pop_front();
            }
            let low = self.mins.front().map_or(1.0, |m| m.1);
            // ...averaged over the same window: a straight ramp down.
            self.sum += low as f64 - self.held.pop_front().unwrap_or(1.0) as f64;
            self.held.push_back(low);
            let smooth = (self.sum / LOOKAHEAD as f64) as f32;
            self.gain = if smooth < self.gain {
                smooth
            } else {
                self.gain + (smooth - self.gain) * RELEASE * 4.0
            };
            self.index += 1;
            self.delay.push_back([l, r]);
            let [dl, dr] = self.delay.pop_front().unwrap_or([0.0; 2]);
            pair[0] = (dl * self.gain).clamp(-1.0, 1.0);
            if let Some(s) = pair.get_mut(1) {
                *s = (dr * self.gain).clamp(-1.0, 1.0);
            }
        }
    }
}

impl Default for Mixer {
    fn default() -> Self {
        Self {
            tracks: HashMap::new(),
            peer_voice_volume: HashMap::new(),
            voice_pan: HashMap::new(),
            voice_volume: 1.0,
            radio_volume: 0.6,
            screen_volume: 1.0,
            peer_screen_volume: HashMap::new(),
            screen_muted: false,
            deafened: false,
            chime: Default::default(),
            chime_at: 0,
            limiter: Limiter::default(),
        }
    }
}

/// Seats for the people in a call around you, in the order they came, on the
/// -10..10 pan scale (10 is one speaker only): a little off centre, so it
/// feels like a room, not a headset trick. After the first three each takes
/// the next free step from -2 to 3, so up to six are evenly spaced; then the
/// gaps between fill up, from the middle outwards.
const SEATS: [f32; 11] = [2.0, -1.0, 0.0, 1.0, 3.0, -2.0, 0.5, 1.5, -0.5, 2.5, -1.5];

/// Where everyone sits when `count` people are around you.
pub fn seats(count: usize) -> Vec<f32> {
    match count {
        // One to one: straight ahead.
        1 => vec![0.0],
        n => SEATS.iter().copied().cycle().take(n).collect(),
    }
}

/// Left and right gains for a pan on the -10..10 scale, equal power so a
/// voice is as loud wherever it sits.
fn pan_gains(pan: f32) -> (f32, f32) {
    let x = (pan / 10.0).clamp(-1.0, 1.0);
    let angle = (x + 1.0) * std::f32::consts::FRAC_PI_4;
    // Centre is cos(45°) on both sides; lift it back to 1.
    let lift = std::f32::consts::SQRT_2;
    (angle.cos() * lift, angle.sin() * lift)
}

fn voice_gain(base: f32, per_peer: &HashMap<[u8; 32], f32>, peer: &[u8; 32]) -> f32 {
    base * per_peer.get(peer).copied().unwrap_or(1.0)
}

impl Mixer {
    pub fn push(&mut self, key: TrackKey, seq: u32, packet: &[u8]) {
        let track = match self.tracks.entry(key) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => match JitterBuffer::new() {
                Ok(jitter) => e.insert(Track {
                    jitter,
                    level: 0.0,
                    wave: vec![],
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
        let voice_volume = self.voice_volume;
        let peer_voice_volume = &self.peer_voice_volume;
        let voice_pan = &self.voice_pan;
        let deafened = self.deafened;
        let radio_volume = self.radio_volume;
        let screen_volume = self.screen_volume;
        let screen_muted = self.screen_muted;
        let peer_screen_volume = &self.peer_screen_volume;
        self.tracks
            .retain(|_, t| t.last_packet.elapsed() < TRACK_TIMEOUT);
        for (key, t) in self.tracks.iter_mut() {
            match t.jitter.pull() {
                Some(pcm) => {
                    t.level = crate::rms(&pcm).max(t.level * 0.6);
                    if matches!(key.kind, TrackKind::Screen(_)) {
                        t.wave.clear();
                        t.wave
                            .extend(pcm.as_chunks::<2>().0.iter().map(|[l, r]| (l + r) / 2.0));
                    }
                    let (gain, bus, silent) = match key.kind {
                        TrackKind::Voice => (
                            voice_gain(voice_volume, peer_voice_volume, &key.peer),
                            &mut voices,
                            deafened,
                        ),
                        TrackKind::Radio => (radio_volume, &mut out, deafened),
                        // A file played here goes quiet with the stream's mute.
                        TrackKind::Preview => (radio_volume, &mut out, deafened || screen_muted),
                        TrackKind::Screen(n) => (
                            peer_screen_volume
                                .get(&(key.peer, n))
                                .copied()
                                .unwrap_or(screen_volume),
                            &mut out,
                            screen_muted,
                        ),
                    };
                    let (gl, gr) = match key.kind {
                        TrackKind::Voice => {
                            pan_gains(voice_pan.get(&key.peer).copied().unwrap_or(0.0))
                        }
                        _ => (1.0, 1.0),
                    };
                    if !silent {
                        for (i, (o, s)) in bus.iter_mut().zip(pcm).enumerate() {
                            let side = if i % 2 == 0 { gl } else { gr };
                            *o += s * gain * side;
                        }
                    }
                }
                None => {
                    t.level *= 0.6;
                    t.wave.clear();
                }
            }
        }
        for (o, v) in out.iter_mut().zip(voices) {
            *o += v;
        }
        if self.deafened {
            self.chime_at = self.chime.len();
        }
        for o in out.iter_mut() {
            let Some(s) = self.chime.get(self.chime_at) else {
                break;
            };
            *o += s;
            self.chime_at += 1;
        }
        self.limit_peaks(&mut out);
        out
    }

    /// Turns the whole mix down when it gets too loud and back up slowly,
    /// instead of bending each loud sample (that bending is what sounds
    /// like crackle). Both channels share one gain, so the image holds.
    pub(crate) fn limit_peaks(&mut self, out: &mut [f32]) {
        self.limiter.process(out);
    }

    /// What happened to the voice heard so far, summed over every track.
    pub fn stats(&self) -> crate::JitterStats {
        let mut s = crate::JitterStats::default();
        for t in self.tracks.values() {
            let j = t.jitter.stats();
            s.played += j.played;
            s.fec += j.fec;
            s.dred += j.dred;
            s.concealed += j.concealed;
            s.skipped += j.skipped;
            s.late += j.late;
        }
        s
    }

    /// What happened to each voice heard: (who, counts, delay held in ms).
    pub fn track_stats(&self) -> Vec<(TrackKey, crate::JitterStats, u32)> {
        self.tracks
            .iter()
            .filter(|(k, _)| k.kind == TrackKind::Voice)
            .map(|(k, t)| (*k, t.jitter.stats(), t.jitter.target() as u32 * 20))
            .collect()
    }

    /// The largest delay any track holds now, in ms.
    pub fn delay_ms(&self) -> u32 {
        self.tracks
            .values()
            .map(|t| t.jitter.target() as u32 * 20)
            .max()
            .unwrap_or(0)
    }

    /// Current loudness per track, for "who is talking" indicators.
    pub fn levels(&self) -> Vec<(TrackKey, f32)> {
        self.tracks.iter().map(|(k, t)| (*k, t.level)).collect()
    }

    /// The last 20 ms of a stream's sound, mono (empty when silent).
    pub fn wave(&self, key: &TrackKey) -> Vec<f32> {
        self.tracks.get(key).map_or(vec![], |t| t.wave.clone())
    }

    /// Plays a cue (interleaved stereo, 48 kHz) once, unless deafened.
    pub fn chime(&mut self, cue: std::sync::Arc<Vec<f32>>) {
        // A burst of joins is one cue, not a stutter.
        if self.deafened || self.chime_at < self.chime.len() {
            return;
        }
        self.chime = cue;
        self.chime_at = 0;
    }

    pub fn clear(&mut self) {
        self.tracks.clear();
    }

    pub fn remove(&mut self, key: &TrackKey) {
        self.tracks.remove(key);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn seats_go_by_who_came_first() {
        use super::seats;
        assert!(seats(0).is_empty());
        assert_eq!(seats(1), [0.0]);
        assert_eq!(seats(2), [2.0, -1.0]);
        assert_eq!(seats(3), [2.0, -1.0, 0.0]);
        // Up to six: evenly spaced, whole steps apart.
        for n in 3..=6 {
            let mut s = seats(n);
            s.sort_by(f32::total_cmp);
            assert!(n == 3 || s.windows(2).all(|w| w[1] - w[0] == 1.0), "{s:?}");
        }
        // Nobody shares a seat up to eleven, nor sits outside -2..3.
        let mut all = seats(11);
        all.sort_by(f32::total_cmp);
        all.dedup();
        assert_eq!((all.len(), all[0], all[10]), (11, -2.0, 3.0));
        assert_eq!(seats(24).len(), 24);
    }

    #[test]
    fn a_seated_voice_leans_to_its_side() {
        let (l, r) = super::pan_gains(-3.0);
        assert!(l > r && r > 0.3, "{l} {r}");
        let (l, r) = super::pan_gains(0.0);
        assert!((l - 1.0).abs() < 1e-5 && (r - 1.0).abs() < 1e-5);
    }

    use super::*;

    #[test]
    fn a_cue_plays_once_and_not_when_deafened() {
        let cue = std::sync::Arc::new(vec![0.1f32; 48_000 / 10 * 2]);
        let mut m = Mixer::default();
        m.chime(cue.clone());
        let loud: f32 = (0..10)
            .flat_map(|_| m.mix())
            .fold(0.0, |a, s| a.max(s.abs()));
        assert!(loud > 0.05, "{loud}");
        assert!(m.mix().iter().all(|s| s.abs() < 1e-3), "plays once");
        m.deafened = true;
        m.chime(cue);
        assert!(m.mix().iter().all(|s| *s == 0.0));
    }

    #[test]
    fn voice_volume_can_be_changed_per_sender() {
        let peer = [7; 32];
        let mut m = Mixer::default();
        assert_eq!(voice_gain(m.voice_volume, &m.peer_voice_volume, &peer), 1.0);
        m.peer_voice_volume.insert(peer, 0.0);
        assert_eq!(voice_gain(m.voice_volume, &m.peer_voice_volume, &peer), 0.0);
        m.voice_volume = 0.5;
        m.peer_voice_volume.insert(peer, 2.0);
        assert_eq!(voice_gain(m.voice_volume, &m.peer_voice_volume, &peer), 1.0);
        assert_eq!(
            voice_gain(m.voice_volume, &m.peer_voice_volume, &[8; 32]),
            0.5
        );
    }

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
        assert!(m.limiter.gain > 0.95, "{}", m.limiter.gain);
    }
}
