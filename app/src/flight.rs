//! What the link to a viewer really carries. A frame handed to the QUIC
//! connection only lands in its send buffer (up to 10 MB, 100 streams), so
//! a slow link doesn't push back for seconds; the viewer's picture just
//! falls further behind. The peer's acknowledgements are the honest
//! signal: [`Flight`] follows each frame until it is acknowledged, and
//! [`RateControl`] turns that into the bitrate to encode at.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::{Duration, Instant};

/// A frame is late when it is still unacknowledged this long after the
/// quickest acknowledgement lately (about the round trip).
const LATE_AFTER: Duration = Duration::from_millis(250);
/// How long acknowledged frames are remembered, for what the link carried.
const MEMORY: Duration = Duration::from_secs(3);
/// How far the quickest acknowledgement drifts up per frame, so a route
/// that got slower is learned.
const BASE_CREEP: Duration = Duration::from_micros(200);

/// Frames sent to one viewer and not yet acknowledged, and how fast the
/// acknowledged ones came back.
#[derive(Default)]
pub struct Flight(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    next: u64,
    /// Not yet acknowledged: when each was sent.
    open: BTreeMap<u64, Instant>,
    /// Acknowledged lately: when, and its size.
    done: VecDeque<(Instant, usize)>,
    /// The quickest acknowledgement lately.
    base: Option<Duration>,
}

/// How the link to a viewer stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Standing {
    /// Frames sent and not acknowledged yet.
    pub in_flight: usize,
    /// Of those, the ones overdue.
    pub late: usize,
    /// How long the oldest of them has been on its way.
    pub oldest: Duration,
    /// The quickest acknowledgement lately.
    pub base: Duration,
}

impl Flight {
    /// A frame is being sent; the id goes to [`Flight::end`].
    pub fn begin(&self, now: Instant) -> u64 {
        let mut g = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        g.next += 1;
        let id = g.next;
        g.open.insert(id, now);
        id
    }

    /// The frame of `bytes` was acknowledged (`took`), or was cut off
    /// (`None`).
    pub fn end(&self, now: Instant, id: u64, bytes: usize, took: Option<Duration>) {
        let mut g = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if g.open.remove(&id).is_none() {
            return;
        }
        let Some(took) = took else { return };
        g.done.push_back((now, bytes));
        while g
            .done
            .front()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) > MEMORY)
        {
            g.done.pop_front();
        }
        g.base = Some(match g.base {
            Some(b) => (b + BASE_CREEP).min(took),
            None => took,
        });
    }

    pub fn standing(&self, now: Instant) -> Standing {
        let g = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        // Before anything came back, allow a generous round trip.
        let base = g.base.unwrap_or(Duration::from_millis(150));
        let overdue_after = base + LATE_AFTER;
        Standing {
            in_flight: g.open.len(),
            late: g
                .open
                .values()
                .filter(|at| now.saturating_duration_since(**at) > overdue_after)
                .count(),
            oldest: g
                .open
                .values()
                .next()
                .map_or(Duration::ZERO, |at| now.saturating_duration_since(*at)),
            base,
        }
    }

    /// Bits a second acknowledged over the last `span`: what the link
    /// carries while frames are queued on it.
    pub fn carried(&self, now: Instant, span: Duration) -> f64 {
        let g = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let bytes: usize = g
            .done
            .iter()
            .filter(|(at, _)| now.saturating_duration_since(*at) <= span)
            .map(|(_, b)| b)
            .sum();
        bytes as f64 * 8.0 / span.as_secs_f64()
    }
}

/// Frames overdue that mean the link is behind.
pub const LATE_FRAMES: usize = 3;
/// How long that must last before the bitrate steps down.
const BEHIND_FOR: Duration = Duration::from_millis(150);
/// How long between steps down.
const STEP_EVERY: Duration = Duration::from_millis(400);
/// How long the link must keep up before the bitrate steps back up.
const RECOVER_EVERY: Duration = Duration::from_millis(1000);
/// What share of what the link carries to aim at, leaving room for the
/// keyframes and the rest of the traffic.
const AIM: f64 = 0.85;
/// Late this long while already near the aim: the backlog is not draining.
const DRAIN_AFTER: Duration = Duration::from_secs(1);
/// The share of what the link carries to send while a backlog drains.
const DRAIN_AIM: f64 = 0.6;
/// How long to remember what the link was seen to carry, and not climb
/// past it by more than a little.
const LIMIT_MEMORY: Duration = Duration::from_secs(20);

/// A backlog this far past the quickest acknowledgement stops new
/// pictures from being encoded...
const HOLD_AFTER: Duration = Duration::from_millis(450);
/// ...until it is down to this much.
const HOLD_UNTIL: Duration = Duration::from_millis(150);
/// A viewer this far behind is a lost cause, not a reason to freeze the
/// others.
const HOLD_GIVE_UP: Duration = Duration::from_secs(5);

