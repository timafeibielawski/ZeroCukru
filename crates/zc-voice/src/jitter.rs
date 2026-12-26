//! Per-sender adaptive jitter buffer. It measures how late packets arrive
//! and holds just enough audio to ride that out (40–300 ms), so a steady
//! link gets little delay and a shaky one gets no cracks. It puts packets
//! back in order, hides losses with Opus FEC and concealment, and trims
//! extra delay by skipping quiet frames instead of cutting into speech.

use std::collections::BTreeMap;
use std::time::Instant;

use crate::opus::Decoder;

const FRAME_MS: f64 = 20.0;
/// Least audio held before playing (60 ms).
const MIN_TARGET: usize = 3;
/// Most (240 ms): beyond that, waiting costs more than a lost word.
const MAX_TARGET: usize = 12;
/// More than this and we are far behind; drop the oldest.
const MAX_HELD: usize = 30;
/// A gap this large is a new talk spurt after silence, not loss.
const RESYNC_GAP: i64 = 5;
/// Concealed frames (100 ms) before we treat the sender as silent.
const MAX_CONCEAL: u32 = 5;
/// A sequence number this far behind means the sender restarted.
const RESTART_GAP: u32 = 1000;
/// Frames quieter than this may be skipped to cut delay.
const QUIET: f32 = 0.01;
/// How fast the delay floor creeps up, per packet, so a route that got
/// slower is learned (1 ms a second).
const FLOOR_CREEP_MS: f64 = 0.02;
/// How fast a delay spike is forgotten, per packet (half-life about 3 s);
/// tuned in the voice simulator.
const PEAK_DECAY: f64 = 0.995;

/// How the buffer sizes itself; the default is what calls use, the others
/// are for comparing approaches in the network simulator.
#[derive(Clone, Copy, Debug)]
pub struct JitterConfig {
    /// Least frames held before playing.
    pub min_frames: usize,
    /// Most frames the target may grow to.
    pub max_frames: usize,
    /// Kept on top of the measured jitter, in ms.
    pub margin_ms: f64,
    /// Off: always `min_frames`, as before 0.2.1.
    pub adaptive: bool,
    /// Per packet; how slowly a delay spike is forgotten.
    pub peak_decay: f64,
    /// When the buffer runs dry, cover the gap and wait for the late packet
    /// instead of skipping past it (the buffer grows; quiet frames are let
    /// go later to shrink it again).
    pub wait_for_late: bool,
    /// Frames over the target before quiet frames are let go.
    pub drain_slack: usize,
}

impl Default for JitterConfig {
    fn default() -> Self {
        Self {
            min_frames: MIN_TARGET,
            max_frames: MAX_TARGET,
            margin_ms: 20.0,
            adaptive: true,
            peak_decay: PEAK_DECAY,
            wait_for_late: true,
            drain_slack: 0,
        }
    }
}

/// What happened to each 20 ms of playout.
#[derive(Clone, Copy, Debug, Default)]
pub struct JitterStats {
    /// Frames played from their own packet.
    pub played: u64,
    /// Lost frames rebuilt from the next packet's redundancy.
    pub fec: u64,
    /// Lost frames rebuilt from Deep Redundancy in a later packet.
    pub dred: u64,
    /// Lost frames guessed by concealment.
    pub concealed: u64,
    /// Frames dropped to cut delay.
    pub skipped: u64,
    /// Packets that came after their turn.
    pub late: u64,
}

pub struct JitterBuffer {
    packets: BTreeMap<u32, (Instant, Vec<u8>)>,
    next: Option<u32>,
    /// Last sequence number played or skipped.
    last: Option<u32>,
    concealed: u32,
    decoder: Decoder,
    /// When the first packet came, and its sequence number.
    epoch: Option<(Instant, u32)>,
    /// The smallest delay seen lately, in ms relative to the epoch.
    floor: f64,
    /// How far above the floor packets have arrived lately.
    peak: f64,
    config: JitterConfig,
    stats: JitterStats,
    last_played: Option<u32>,
    slot: Option<u32>,
    /// Set when a pull only covered a gap while waiting: it filled no slot.
    slot_hint: Option<()>,
    /// Blends a step between frames that don't follow each other.
    join: crate::join::Join,
}

impl JitterBuffer {
    pub fn new() -> crate::Result<Self> {
        Self::with_config(JitterConfig::default())
    }

    pub fn with_config(config: JitterConfig) -> crate::Result<Self> {
        Ok(Self {
            packets: BTreeMap::new(),
            next: None,
            last: None,
            concealed: 0,
            decoder: Decoder::new()?,
            epoch: None,
            floor: 0.0,
            peak: 0.0,
            config,
            stats: JitterStats::default(),
            last_played: None,
            slot: None,
            slot_hint: None,
            join: crate::join::Join::new(),
        })
    }

