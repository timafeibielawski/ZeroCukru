//! Connection numbers for the stats panel: everything is measured locally
//! (no probe packets), kept a minute deep for the little graphs.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::time::{Duration, Instant};

/// How far back the round-trip graphs reach.
pub const HISTORY: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Default)]
pub struct PeerStat {
    pub name: String,
    pub key: [u8; 32],
    pub direct: bool,
    /// Relay server host while the path goes through one.
    pub relay: Option<String>,
    pub rtt_ms: f32,
    /// Round trips of the last minute, oldest first.
    pub rtt_history: Vec<f32>,
    /// Times the path switched between direct and relayed.
    pub path_changes: u32,
}

#[derive(Clone, Debug, Default)]
pub struct SpeakerStat {
    pub name: String,
    /// Percent of their packets lost, only while they talk.
    pub loss: Option<f32>,
    /// Audio the jitter buffer holds for them, ms.
    pub delay_ms: u32,
    pub played: u64,
    /// Lost frames rebuilt from FEC, and from Deep Redundancy.
    pub fec: u64,
    pub dred: u64,
    /// Lost frames the decoder had to guess.
    pub concealed: u64,
}

#[derive(Clone, Debug, Default)]
pub struct MyVoice {
    pub in_call: bool,
    /// Microphone level, 0..1.
    pub level: f32,
    /// Percent of recent time the gate was open.
    pub gate_open_pct: f32,
    pub tier: &'static str,
    pub bitrate: u32,
    pub fec: bool,
    /// Deep Redundancy reach in ms, 0 = off.
    pub dred_ms: u32,
    /// Worst listener, as the encoder sees it.
    pub worst_loss_pct: f32,
    pub worst_rtt_ms: u32,
}

#[derive(Clone, Debug, Default)]
pub struct StreamOut {
    pub name: String,
    pub sound_only: bool,
    /// The bitrate of its sound, 0 without any.
    pub sound_kbps: u32,
    pub height: u64,
    pub fps: f64,
    pub bitrate_mbit: f64,
    pub encoder: String,
    pub dropped_per_s: f64,
    pub late_frames: u32,
    /// "free", or what the link was seen to carry, in Mbit/s.
    pub limit_mbit: Option<f64>,
    pub draining: bool,
    pub viewers: usize,
}