/// Whether pictures should be left out for now, given how long the oldest
/// frame still on its way has been out and the quickest acknowledgement.
pub fn hold(holding: bool, oldest: Duration, base: Duration) -> bool {
    if oldest > HOLD_GIVE_UP {
        return false;
    }
    if holding {
        oldest > base + HOLD_UNTIL
    } else {
        oldest > base + HOLD_AFTER
    }
}

/// Picks the bitrate, in thousandths of the quality's own, from how the
/// links to the viewers stand. Steps down at once to what the link was
/// seen to carry (not in a string of 15% steps while the picture lags
/// further and further behind), then climbs back slowly, and not past
/// that limit for a while.
pub struct RateControl {
    rate: u32,
    min: u32,
    last_step: Instant,
    behind_since: Option<Instant>,
    /// What the link was seen to carry, as a rate, and when.
    limit: Option<(u32, Instant)>,
}

impl RateControl {
    pub fn new(now: Instant, min: u32) -> Self {
        Self {
            rate: 1000,
            min,
            last_step: now,
            behind_since: None,
            limit: None,
        }
    }

    #[cfg(test)]
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// What the link was seen to carry lately, as a rate.
    pub fn limit(&self, now: Instant) -> Option<u32> {
        self.limit
            .filter(|(_, at)| now - *at < LIMIT_MEMORY)
            .map(|(l, _)| l)
    }

