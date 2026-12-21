//! A network simulator for voice: bursty loss, jitter, Wi-Fi style delay
//! spikes and reordering, driven by a seeded generator so every run is the
//! same. The real Opus encoder and jitter buffer run inside it, so it
//! measures what a listener would hear: how much audio had to be guessed,
//! how often it broke up, and how late it was.

use std::time::{Duration, Instant};

use crate::jitter::{JitterBuffer, JitterConfig};
use crate::opus::{Decoder, Encoder, FRAME, Mode};

const FRAME_MS: f64 = 20.0;

/// A link between two people.
#[derive(Clone, Copy, Debug)]
pub struct Link {
    pub name: &'static str,
    /// One-way delay with no queueing, ms.
    pub base_ms: f64,
    /// Mean of the random extra delay (exponential), ms.
    pub jitter_ms: f64,
    /// Chance per packet that a delay spike starts (Wi-Fi scans, mobile
    /// handovers), its height in ms and how many packets it lasts.
    pub spike_chance: f64,
    pub spike_ms: f64,
    pub spike_len: u32,
    /// Average loss and mean burst length, in packets (Gilbert-Elliott).
    pub loss: f64,
    pub burst: f64,
}

impl Link {
    pub const fn new(name: &'static str) -> Self {
        Link {
            name,
            base_ms: 1.0,
            jitter_ms: 0.0,
            spike_chance: 0.0,
            spike_ms: 0.0,
            spike_len: 0,
            loss: 0.0,
            burst: 1.0,
        }
    }

    /// Links people really have, from a LAN to a bad mobile signal.
    pub fn presets() -> Vec<Link> {
        vec![
            Link {
                base_ms: 1.0,
                jitter_ms: 0.5,
                ..Link::new("LAN")
            },
            Link {
                base_ms: 15.0,
                jitter_ms: 4.0,
                spike_chance: 0.002,
                spike_ms: 40.0,
                spike_len: 5,
                loss: 0.005,
                burst: 1.5,
                ..Link::new("good Wi-Fi")
            },
            Link {
                base_ms: 20.0,
                jitter_ms: 15.0,
                spike_chance: 0.004,
                spike_ms: 120.0,
                spike_len: 10,
                loss: 0.02,
                burst: 3.0,
                ..Link::new("busy Wi-Fi")
            },
            Link {
                base_ms: 45.0,
                jitter_ms: 25.0,
                spike_chance: 0.003,
                spike_ms: 200.0,
                spike_len: 12,
                loss: 0.03,
                burst: 2.5,
                ..Link::new("4G mobile")
            },
            Link {
                base_ms: 110.0,
                jitter_ms: 6.0,
                spike_chance: 0.001,
                spike_ms: 60.0,
                spike_len: 5,
                loss: 0.01,
                burst: 2.0,
                ..Link::new("far relay")
            },
            Link {
                base_ms: 60.0,
                jitter_ms: 40.0,
                spike_chance: 0.006,
                spike_ms: 250.0,
                spike_len: 15,
                loss: 0.10,
                burst: 3.0,
                ..Link::new("terrible")
            },
        ]
    }
}

/// One way of sending voice, to compare.
#[derive(Clone, Copy, Debug)]
pub struct Approach {
    pub name: &'static str,
    pub bitrate: i32,
    pub fec: bool,
    /// The loss rate the encoder plans its FEC for, percent.
    pub fec_loss: i32,
    /// Copies of earlier frames carried in each packet (RED), 0 for none.
    pub redundancy: u32,
    /// Deep Redundancy reach in 10 ms units, 0 for none.
    pub dred: i32,
    pub jitter: JitterConfig,
}