    pub fn stats(&self) -> JitterStats {
        self.stats
    }

    /// The sequence number of the frame the last pull played, if it came
    /// from a packet (its own, or redundancy in the next one).
    pub fn last_played(&self) -> Option<u32> {
        self.last_played
    }

    /// The sequence number whose 20 ms the last pull filled, played,
    /// rebuilt or guessed.
    pub fn last_slot(&self) -> Option<u32> {
        self.slot
    }

    pub fn push(&mut self, seq: u32, packet: Vec<u8>) {
        self.push_at(seq, packet, Instant::now());
    }

    pub fn push_at(&mut self, seq: u32, packet: Vec<u8>, now: Instant) {
        if let Some(last) = self.last
            && seq <= last
        {
            if last - seq < RESTART_GAP {
                self.stats.late += 1;
                return;
            }
            // The sender started a new session.
            self.packets.clear();
            self.next = None;
            self.last = None;
            self.epoch = None;
        }
        if self.packets.contains_key(&seq) {
            return;
        }
        self.measure(seq, now);
        self.packets.insert(seq, (now, packet));
        while self.packets.len() > MAX_HELD {
            self.packets.pop_first();
            if self.next.is_some() {
                self.next = self.packets.keys().next().copied();
            }
        }
    }

    /// Learns how much packets wander from a steady 20 ms beat.
    fn measure(&mut self, seq: u32, now: Instant) {
        let (t0, s0) = *self.epoch.get_or_insert((now, seq));
        let frames = seq.wrapping_sub(s0) as i32 as f64;
        let delay = if now >= t0 {
            now.duration_since(t0).as_secs_f64() * 1000.0
        } else {
            -(t0.duration_since(now).as_secs_f64() * 1000.0)
        } - frames * FRAME_MS;
        if self.packets.is_empty() && self.next.is_none() && self.peak == 0.0 {
            self.floor = delay;
        }
        self.floor = (self.floor + FLOOR_CREEP_MS).min(delay);
        self.peak = (delay - self.floor).max(self.peak * self.config.peak_decay);
    }

    /// Frames to hold before playing.
    pub fn target(&self) -> usize {
        let c = &self.config;
        if !c.adaptive {
            return c.min_frames;
        }
        (((self.peak + c.margin_ms) / FRAME_MS).ceil() as usize).clamp(c.min_frames, c.max_frames)
    }

    /// The next 20 ms of stereo audio, or `None` while the sender is silent.
    pub fn pull(&mut self) -> Option<Vec<f32>> {
        self.pull_at(Instant::now())
    }

    pub fn pull_at(&mut self, now: Instant) -> Option<Vec<f32>> {
        self.last_played = None;
        let mut out = self.pull_inner(now);
        match &mut out {
            Some(pcm) => self.join.frame(pcm),
            None => self.join.silence(),
        }
        let before = self.slot_hint.take();
        self.slot = if out.is_some() && before.is_none() {
            self.next.map(|n| n.wrapping_sub(1))
        } else {
            None
        };
        if let Some(n) = self.next {
            self.last = Some(n.wrapping_sub(1));
        }
        out
    }

    fn ready_to_start(&self, now: Instant) -> bool {
        let target = self.target();
        if self.packets.len() >= target {
            return true;
        }
        // A short "ok" may never fill the buffer: play it once it has waited
        // as long as a full buffer would.
        self.packets.values().next().is_some_and(|(at, _)| {
            now.saturating_duration_since(*at).as_secs_f64() * 1000.0 >= target as f64 * FRAME_MS
        })
    }

