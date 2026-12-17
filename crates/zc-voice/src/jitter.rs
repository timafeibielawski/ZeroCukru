//! Per-sender adaptive jitter buffer. It measures how late packets arrive
//! and holds just enough audio to ride that out (40–300 ms), so a steady
//! link gets little delay and a shaky one gets no cracks. It puts packets
//! back in order, hides losses with Opus FEC and concealment, and trims
//! extra delay by skipping quiet frames instead of cutting into speech.

use std::collections::BTreeMap;
use std::time::Instant;

use crate::opus::Decoder;

const FRAME_MS: f64 = 20.0;
/// Least audio held before playing (40 ms).
const MIN_TARGET: usize = 2;
/// Most (300 ms): beyond that, waiting costs more than a lost word.
const MAX_TARGET: usize = 15;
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
/// How fast a delay spike is forgotten, per packet (half-life about 9 s).
const PEAK_DECAY: f64 = 0.9985;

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
}

impl JitterBuffer {
    pub fn new() -> crate::Result<Self> {
        Ok(Self {
            packets: BTreeMap::new(),
            next: None,
            last: None,
            concealed: 0,
            decoder: Decoder::new()?,
            epoch: None,
            floor: 0.0,
            peak: 0.0,
        })
    }

    pub fn push(&mut self, seq: u32, packet: Vec<u8>) {
        self.push_at(seq, packet, Instant::now());
    }

    fn push_at(&mut self, seq: u32, packet: Vec<u8>, now: Instant) {
        if let Some(last) = self.last
            && seq <= last
        {
            if last - seq < RESTART_GAP {
                return; // too late
            }
            // The sender started a new session.
            self.packets.clear();
            self.next = None;
            self.last = None;
            self.epoch = None;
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
        let delay = now.duration_since(t0).as_secs_f64() * 1000.0 - frames * FRAME_MS;
        if self.packets.is_empty() && self.next.is_none() && self.peak == 0.0 {
            self.floor = delay;
        }
        self.floor = (self.floor + FLOOR_CREEP_MS).min(delay);
        self.peak = (delay - self.floor).max(self.peak * PEAK_DECAY);
    }

    /// Frames to hold before playing.
    pub fn target(&self) -> usize {
        (((self.peak + 10.0) / FRAME_MS).ceil() as usize).clamp(MIN_TARGET, MAX_TARGET)
    }

    /// The next 20 ms of stereo audio, or `None` while the sender is silent.
    pub fn pull(&mut self) -> Option<Vec<f32>> {
        let out = self.pull_inner();
        if let Some(n) = self.next {
            self.last = Some(n.wrapping_sub(1));
        }
        out
    }

    fn ready_to_start(&self) -> bool {
        let target = self.target();
        if self.packets.len() >= target {
            return true;
        }
        // A short "ok" may never fill the buffer: play it once it has waited
        // as long as a full buffer would.
        self.packets
            .values()
            .next()
            .is_some_and(|(at, _)| at.elapsed().as_secs_f64() * 1000.0 >= target as f64 * FRAME_MS)
    }

    fn pull_inner(&mut self) -> Option<Vec<f32>> {
        let n = match self.next {
            Some(n) => n,
            None if self.ready_to_start() => *self.packets.keys().next()?,
            None => return None,
        };
        if let Some((_, p)) = self.packets.remove(&n) {
            self.next = Some(n.wrapping_add(1));
            self.concealed = 0;
            let pcm = self.decoder.decode(Some(&p), false);
            // Behind by more than the buffer needs: let a quiet moment go.
            let held = self.packets.len();
            let target = self.target();
            let skip = held > target + 2 && crate::rms(&pcm) < QUIET || held > MAX_TARGET + 5;
            if skip && let Some((_, p)) = self.packets.remove(&n.wrapping_add(1)) {
                self.next = Some(n.wrapping_add(2));
                return Some(self.decoder.decode(Some(&p), false));
            }
            return Some(pcm);
        }
        if let Some((&k, _)) = self.packets.first_key_value() {
            if k as i64 - n as i64 > RESYNC_GAP {
                let (_, p) = self.packets.remove(&k)?;
                self.next = Some(k.wrapping_add(1));
                self.concealed = 0;
                return Some(self.decoder.decode(Some(&p), false));
            }
            // Lost packet: recover it from the next one's FEC if we have it.
            let out = match self.packets.get(&n.wrapping_add(1)) {
                Some((_, p)) => self.decoder.decode(Some(p), true),
                None => self.decoder.decode(None, false),
            };
            self.next = Some(n.wrapping_add(1));
            return Some(out);
        }
        if self.concealed < MAX_CONCEAL {
            self.concealed += 1;
            self.next = Some(n.wrapping_add(1));
            return Some(self.decoder.decode(None, false));
        }
        self.next = None;
        None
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
        jb.push(21, p[21].clone());
        assert!(jb.pull().is_some());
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