/// What a listener got.
#[derive(Clone, Copy, Debug, Default)]
pub struct Report {
    pub frames: u64,
    /// Percent of speech that had to be guessed (lost and not recovered).
    pub guessed: f64,
    /// Percent recovered by FEC or redundancy.
    pub recovered: f64,
    /// Breaks: runs of guessed frames, per minute.
    pub breaks_per_min: f64,
    /// Average per-frame signal-to-noise against a clean decode, dB
    /// (clipped to -10..35; higher is better, lost audio scores -10).
    pub quality: f64,
    /// Mouth-to-buffer-out delay, ms.
    pub delay_avg: f64,
    pub delay_p95: f64,
    pub kbps: f64,
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// A voice-like test signal: a gliding pitch with harmonics and syllables.
pub fn speech(frames: usize) -> Vec<Vec<f32>> {
    let rate = crate::SAMPLE_RATE as f32;
    let mut phase = 0.0f32;
    (0..frames)
        .map(|f| {
            (0..FRAME)
                .map(|i| {
                    let t = (f * FRAME + i) as f32 / rate;
                    let pitch = 130.0 + 40.0 * (t * 0.7).sin() + 15.0 * (t * 3.1).sin();
                    phase += pitch / rate * std::f32::consts::TAU;
                    let syllable = (0.5 + 0.5 * (t * 4.0 * std::f32::consts::TAU).sin()).powf(0.6);
                    let mut s = 0.0;
                    for h in 1..8 {
                        s += (phase * h as f32).sin() / h as f32;
                    }
                    0.18 * s * syllable
                })
                .collect()
        })
        .collect()
}

/// Encodes the signal once per approach; the same packets then go over
/// every link.
pub fn encode(approach: &Approach, signal: &[Vec<f32>]) -> crate::Result<Vec<Vec<u8>>> {
    let mut enc = Encoder::new(Mode::Voice, 1, approach.bitrate)?;
    enc.set_fec(approach.fec, approach.fec_loss);
    enc.set_dtx(false);
    enc.set_dred(approach.dred);
    signal.iter().map(|f| enc.encode(f)).collect()
}

pub fn run(link: &Link, approach: &Approach, packets: &[Vec<u8>], seed: u64) -> Report {
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let start = Instant::now();
    let at = |ms: f64| start + Duration::from_micros((ms.max(0.0) * 1000.0) as u64);
    // Gilbert-Elliott: a good state with no loss and a bad state where
    // everything is lost, sized for the average loss and burst length.
    let to_good = 1.0 / link.burst.max(1.0);
    let to_bad = if link.loss > 0.0 {
        link.loss * to_good / (1.0 - link.loss)
    } else {
        0.0
    };
    let mut bad = false;
    let mut spike_left = 0u32;
    let mut arrivals: Vec<(f64, u32)> = Vec::with_capacity(packets.len());
    let mut bytes = 0usize;
    let red = approach.redundancy as usize;
    for (seq, p) in packets.iter().enumerate() {
        let size = p.len()
            + (1..=red)
                .filter_map(|k| seq.checked_sub(k))
                .map(|k| packets[k].len() + 2)
                .sum::<usize>();
        bytes += size + 9 + 48; // our header, plus UDP/IP/QUIC
        bad = if bad {
            rng.next() >= to_good
        } else {
            rng.next() < to_bad
        };
        if spike_left == 0 && rng.next() < link.spike_chance {
            spike_left = link.spike_len;
        }
        let spike = if spike_left > 0 {
            spike_left -= 1;
            link.spike_ms * spike_left as f64 / link.spike_len.max(1) as f64
        } else {
            0.0
        };
        if bad {
            continue;
        }
        let jitter = -link.jitter_ms * (1.0 - rng.next()).ln();
        let sent = seq as f64 * FRAME_MS;
        arrivals.push((sent + link.base_ms + jitter + spike, seq as u32));
    }
    arrivals.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut jb = JitterBuffer::with_config(approach.jitter).expect("decoder");
    let mut heard: Vec<Option<Vec<f32>>> = vec![None; packets.len()];
    // Quiet frames let go on purpose to cut delay: not a loss.
    let mut let_go = vec![false; packets.len()];
    let mut skipped_before = 0;
    let mut delays = Vec::new();
    let mut breaks = 0u64;
    let mut in_break = false;
    let mut next_arrival = 0;
    // The listener's sound card asks for 20 ms at a steady beat from when the
    // first packet lands.
    let first = arrivals.first().map(|a| a.0).unwrap_or(0.0);
    let end = packets.len() as f64 * FRAME_MS + 2000.0;
    let mut now_ms = first;
    let mut started = false;
    let mut concealed_before = 0;
    while now_ms < end {
        while next_arrival < arrivals.len() && arrivals[next_arrival].0 <= now_ms {
            let seq = arrivals[next_arrival].1 as usize;
            let when = at(arrivals[next_arrival].0);
            jb.push_at(seq as u32, packets[seq].clone(), when);
            for k in 1..=red {
                if let Some(old) = seq.checked_sub(k) {
                    jb.push_at(old as u32, packets[old].clone(), when);
                }
            }
            next_arrival += 1;
        }
        let out = jb.pull_at(at(now_ms));
        started |= out.is_some();
        if let (Some(pcm), Some(slot)) = (&out, jb.last_slot())
            && let Some(h) = heard.get_mut(slot as usize)
        {
            *h = Some(pcm.iter().step_by(2).copied().collect());
        }
        if jb.stats().skipped > skipped_before {
            skipped_before = jb.stats().skipped;
            if let Some(slot) = jb.last_slot().and_then(|s| s.checked_sub(1)) {
                let_go[slot as usize] = true;
            }
        }
        if let Some(seq) = jb.last_played() {
            delays.push(now_ms - seq as f64 * FRAME_MS);
        }
        let concealed = jb.stats().concealed;
        let guessed_now = concealed > concealed_before;
        concealed_before = concealed;
        if guessed_now && !in_break {
            breaks += 1;
        }
        in_break = guessed_now;
        if started && out.is_none() && next_arrival < arrivals.len() {
            // Silence in the middle of speech is a break too.
            if !in_break {
                breaks += 1;
            }
            in_break = true;
        }
        now_ms += FRAME_MS;
    }
    let s = jb.stats();
    let frames = packets.len() as u64;
    delays.sort_by(|a, b| a.total_cmp(b));
    let pct = |n: u64| 100.0 * n as f64 / frames as f64;
    let played = s.played + s.fec + s.dred + s.skipped;
    let quality = score(packets, &heard, &let_go);
    Report {
        quality,
        frames,
        guessed: pct(frames.saturating_sub(played)),
        recovered: pct(s.fec + s.dred),
        breaks_per_min: breaks as f64 / (frames as f64 * FRAME_MS / 60_000.0),
        delay_avg: delays.iter().sum::<f64>() / delays.len().max(1) as f64,
        delay_p95: delays.get(delays.len() * 95 / 100).copied().unwrap_or(0.0),
        kbps: bytes as f64 * 8.0 / (frames as f64 * FRAME_MS),
    }
}

/// Averages several seeds.
pub fn average(link: &Link, approach: &Approach, packets: &[Vec<u8>], seeds: u64) -> Report {
    let mut sum = Report::default();
    for seed in 1..=seeds {
        let r = run(link, approach, packets, seed);
        sum.frames += r.frames;
        sum.guessed += r.guessed;
        sum.recovered += r.recovered;
        sum.quality += r.quality;
        sum.breaks_per_min += r.breaks_per_min;
        sum.delay_avg += r.delay_avg;
        sum.delay_p95 += r.delay_p95;
        sum.kbps += r.kbps;
    }
    let n = seeds as f64;
    Report {
        frames: sum.frames / seeds,
        guessed: sum.guessed / n,
        recovered: sum.recovered / n,
        quality: sum.quality / n,
        breaks_per_min: sum.breaks_per_min / n,
        delay_avg: sum.delay_avg / n,
        delay_p95: sum.delay_p95 / n,
        kbps: sum.kbps / n,
    }
}

/// What a listener hears of the packets a sender really sent (sequence
/// number, bytes), after bursty loss and jitter on `link`: mono at 48 kHz,
/// 20 ms to a tick, silence where nothing plays. Unlike [`run`], the
/// packets may have gaps (pauses the sender did not transmit), so talk
/// spurts, concealment and resyncs all happen.
pub fn play_out(
    sent: &[(u32, Vec<u8>)],
    link: &Link,
    jitter: JitterConfig,
    redundancy: usize,
    seed: u64,
) -> Vec<f32> {
    play_out_traced(sent, link, jitter, redundancy, seed).0
}

/// What the jitter buffer did for each 20 ms tick of [`play_out`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tick {
    Silence,
    Played,
    Recovered,
    Guessed,
    Skipped,
}