    fn pull_inner(&mut self, now: Instant) -> Option<Vec<f32>> {
        // Starting from silence: the first frame fades in, so the sound
        // doesn't jump from nothing to full level (a pop).
        let starting = self.next.is_none();
        let n = match self.next {
            Some(n) => n,
            None if self.ready_to_start(now) => *self.packets.keys().next()?,
            None => return None,
        };
        if let Some((_, p)) = self.packets.remove(&n) {
            self.next = Some(n.wrapping_add(1));
            self.concealed = 0;
            let pcm = self.decoder.decode(Some(&p), false);
            // Behind by more than the buffer needs: let a quiet moment go.
            let held = self.packets.len();
            let target = self.target();
            let max = self.config.max_frames;
            let slack = self.config.drain_slack;
            let skip = held > target + slack && crate::rms(&pcm) < QUIET || held > max + 5;
            if skip && let Some((_, p)) = self.packets.remove(&n.wrapping_add(1)) {
                self.next = Some(n.wrapping_add(2));
                self.stats.skipped += 1;
                self.stats.played += 1;
                self.last_played = Some(n.wrapping_add(1));
                return Some(self.decoder.decode(Some(&p), false));
            }
            self.stats.played += 1;
            self.last_played = Some(n);
            let mut pcm = pcm;
            if starting {
                fade(&mut pcm, 0.0, 1.0);
            }
            return Some(pcm);
        }
        if let Some((&k, _)) = self.packets.first_key_value() {
            if k as i64 - n as i64 > RESYNC_GAP {
                let (_, p) = self.packets.remove(&k)?;
                self.next = Some(k.wrapping_add(1));
                self.concealed = 0;
                self.stats.played += 1;
                self.last_played = Some(k);
                // A jump ahead joins two unrelated moments: fade in.
                let mut pcm = self.decoder.decode(Some(&p), false);
                fade(&mut pcm, 0.0, 1.0);
                return Some(pcm);
            }
            // Lost packet: rebuild it from the next packet's in-band FEC, or
            // from a later packet's Deep Redundancy, before guessing.
            let next = self.packets.get(&n.wrapping_add(1)).map(|(_, p)| p);
            let mut out = match next {
                Some(p) if Decoder::has_fec(p) => {
                    self.stats.fec += 1;
                    self.last_played = Some(n);
                    Some(self.decoder.decode(Some(p), true))
                }
                _ => None,
            };
            if out.is_none() {
                // The nearest later packet that carries DRED reaching back.
                let found = self
                    .packets
                    .range(n.wrapping_add(1)..)
                    .find_map(|(&k, (_, p))| {
                        let back = k.wrapping_sub(n) as usize;
                        (back <= RESYNC_GAP as usize).then(|| self.decoder.decode_dred(p, back))?
                    });
                if let Some(pcm) = found {
                    self.stats.dred += 1;
                    self.last_played = Some(n);
                    out = Some(pcm);
                }
            }
            // Nothing to rebuild it from: the decoder guesses.
            let out = out.unwrap_or_else(|| {
                self.stats.concealed += 1;
                self.decoder.decode(None, false)
            });
            self.next = Some(n.wrapping_add(1));
            return Some(out);
        }
        if self.concealed < MAX_CONCEAL {
            self.concealed += 1;
            self.stats.concealed += 1;
            if self.config.wait_for_late {
                self.slot_hint = Some(());
            } else {
                self.next = Some(n.wrapping_add(1));
            }
            // Guessed frames fade out step by step and reach silence on the
            // last one, so a sender going quiet never ends in a cut.
            let mut pcm = self.decoder.decode(None, false);
            let steps = MAX_CONCEAL as f32;
            let from = 1.0 - (self.concealed - 1) as f32 / steps;
            fade(&mut pcm, from, from - 1.0 / steps);
            return Some(pcm);
        }
        self.next = None;
        None
    }
}