    /// `behind`: a viewer's frames are overdue. `carried(span)`: bits a
    /// second that viewer's link acknowledged over the last `span`.
    /// `nominal_bps` is the bitrate at rate 1000.
    pub fn update(
        &mut self,
        now: Instant,
        nominal_bps: u32,
        behind: bool,
        carried: &dyn Fn(Duration) -> f64,
    ) -> u32 {
        if !behind {
            self.behind_since = None;
        } else if self.behind_since.is_none() {
            self.behind_since = Some(now);
        }
        match self.behind_since {
            Some(since) if now - since >= BEHIND_FOR => {
                if now - self.last_step >= STEP_EVERY {
                    // The pipe has been full since the frames went late, so
                    // what it carried since then is what it can carry.
                    let span = (now - since + Duration::from_millis(200))
                        .clamp(Duration::from_millis(400), Duration::from_secs(2));
                    let bps = carried(span);
                    if bps > 0.0 {
                        let target =
                            ((bps * AIM / nominal_bps as f64 * 1000.0) as u32).max(self.min);
                        self.limit = Some((target, now));
                        // Frames are late while what was already on its way
                        // drains, even at a bitrate the link carries: only
                        // go down if this one is more than it carries.
                        // Still late a second on, the backlog is not
                        // draining: leave the link room to clear it. The
                        // limit stays where it was, so recovery climbs back
                        // to the aim once it is clear.
                        let drain =
                            ((bps * DRAIN_AIM / nominal_bps as f64 * 1000.0) as u32).max(self.min);
                        if now - since >= DRAIN_AFTER && self.rate > drain {
                            self.rate = drain;
                        } else if self.rate > target + target / 20 {
                            self.rate = target;
                        }
                    } else {
                        self.rate = (self.rate * 85 / 100).max(self.min);
                    }
                    self.last_step = now;
                }
            }
            Some(_) => {}
            None => {
                if self.rate < 1000 && now - self.last_step >= RECOVER_EVERY {
                    let mut next = (self.rate * 115 / 100 + 1).min(1000);
                    if let Some(limit) = self.limit(now) {
                        // Probe a little past what was carried, no more.
                        next = next.min((limit * 11 / 10).max(self.rate));
                    }
                    self.rate = next;
                    self.last_step = now;
                }
            }
        }
        self.rate
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A link that carries `bps` in order, with `rtt` of round trip.
    /// Mirrors a QUIC connection with a deep send buffer: it accepts every
    /// frame at once and delivers at the link's pace.
    struct Link {
        busy_until: Duration,
        rtt: Duration,
    }

    impl Link {
        /// When a frame of `bytes` sent at `at` is acknowledged.
        fn send(&mut self, at: Duration, bytes: usize, bps: f64) -> Duration {
            let start = self.busy_until.max(at);
            let done = start + Duration::from_secs_f64(bytes as f64 * 8.0 / bps);
            self.busy_until = done;
            done + self.rtt
        }
    }

    const NOMINAL: u32 = 6_000_000;

    /// Runs the sender for `secs` at 30 fps over a link whose capacity
    /// follows `capacity(t)`; returns (rate each second, (time, delay) of
    /// each frame). `extra(frame)` adds delay to a frame's acknowledgement,
    /// as a retransmission would.
    fn run(
        secs: u32,
        capacity: impl Fn(f64) -> f64,
        rtt_ms: u64,
        extra: impl Fn(u32) -> Duration,
        old_way: bool,
    ) -> (Vec<u32>, Vec<(f64, f64)>) {
        let t0 = Instant::now();
        let flight = Flight::default();
        let mut ctl = RateControl::new(t0, 50);
        let mut link = Link {
            busy_until: Duration::ZERO,
            rtt: Duration::from_millis(rtt_ms),
        };
        // Acknowledgements that will arrive: (when, id, bytes, took).
        let mut acks: Vec<(Duration, u64, usize, Duration)> = vec![];
        let (mut rates, mut delays) = (vec![], vec![]);
        // The old way watched its own queue, which a QUIC connection keeps
        // empty until its 100 stream credits (3 s of video) run out.
        let mut old_rate = 1000u32;
        let mut old_step = Duration::ZERO;
        for frame in 0..(secs * 30) {
            let at = Duration::from_secs_f64(frame as f64 / 30.0);
            let now = t0 + at;
            acks.retain(|(when, id, bytes, took)| {
                if *when <= at {
                    flight.end(t0 + *when, *id, *bytes, Some(*took));
                    false
                } else {
                    true
                }
            });
            let rate = if old_way { old_rate } else { ctl.rate() };
            let mut bytes = (NOMINAL as f64 * rate as f64 / 1000.0 / 8.0 / 30.0) as usize;
            if frame == 0 {
                bytes *= 4; // the first frame is a keyframe
            }
            let ack = link.send(at, bytes, capacity(at.as_secs_f64())) + extra(frame);
            let id = flight.begin(now);
            acks.push((ack, id, bytes, ack - at));
            delays.push((at.as_secs_f64(), (ack - at).as_secs_f64()));
            let standing = flight.standing(now);
            if old_way {
                if standing.in_flight > 95 && at - old_step >= Duration::from_millis(500) {
                    old_rate = (old_rate * 85 / 100).max(150);
                    old_step = at;
                } else if standing.in_flight < 10
                    && old_rate < 1000
                    && at - old_step >= Duration::from_secs(1)
                {
                    old_rate = (old_rate * 11 / 10).min(1000);
                    old_step = at;
                }
            } else {
                let carried = |span| flight.carried(now, span);
                ctl.update(now, NOMINAL, standing.late >= LATE_FRAMES, &carried);
            }
            if frame % 30 == 29 {
                rates.push(rate);
            }
        }
        (rates, delays)
    }

    fn worst_delay(delays: &[(f64, f64)], from: f64, to: f64) -> f64 {
        delays
            .iter()
            .filter(|(t, _)| *t >= from && *t < to)
            .map(|(_, d)| *d)
            .fold(0.0, f64::max)
    }

    fn none(_: u32) -> Duration {
        Duration::ZERO
    }

    #[test]
    fn a_link_that_keeps_up_never_slows_the_picture() {
        let (rates, delays) = run(20, |_| 40e6, 60, none, false);
        assert!(rates.iter().all(|r| *r == 1000), "{rates:?}");
        assert!(worst_delay(&delays, 1.0, 20.0) < 0.15);
    }

    #[test]
    fn a_few_frames_held_up_by_retransmissions_do_not_cost_picture_quality() {
        // 1 frame in 5 comes back 300 ms late, as after a lost packet.
        let slow = |f: u32| {
            if f.is_multiple_of(5) {
                Duration::from_millis(300)
            } else {
                Duration::ZERO
            }
        };
        let (rates, _) = run(20, |_| 40e6, 60, slow, false);
        assert!(rates.iter().all(|r| *r == 1000), "{rates:?}");
    }

    #[test]
    fn a_link_that_drops_below_the_bitrate_is_followed_within_seconds() {
        // 20 Mbit/s, then 2.5 from the 5th second to the 25th, then back.
        let cap = |t: f64| {
            if (5.0..25.0).contains(&t) {
                2.5e6
            } else {
                20e6
            }
        };
        let (rates, delays) = run(45, cap, 80, none, false);
        let (old_rates, old_delays) = run(45, cap, 80, none, true);
        println!("new rates a second: {rates:?}");
        println!("old rates a second: {old_rates:?}");
        for (name, d) in [("new", &delays), ("old", &old_delays)] {
            println!(
                "{name}: worst delay {:.1}s before the drop, {:.1}s in 5-7 s, {:.1}s in 7-10 s, {:.1}s in 10-25 s, {:.1}s after",
                worst_delay(d, 0.0, 5.0),
                worst_delay(d, 5.0, 7.0),
                worst_delay(d, 7.0, 10.0),
                worst_delay(d, 10.0, 25.0),
                worst_delay(d, 25.0, 45.0)
            );
        }
        // Within 2 s of the drop the new control is at what the link
        // carries, the backlog from those two seconds is gone 5 s later,
        // and the delay stays under half a second.
        assert!(rates[7] <= 420, "{rates:?}");
        assert!(worst_delay(&delays, 5.0, 10.0) < 2.0);
        assert!(worst_delay(&delays, 10.0, 25.0) < 0.5);
        // The old way lets the delay grow for seconds.
        assert!(worst_delay(&old_delays, 10.0, 25.0) > 3.0);
        // And once the link is back the new control climbs to full again.
        assert_eq!(*rates.last().unwrap(), 1000, "{rates:?}");
    }
}