/// [`play_out`], and what the buffer did at every tick.
pub fn play_out_traced(
    sent: &[(u32, Vec<u8>)],
    link: &Link,
    jitter: JitterConfig,
    redundancy: usize,
    seed: u64,
) -> (Vec<f32>, Vec<Tick>) {
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let start = Instant::now();
    let at = |ms: f64| start + Duration::from_micros((ms.max(0.0) * 1000.0) as u64);
    let to_good = 1.0 / link.burst.max(1.0);
    let to_bad = if link.loss > 0.0 {
        link.loss * to_good / (1.0 - link.loss)
    } else {
        0.0
    };
    let (mut bad, mut spike_left) = (false, 0u32);
    let by_seq: std::collections::HashMap<u32, usize> =
        sent.iter().enumerate().map(|(i, (s, _))| (*s, i)).collect();
    let mut arrivals: Vec<(f64, usize)> = Vec::with_capacity(sent.len());
    for (i, (seq, _)) in sent.iter().enumerate() {
        bad = if bad {
            rng.next() >= to_good
        } else {
            rng.next() < to_bad
        };
        if spike_left == 0 && rng.next() < link.spike_chance {
            spike_left = link.spike_len;
        }
        let spike = if spike_left > 0 {
            spike_left -= 1;
            link.spike_ms * spike_left as f64 / link.spike_len.max(1) as f64
        } else {
            0.0
        };
        if bad {
            continue;
        }
        let jitter_ms = -link.jitter_ms * (1.0 - rng.next()).ln();
        arrivals.push((*seq as f64 * FRAME_MS + link.base_ms + jitter_ms + spike, i));
    }
    arrivals.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut jb = JitterBuffer::with_config(jitter).expect("decoder");
    let last = sent.last().map_or(0, |s| s.0);
    let end = (last as f64 + 1.0) * FRAME_MS + 2000.0;
    let mut now_ms = arrivals.first().map_or(0.0, |a| a.0);
    let mut next = 0;
    let mut out = Vec::new();
    let mut ticks = Vec::new();
    while now_ms < end {
        while next < arrivals.len() && arrivals[next].0 <= now_ms {
            let (t, i) = arrivals[next];
            let (seq, pkt) = &sent[i];
            jb.push_at(*seq, pkt.clone(), at(t));
            for k in 1..=redundancy as u32 {
                if let Some(&j) = by_seq.get(&seq.wrapping_sub(k)) {
                    jb.push_at(sent[j].0, sent[j].1.clone(), at(t));
                }
            }
            next += 1;
        }
        let before = jb.stats();
        match jb.pull_at(at(now_ms)) {
            Some(pcm) => {
                out.extend(pcm.iter().step_by(2));
                let after = jb.stats();
                ticks.push(if after.skipped > before.skipped {
                    Tick::Skipped
                } else if after.fec > before.fec {
                    Tick::Recovered
                } else if after.concealed > before.concealed {
                    Tick::Guessed
                } else {
                    Tick::Played
                });
            }
            None => {
                out.extend(std::iter::repeat_n(0.0, FRAME));
                ticks.push(Tick::Silence);
            }
        }
        now_ms += FRAME_MS;
    }
    (out, ticks)
}