/// Ramps a frame's gain from `from` to `to` (interleaved channels share a
/// step).
fn fade(pcm: &mut [f32], from: f32, to: f32) {
    let ch = crate::opus::Decoder::CHANNELS;
    let n = (pcm.len() / ch).max(1) as f32;
    for (i, frame) in pcm.chunks_mut(ch).enumerate() {
        let g = from + (to - from) * (i as f32 + 1.0) / n;
        for s in frame {
            *s *= g;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opus::{Encoder, FRAME, Mode};
    use std::time::Duration;

    fn packets(n: usize) -> Vec<Vec<u8>> {
        let mut enc = Encoder::new(Mode::Voice, 1, 24_000).unwrap();
        (0..n)
            .map(|i| {
                let frame: Vec<f32> = (0..FRAME)
                    .map(|j| 0.3 * (((i * FRAME + j) as f32) * 0.05).sin())
                    .collect();
                enc.encode(&frame).unwrap()
            })
            .collect()
    }

    #[test]
    fn reorders_conceals_and_resyncs() {
        let p = packets(30);
        let mut jb = JitterBuffer::new().unwrap();
        assert!(jb.pull().is_none(), "nothing before prebuffer");
        // Out of order, with seq 3 lost.
        for seq in [1u32, 0, 2, 4, 5] {
            jb.push(seq, p[seq as usize].clone());
        }
        let mut played = 0;
        while jb.pull().is_some() {
            played += 1;
        }
        // 0..=5 (3 recovered via FEC) plus the concealed tail.
        assert_eq!(played, 6 + MAX_CONCEAL as usize);
        // A late packet is ignored.
        jb.push(2, p[2].clone());
        assert!(jb.pull().is_none());
        // A new talk spurt far ahead restarts playback.
        jb.push(20, p[20].clone());
        assert!(jb.pull().is_none(), "one packet is not enough to start");
        for seq in 21..20 + MIN_TARGET as u32 {
            jb.push(seq, p[seq as usize].clone());
        }
        assert!(jb.pull().is_some());
    }

    #[test]
    fn talk_spurts_start_and_end_without_a_jump() {
        let p = packets(12);
        let mut jb = JitterBuffer::new().unwrap();
        for (seq, pk) in p.iter().enumerate() {
            jb.push(seq as u32, pk.clone());
        }
        let mut frames = vec![];
        while let Some(f) = jb.pull() {
            frames.push(f);
        }
        let ch = crate::opus::Decoder::CHANNELS;
        let edge = |f: &[f32], start: bool| {
            let n = f.len() / ch;
            let range = if start {
                0..ch * 2
            } else {
                (n - 2) * ch..n * ch
            };
            f[range].iter().fold(0f32, |a, s| a.max(s.abs()))
        };
        // Silence before: the first samples are near zero, not 0.3.
        assert!(edge(&frames[0], true) < 0.01, "{}", edge(&frames[0], true));
        // Then the sender stops: the guessed tail ends in silence.
        let last = frames.last().unwrap();
        assert!(edge(last, false) < 1e-3, "{}", edge(last, false));
    }

    #[test]
    fn a_shaky_link_gets_a_deeper_buffer() {
        let p = packets(60);
        let t0 = Instant::now();
        let mut steady = JitterBuffer::new().unwrap();
        let mut shaky = JitterBuffer::new().unwrap();
        for (i, pkt) in p.iter().enumerate() {
            let on_time = t0 + Duration::from_millis(i as u64 * 20);
            steady.push_at(i as u32, pkt.clone(), on_time);
            // Every other packet is 100 ms late.
            let late = if i % 2 == 1 { 100 } else { 0 };
            shaky.push_at(i as u32, pkt.clone(), on_time + Duration::from_millis(late));
        }
        assert_eq!(steady.target(), MIN_TARGET);
        assert!(shaky.target() >= 5, "{}", shaky.target());
    }
}

/// Looks for crashes: sound that arrives lost, late, twice, cut or damaged.
#[cfg(test)]
mod crash_hunt {
    use super::*;
    use crate::opus::{Encoder, FRAME, Mode};

    #[test]
    fn takes_any_packet() {
        let secs = std::env::var("ZC_HUNT_SECS").map_or(1, |s| s.parse().unwrap());
        let until = Instant::now() + std::time::Duration::from_secs(secs);
        let clips: Vec<Vec<Vec<u8>>> = [(Mode::Voice, 1), (Mode::Music, 2)]
            .into_iter()
            .map(|(mode, ch)| {
                let mut e = Encoder::new(mode, ch, 64_000).unwrap();
                e.set_fec(true, 20);
                e.set_dred(20);
                (0..100usize)
                    .map(|f| {
                        let pcm: Vec<f32> = (0..FRAME * ch)
                            .map(|i| ((f * FRAME * ch + i) as f32 * 0.05).sin() * 0.4)
                            .collect();
                        e.encode(&pcm).unwrap()
                    })
                    .collect()
            })
            .collect();
        std::thread::scope(|s| {
            for n in 0..4u64 {
                let clips = &clips;
                s.spawn(move || {
                    let mut x = (n + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                    let mut r = move |n: usize| {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        (x % n as u64) as usize
                    };
                    let mut rounds = 0;
                    while Instant::now() < until {
                        let mut j = JitterBuffer::new().unwrap();
                        let mut seq = [0, 5, u32::MAX - 20][r(3)];
                        for _ in 0..200 {
                            let clip = &clips[r(2)];
                            seq = match r(30) {
                                0 => r(usize::from(u16::MAX)) as u32,
                                1 => seq.wrapping_sub(r(9) as u32),
                                2 => seq.wrapping_add(r(40) as u32),
                                _ => seq.wrapping_add(1),
                            };
                            let mut p = clip[r(clip.len())].clone();
                            match r(8) {
                                0 => p.truncate(r(p.len() + 1)),
                                1 if !p.is_empty() => {
                                    let at = r(p.len());
                                    p[at] ^= 1 << r(8);
                                }
                                2 => p = (0..r(1300)).map(|_| r(256) as u8).collect(),
                                _ => {}
                            }
                            j.push(seq, p);
                            for _ in 0..r(3) {
                                if let Some(pcm) = j.pull() {
                                    assert_eq!(pcm.len(), FRAME * 2);
                                }
                            }
                        }
                        rounds += 1;
                    }
                    println!("{n}: {rounds} rounds");
                });
            }
        });
    }
}