#[derive(Clone, Debug, Default)]
pub struct StreamIn {
    pub width: usize,
    pub height: usize,
    pub fps: f64,
    pub shown_fps: f64,
    pub mbit: f64,
    pub dropped_per_s: f64,
    pub decode_ms: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Totals {
    pub up_kbps: f64,
    pub down_kbps: f64,
    pub up_bytes: u64,
    pub down_bytes: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Stats {
    /// Traffic goes past a VPN, if there is one.
    pub around_vpn: bool,
    pub peers: Vec<PeerStat>,
    pub speakers: Vec<SpeakerStat>,
    pub voice: MyVoice,
    pub streams_out: Vec<StreamOut>,
    pub stream_in: Option<StreamIn>,
    pub totals: Totals,
}

/// What persists between samples: graphs, path changes and byte totals.
#[derive(Default)]
pub struct History {
    rtt: HashMap<[u8; 32], VecDeque<(Instant, f32)>>,
    path: HashMap<[u8; 32], (bool, u32)>,
    /// Per peer: last counters seen, so a reconnect adds to the total
    /// instead of resetting it.
    bytes: HashMap<[u8; 32], (u64, u64)>,
    up_total: u64,
    down_total: u64,
    last: Option<(Instant, u64, u64)>,
    rate: (f64, f64),
}

impl History {
    pub fn note_peer(
        &mut self,
        now: Instant,
        key: [u8; 32],
        rtt_ms: f32,
        direct: bool,
    ) -> (Vec<f32>, u32) {
        let q = self.rtt.entry(key).or_default();
        q.push_back((now, rtt_ms));
        while q
            .front()
            .is_some_and(|(t, _)| now.duration_since(*t) > HISTORY)
        {
            q.pop_front();
        }
        let hist = q.iter().map(|(_, v)| *v).collect();
        let e = self.path.entry(key).or_insert((direct, 0));
        if e.0 != direct {
            e.0 = direct;
            e.1 += 1;
        }
        (hist, e.1)
    }

    /// Adds the connections' byte counters and works out the current rate.
    pub fn note_traffic(&mut self, now: Instant, conns: &[([u8; 32], u64, u64)]) -> Totals {
        for (k, tx, rx) in conns {
            let (ptx, prx) = self.bytes.insert(*k, (*tx, *rx)).unwrap_or((0, 0));
            // A smaller number means a new connection: it all counts.
            self.up_total += if *tx >= ptx { tx - ptx } else { *tx };
            self.down_total += if *rx >= prx { rx - prx } else { *rx };
        }
        if let Some((t, u, d)) = self.last {
            let dt = now.duration_since(t).as_secs_f64();
            if dt >= 0.4 {
                self.rate = (
                    self.up_total.saturating_sub(u) as f64 * 8.0 / 1000.0 / dt,
                    self.down_total.saturating_sub(d) as f64 * 8.0 / 1000.0 / dt,
                );
                self.last = Some((now, self.up_total, self.down_total));
            }
        } else {
            self.last = Some((now, self.up_total, self.down_total));
        }
        Totals {
            up_kbps: self.rate.0,
            down_kbps: self.rate.1,
            up_bytes: self.up_total,
            down_bytes: self.down_total,
        }
    }
}

pub fn bytes_text(n: u64) -> String {
    let n = n as f64;
    if n >= 1e9 {
        format!("{:.2} GB", n / 1e9)
    } else if n >= 1e6 {
        format!("{:.1} MB", n / 1e6)
    } else {
        format!("{:.0} kB", n / 1e3)
    }
}

impl Stats {
    /// A plain-text snapshot for bug reports.
    pub fn to_text(&self) -> String {
        let mut o = String::from("ZeroCukru stats\n");
        let _ = writeln!(
            o,
            "network: up {:.0} kbit/s, down {:.0} kbit/s; session {} up, {} down",
            self.totals.up_kbps,
            self.totals.down_kbps,
            bytes_text(self.totals.up_bytes),
            bytes_text(self.totals.down_bytes)
        );
        if self.around_vpn {
            let _ = writeln!(o, "going around a VPN");
        }
        for p in &self.peers {
            let route = match (&p.relay, p.direct) {
                (Some(r), _) => format!("relay {r}"),
                (None, true) => "direct".into(),
                (None, false) => "relay".into(),
            };
            let _ = writeln!(
                o,
                "peer {}: {route}, {:.0} ms, {} path changes",
                p.name, p.rtt_ms, p.path_changes
            );
        }
        let v = &self.voice;
        if v.in_call {
            let _ = writeln!(
                o,
                "my voice: level {:.0}%, gate open {:.0}%, tier {}, {} kbit/s, FEC {}, DRED {} ms, worst listener {:.1}% loss {} ms",
                v.level * 100.0,
                v.gate_open_pct,
                v.tier,
                v.bitrate / 1000,
                if v.fec { "on" } else { "off" },
                v.dred_ms,
                v.worst_loss_pct,
                v.worst_rtt_ms
            );
        }
        for s in &self.speakers {
            let loss = s.loss.map_or("n/a".into(), |l| format!("{l:.1}%"));
            let _ = writeln!(
                o,
                "hearing {}: loss {loss}, buffer {} ms, played {}, FEC {}, DRED {}, guessed {}",
                s.name, s.delay_ms, s.played, s.fec, s.dred, s.concealed
            );
        }
        for s in &self.streams_out {
            if s.sound_only {
                let _ = writeln!(
                    o,
                    "my stream ({}): sound only, {} kbit/s, {} listeners",
                    s.name, s.sound_kbps, s.viewers
                );
                continue;
            }
            let _ = writeln!(
                o,
                "my stream ({}): {}p {:.0} fps {:.1} Mbit/s, sound {} kbit/s, {}, {:.0} dropped/s, {} late, {}, {} viewers",
                s.name,
                s.height,
                s.fps,
                s.bitrate_mbit,
                s.sound_kbps,
                s.encoder,
                s.dropped_per_s,
                s.late_frames,
                match (s.draining, s.limit_mbit) {
                    (true, _) => "draining backlog".to_string(),
                    (_, Some(l)) => format!("limited near {l:.1} Mbit/s"),
                    _ => "rate free".into(),
                },
                s.viewers
            );
        }
        if let Some(s) = &self.stream_in {
            let _ = writeln!(
                o,
                "watching: {}x{} {:.0} fps (shown {:.0}) {:.1} Mbit/s, decode {:.1} ms, {:.0} dropped/s",
                s.width, s.height, s.fps, s.shown_fps, s.mbit, s.decode_ms, s.dropped_per_s
            );
        }
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_keeps_a_minute_and_counts_path_changes() {
        let mut h = History::default();
        let t0 = Instant::now();
        let k = [1u8; 32];
        for i in 0..100 {
            h.note_peer(t0 + Duration::from_secs(i), k, 20.0 + i as f32, true);
        }
        let (hist, changes) = h.note_peer(t0 + Duration::from_secs(100), k, 5.0, false);
        assert!(hist.len() <= 62 && hist.len() >= 60, "{}", hist.len());
        assert_eq!(changes, 1);
    }

    #[test]
    fn totals_survive_a_reconnect_and_give_a_rate() {
        let mut h = History::default();
        let t0 = Instant::now();
        let k = [2u8; 32];
        h.note_traffic(t0, &[(k, 1000, 2000)]);
        let t = h.note_traffic(t0 + Duration::from_secs(1), &[(k, 126_000, 2000)]);
        assert!((t.up_kbps - 1000.0).abs() < 1.0, "{}", t.up_kbps);
        // Reconnected: counters restart low.
        let t = h.note_traffic(t0 + Duration::from_secs(2), &[(k, 500, 100)]);
        assert_eq!(t.up_bytes, 126_000 + 500);
        assert_eq!(t.down_bytes, 2000 + 100);
    }

    #[test]
    fn text_snapshot_lists_the_parts() {
        let s = Stats {
            peers: vec![PeerStat {
                name: "ann".into(),
                direct: true,
                rtt_ms: 31.0,
                ..Default::default()
            }],
            ..Default::default()
        };
        let t = s.to_text();
        assert!(t.contains("peer ann: direct, 31 ms"));
    }
}
