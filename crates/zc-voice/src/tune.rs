//! How the voice encoder is set up for the worst link among the listeners.
//!
//! A clean link gets the plain 40 kbit/s stream. As loss or delay grows the
//! encoder adds Deep Redundancy (DRED, Opus 1.5+: a compact neural copy of
//! up to a second of earlier audio inside each packet) and trades some base
//! quality for it. Packets stay ordinary Opus packets, so older peers
//! decode them as before and simply don't use the extra. In-band FEC is
//! off in these tiers: with it on libopus gives DRED a much smaller share
//! (about one 40 ms chunk instead of the whole window), and DRED covers
//! what FEC did. Older listeners are covered by the RED copies the app
//! sends per listener from their loss reports.

use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Tier {
    /// Loss under 1 % and round trip under 80 ms.
    #[default]
    Clean,
    /// Loss 1-5 % or round trip 80-200 ms.
    Moderate,
    /// Loss over 5 % or round trip over 200 ms.
    Bad,
}

impl Tier {
    pub fn name(self) -> &'static str {
        match self {
            Tier::Clean => "clean",
            Tier::Moderate => "moderate",
            Tier::Bad => "bad",
        }
    }

    pub fn index(self) -> u8 {
        self as u8
    }

    pub fn from_index(i: u8) -> Tier {
        match i {
            1 => Tier::Moderate,
            2 => Tier::Bad,
            _ => Tier::Clean,
        }
    }
}

/// What the encoder is told for a tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Total bits per second, redundancy included.
    pub bitrate: i32,
    pub fec: bool,
    /// The loss rate the encoder plans for, in percent (sizes FEC and DRED).
    pub loss_percent: i32,
    /// DRED reach in 10 ms units; 0 is off.
    pub dred: i32,
}

/// Settings for `tier`, given the worst loss measured (per thousand).
pub fn settings(tier: Tier, loss_permille: u16) -> Settings {
    let measured = (loss_permille as i32 + 5) / 10;
    match tier {
        Tier::Clean => Settings {
            bitrate: 40_000,
            fec: false,
            loss_percent: 0,
            dred: 0,
        },
        Tier::Moderate => Settings {
            bitrate: 40_000,
            fec: false,
            loss_percent: measured.clamp(3, 10),
            // 400 ms
            dred: 40,
        },
        Tier::Bad => Settings {
            bitrate: 32_000,
            fec: false,
            loss_percent: measured.clamp(10, 30),
            // 1 s, the most DRED carries
            dred: 100,
        },
    }
}

/// How long a worse tier must have been wanted before we move (a loss
/// spike or two shouldn't flip the encoder).
const WORSE_AFTER: Duration = Duration::from_secs(2);
/// How long things must look better before stepping down.
const BETTER_AFTER: Duration = Duration::from_secs(10);

/// Picks the tier from loss (per thousand) and round trip (ms), with
/// hysteresis: it steps up quickly and down slowly, and the thresholds for
/// leaving a tier sit below those for entering it.
#[derive(Debug)]
pub struct Tuner {
    tier: Tier,
    /// The tier the numbers ask for now, and since when.
    wanted: Tier,
    wanted_since: Instant,
}

impl Tuner {
    pub fn new(now: Instant) -> Self {
        Self {
            tier: Tier::Clean,
            wanted: Tier::Clean,
            wanted_since: now,
        }
    }

    pub fn tier(&self) -> Tier {
        self.tier
    }

    /// What the numbers alone ask for, given the tier we are in (so the exit
    /// thresholds are lower than the entry ones).
    fn wanted_for(&self, loss_permille: u16, rtt_ms: f32) -> Tier {
        let (l, r) = (loss_permille as f32 / 10.0, rtt_ms);
        let (bad_l, bad_r, mod_l, mod_r) = match self.tier {
            Tier::Bad => (4.0, 170.0, 0.5, 65.0),
            Tier::Moderate => (5.0, 200.0, 0.5, 65.0),
            Tier::Clean => (5.0, 200.0, 1.0, 80.0),
        };
        if l > bad_l || r > bad_r {
            Tier::Bad
        } else if l >= mod_l || r >= mod_r {
            Tier::Moderate
        } else {
            Tier::Clean
        }
    }

