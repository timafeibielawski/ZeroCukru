//! Per-sender jitter buffer: puts packets back in order, hides losses with
//! Opus FEC or concealment, and restarts cleanly after silence (DTX).

use std::collections::BTreeMap;

use crate::opus::Decoder;

/// Packets held before playback starts (40 ms).
const PREBUFFER: usize = 2;
/// More than this and we are lagging; drop the oldest.
const MAX_HELD: usize = 8;
/// A gap this large is a new talk spurt after silence, not loss.
const RESYNC_GAP: i64 = 5;
/// Concealed frames before we treat the sender as silent.
const MAX_CONCEAL: u32 = 2;
/// A sequence number this far behind means the sender restarted.
const RESTART_GAP: u32 = 1000;

pub struct JitterBuffer {
    packets: BTreeMap<u32, Vec<u8>>,
    next: Option<u32>,
    /// Last sequence number played or skipped.
    last: Option<u32>,
    concealed: u32,
    decoder: Decoder,
}

impl JitterBuffer {
    pub fn new() -> crate::Result<Self> {
        Ok(Self {
            packets: BTreeMap::new(),
            next: None,
            last: None,
            concealed: 0,
            decoder: Decoder::new()?,
        })
    }

    pub fn push(&mut self, seq: u32, packet: Vec<u8>) {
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
        }
        self.packets.insert(seq, packet);
        while self.packets.len() > MAX_HELD {
            self.packets.pop_first();
            self.next = self.packets.keys().next().copied();
        }
    }

    /// The next 20 ms of stereo audio, or `None` while the sender is silent.
    pub fn pull(&mut self) -> Option<Vec<f32>> {
        let out = self.pull_inner();
        if let Some(n) = self.next {
            self.last = Some(n.wrapping_sub(1));
        }
        out
    }

    fn pull_inner(&mut self) -> Option<Vec<f32>> {
        let n = match self.next {
            Some(n) => n,
            None if self.packets.len() >= PREBUFFER => *self.packets.keys().next()?,
            None => return None,
        };
        if let Some(p) = self.packets.remove(&n) {
            self.next = Some(n.wrapping_add(1));
            self.concealed = 0;
            return Some(self.decoder.decode(Some(&p), false));
        }
        if let Some((&k, _)) = self.packets.first_key_value() {
            if k as i64 - n as i64 > RESYNC_GAP {
                let p = self.packets.remove(&k)?;
                self.next = Some(k.wrapping_add(1));
                self.concealed = 0;
                return Some(self.decoder.decode(Some(&p), false));
            }
            // Lost packet: recover it from the next one's FEC if we have it.
            let out = match self.packets.get(&n.wrapping_add(1)) {
                Some(p) => self.decoder.decode(Some(p), true),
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
        // 0..=5 (3 recovered via FEC) plus two concealed frames.
        assert_eq!(played, 6 + 2);
        // A late packet is ignored.
        jb.push(2, p[2].clone());
        assert!(jb.pull().is_none());
        // A new talk spurt far ahead restarts playback.
        jb.push(20, p[20].clone());
        assert!(jb.pull().is_none(), "one packet is not enough to start");
        jb.push(21, p[21].clone());
        assert!(jb.pull().is_some());
    }
}