/// A click or pop in audio: where (sample index) and how big (the jump in
/// the signal's slope, as a share of full scale).
#[derive(Clone, Copy, Debug)]
pub struct Click {
    pub at: usize,
    pub size: f32,
}

/// Finds clicks and pops in mono audio. A click is a sample where the
/// second difference (how sharply the waveform bends) is far above how
/// sharp the sound is around it: sibilants and plosives raise their own
/// surroundings, so they don't count; a step or a spike in quiet or
/// smooth sound does. A step of height `h` shows as `h`.
pub fn clicks(x: &[f32], min_size: f32) -> Vec<Click> {
    const REACH: usize = 240; // 5 ms either side
    const SPARE: usize = 3; // samples around the candidate left out
    const TIMES: f32 = 10.0;
    if x.len() < 2 * REACH + 8 {
        return vec![];
    }
    let d2: Vec<f32> = (2..x.len())
        .map(|i| x[i] - 2.0 * x[i - 1] + x[i - 2])
        .collect();
    let mut pre = Vec::with_capacity(d2.len() + 1);
    pre.push(0f64);
    for v in &d2 {
        pre.push(pre.last().unwrap() + (*v as f64) * (*v as f64));
    }
    let mut found: Vec<Click> = Vec::new();
    for (j, v) in d2.iter().enumerate() {
        let size = v.abs();
        if size < min_size {
            continue;
        }
        let (lo, hi) = (j.saturating_sub(REACH), (j + REACH + 1).min(d2.len()));
        let (xlo, xhi) = (j.saturating_sub(SPARE), (j + SPARE + 1).min(d2.len()));
        let n = (hi - lo) - (xhi - xlo);
        let around = ((pre[hi] - pre[lo]) - (pre[xhi] - pre[xlo])) / n.max(1) as f64;
        if size > TIMES * (around.sqrt() as f32) {
            match found.last_mut() {
                // One event: a step shows on two neighbouring samples.
                Some(c) if j + 2 - c.at <= 8 => c.size = c.size.max(size),
                _ => found.push(Click { at: j + 1, size }),
            }
        }
    }
    found
}