    /// Feeds the worst numbers among the listeners; returns the tier to use.
    pub fn update(&mut self, now: Instant, loss_permille: u16, rtt_ms: f32) -> Tier {
        let want = self.wanted_for(loss_permille, rtt_ms);
        if want != self.wanted {
            self.wanted = want;
            self.wanted_since = now;
        }
        let held = now.saturating_duration_since(self.wanted_since);
        if want > self.tier && held >= WORSE_AFTER {
            self.tier = want;
        } else if want < self.tier && held >= BETTER_AFTER {
            // One step at a time.
            self.tier = if self.tier == Tier::Bad && want == Tier::Clean {
                Tier::Moderate
            } else {
                want
            };
            self.wanted_since = now;
        }
        self.tier
    }
}

impl PartialOrd for Tier {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Tier {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.index().cmp(&other.index())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(t0: Instant, s: u64) -> Instant {
        t0 + Duration::from_secs(s)
    }

    #[test]
    fn clean_link_stays_clean_and_plain() {
        let t0 = Instant::now();
        let mut t = Tuner::new(t0);
        for s in 0..30 {
            assert_eq!(t.update(secs(t0, s), 2, 30.0), Tier::Clean);
        }
        let s = settings(Tier::Clean, 2);
        assert!(!s.fec);
        assert_eq!(s.dred, 0);
        assert_eq!(s.bitrate, 40_000);
    }

    #[test]
    fn worse_needs_a_couple_of_seconds_better_needs_ten() {
        let t0 = Instant::now();
        let mut t = Tuner::new(t0);
        // One bad second is not enough.
        assert_eq!(t.update(secs(t0, 0), 30, 40.0), Tier::Clean);
        assert_eq!(t.update(secs(t0, 1), 0, 40.0), Tier::Clean);
        // 3 % loss for 2 s: moderate.
        assert_eq!(t.update(secs(t0, 2), 30, 40.0), Tier::Clean);
        assert_eq!(t.update(secs(t0, 4), 30, 40.0), Tier::Moderate);
        // 8 % loss: bad after 2 s.
        assert_eq!(t.update(secs(t0, 5), 80, 40.0), Tier::Moderate);
        assert_eq!(t.update(secs(t0, 7), 80, 40.0), Tier::Bad);
        // Better again: slow, and stepwise.
        assert_eq!(t.update(secs(t0, 8), 0, 40.0), Tier::Bad);
        assert_eq!(t.update(secs(t0, 17), 0, 40.0), Tier::Bad);
        assert_eq!(t.update(secs(t0, 18), 0, 40.0), Tier::Moderate);
        assert_eq!(t.update(secs(t0, 27), 0, 40.0), Tier::Moderate);
        assert_eq!(t.update(secs(t0, 28), 0, 40.0), Tier::Clean);
    }

    #[test]
    fn delay_alone_moves_the_tier() {
        let t0 = Instant::now();
        let mut t = Tuner::new(t0);
        t.update(secs(t0, 0), 0, 120.0);
        assert_eq!(t.update(secs(t0, 3), 0, 120.0), Tier::Moderate);
        t.update(secs(t0, 4), 0, 250.0);
        assert_eq!(t.update(secs(t0, 7), 0, 250.0), Tier::Bad);
    }

    #[test]
    fn no_flapping_on_the_edge() {
        let t0 = Instant::now();
        let mut t = Tuner::new(t0);
        t.update(secs(t0, 0), 30, 40.0);
        t.update(secs(t0, 3), 30, 40.0);
        assert_eq!(t.tier(), Tier::Moderate);
        // Hovering around 1 % (above the 0.5 % exit line) never lets go.
        for s in 4..60 {
            let loss = if s % 2 == 0 { 12 } else { 8 };
            assert_eq!(t.update(secs(t0, s), loss, 40.0), Tier::Moderate);
        }
    }

    #[test]
    fn tiers_map_to_encoder_settings() {
        let m = settings(Tier::Moderate, 30);
        assert!(!m.fec);
        assert_eq!(m.loss_percent, 3);
        assert!((30..=50).contains(&m.dred));
        let b = settings(Tier::Bad, 150);
        assert_eq!(b.bitrate, 32_000);
        assert_eq!(b.dred, 100);
        assert_eq!(b.loss_percent, 15);
    }
}