/// Per-frame SNR of what was heard against a clean decode of every packet.
fn score(packets: &[Vec<u8>], heard: &[Option<Vec<f32>>], let_go: &[bool]) -> f64 {
    let mut dec = Decoder::new().expect("decoder");
    let mut total = 0.0;
    let mut counted = 0usize;
    for ((p, h), skip) in packets.iter().zip(heard).zip(let_go) {
        let clean: Vec<f32> = dec.decode(Some(p), false).into_iter().step_by(2).collect();
        if *skip {
            continue;
        }
        counted += 1;
        let snr = match h {
            None => -10.0,
            Some(h) => {
                let signal: f64 = clean.iter().map(|s| (*s as f64).powi(2)).sum();
                let noise: f64 = clean
                    .iter()
                    .zip(h)
                    .map(|(a, b)| ((a - b) as f64).powi(2))
                    .sum();
                if signal < 1e-6 {
                    35.0
                } else {
                    (10.0 * (signal / noise.max(1e-12)).log10()).clamp(-10.0, 35.0)
                }
            }
        };
        total += snr;
    }
    total / counted.max(1) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deep Redundancy and in-band FEC must cut what the listener hears
    /// guessed on a link with 5-10 % bursty loss.
    #[test]
    fn dred_and_fec_reduce_gaps_on_a_lossy_link() {
        let link = Link {
            base_ms: 30.0,
            jitter_ms: 5.0,
            loss: 0.08,
            burst: 3.0,
            ..Link::new("8 % bursty")
        };
        let signal = speech(1500);
        let jitter = JitterConfig::default();
        let mk = |name, bitrate, fec, dred| Approach {
            name,
            bitrate,
            fec,
            fec_loss: 15,
            redundancy: 0,
            dred,
            jitter,
        };
        let go = |a: &Approach| {
            let packets = encode(a, &signal).unwrap();
            average(&link, a, &packets, 6)
        };
        let plain = go(&mk("plain", 40_000, false, 0));
        let fec = go(&mk("fec", 40_000, true, 0));
        let dred = go(&mk("dred", 40_000, false, 100));
        eprintln!(
            "guessed %: plain {:.2} fec {:.2} dred {:.2}; breaks/min {:.1} {:.1} {:.1}; kbps {:.1} {:.1} {:.1}",
            plain.guessed,
            fec.guessed,
            dred.guessed,
            plain.breaks_per_min,
            fec.breaks_per_min,
            dred.breaks_per_min,
            plain.kbps,
            fec.kbps,
            dred.kbps
        );
        assert!(
            plain.guessed > 3.0,
            "the link should hurt: {}",
            plain.guessed
        );
        assert!(fec.guessed < plain.guessed * 0.8);
        assert!(dred.guessed < fec.guessed * 0.6);
        assert!(dred.breaks_per_min < plain.breaks_per_min * 0.6);
    }
}
