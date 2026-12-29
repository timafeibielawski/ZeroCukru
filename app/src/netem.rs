//! A link emulator for tests. It sits between two peers on this PC and makes
//! the path between them behave like a real one: limited capacity with a
//! drop-tail queue, delay and random loss, each way. Each peer is given a
//! socket here as the other's address; what goes in is shaped and handed
//! on to the real one.

use std::collections::VecDeque;
use std::net::{SocketAddr, UdpSocket};
use std::sync::PoisonError;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// How one direction of the link behaves.
#[derive(Clone, Copy, Debug)]
pub struct Shape {
    /// Bits a second; 0 for no limit.
    pub bps: u64,
    /// One way.
    pub delay: Duration,
    /// Share of packets lost, 0.0 to 1.0.
    pub loss: f64,
    /// How long the queue at the bottleneck gets before it drops packets.
    pub queue: Duration,
}

impl Shape {
    pub fn open(delay: Duration) -> Self {
        Self {
            bps: 0,
            delay,
            loss: 0.0,
            queue: Duration::from_millis(200),
        }
    }

    /// `kbps,delay_ms,loss_percent,queue_ms`, as the tests read it from the
    /// environment.
    pub fn parse(spec: &str) -> Self {
        let v: Vec<f64> = spec
            .split(',')
            .map(|p| p.trim().parse().expect("a number"))
            .collect();
        let at = |i: usize, d: f64| v.get(i).copied().unwrap_or(d);
        Self {
            bps: (at(0, 0.0) * 1000.0) as u64,
            delay: Duration::from_secs_f64(at(1, 0.0) / 1000.0),
            loss: at(2, 0.0) / 100.0,
            queue: Duration::from_secs_f64(at(3, 200.0) / 1000.0),
        }
    }
}

#[derive(Default)]
pub struct Counters {
    pub packets: AtomicU64,
    pub bytes: AtomicU64,
    pub lost: AtomicU64,
    pub overflowed: AtomicU64,
}

type Packet = (Instant, Arc<UdpSocket>, SocketAddr, Vec<u8>);

struct Pipe {
    shape: Shape,
    state: Mutex<PipeState>,
    wake: Condvar,
    counters: Arc<Counters>,
}

struct PipeState {
    /// Packets on their way, in order, with when each arrives.
    due: VecDeque<Packet>,
    /// When the bottleneck has sent everything queued so far.
    free_at: Instant,
    rng: u64,
}

impl Pipe {
    fn new(shape: Shape, seed: u64) -> (Arc<Self>, Arc<Counters>) {
        let counters = Arc::new(Counters::default());
        let pipe = Arc::new(Self {
            shape,
            state: Mutex::new(PipeState {
                due: VecDeque::new(),
                free_at: Instant::now(),
                rng: seed | 1,
            }),
            wake: Condvar::new(),
            counters: counters.clone(),
        });
        (pipe, counters)
    }

    fn push(&self, out: Arc<UdpSocket>, dest: SocketAddr, data: Vec<u8>) {
        let now = Instant::now();
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.rng ^= st.rng << 13;
        st.rng ^= st.rng >> 7;
        st.rng ^= st.rng << 17;
        let roll = (st.rng >> 11) as f64 / (1u64 << 53) as f64;
        self.counters.packets.fetch_add(1, Ordering::Relaxed);
        if roll < self.shape.loss {
            self.counters.lost.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let start = st.free_at.max(now);
        if self.shape.bps > 0 && start - now > self.shape.queue {
            self.counters.overflowed.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let sent = match self.shape.bps {
            0 => Duration::ZERO,
            bps => Duration::from_secs_f64(data.len() as f64 * 8.0 / bps as f64),
        };
        st.free_at = start + sent;
        self.counters
            .bytes
            .fetch_add(data.len() as u64, Ordering::Relaxed);
        st.due
            .push_back((start + sent + self.shape.delay, out, dest, data));
        self.wake.notify_one();
    }

    /// Hands each packet on when it is due, until `stop`.
    fn run(&self, stop: &AtomicBool) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        while !stop.load(Ordering::Relaxed) {
            let Some((at, ..)) = st.due.front() else {
                st = self
                    .wake
                    .wait_timeout(st, Duration::from_millis(50))
                    .unwrap()
                    .0;
                continue;
            };
            let now = Instant::now();
            if *at > now {
                let wait = (*at - now).min(Duration::from_millis(1));
                drop(st);
                std::thread::sleep(wait);
                st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            let (_, out, dest, data) = st.due.pop_front().unwrap();
            drop(st);
            let _ = out.send_to(&data, dest);
            st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// A link between peer A (listening on IPv6 loopback only) and peer B (IPv4
/// loopback only). They can't reach each other directly: everything goes
/// through here, which is what makes the shaping real.
pub struct Link {
    /// What B uses as A's address.
    pub to_a: SocketAddr,
    /// What A uses as B's address.
    pub to_b: SocketAddr,
    pub a_to_b: Arc<Counters>,
    pub b_to_a: Arc<Counters>,
    /// While set, nothing gets through either way.
    pub cut: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Link {
    /// `a` and `b` are the peers' real addresses (see [`Link`]).
    pub fn start(a: SocketAddr, b: SocketAddr, a_to_b: Shape, b_to_a: Shape) -> Self {
        let sock = |addr: &str| {
            let s = UdpSocket::bind(addr).unwrap();
            // Short waits, so the threads notice `stop`.
            s.set_read_timeout(Some(Duration::from_millis(100)))
                .unwrap();
            Arc::new(s)
        };
        // Facing A (on its family) and facing B (on its).
        let (face_a, face_b) = (sock("[::1]:0"), sock("127.0.0.1:0"));
        let stop = Arc::new(AtomicBool::new(false));
        let (ab, ab_counters) = Pipe::new(a_to_b, 0x9E37_79B9_7F4A_7C15);
        let (ba, ba_counters) = Pipe::new(b_to_a, 0xD1B5_4A32_D192_ED03);
        let cut = Arc::new(AtomicBool::new(false));
        // What arrives from A goes on, shaped, to B from the socket B knows
        // as A, and the other way round: each peer sees the address it
        // dialled, as behind a NAT.
        let routes = [
            (face_a.clone(), ab.clone(), face_b.clone(), b),
            (face_b.clone(), ba.clone(), face_a.clone(), a),
        ];
        for (from, pipe, out, dest) in routes {
            let (stop, cut) = (stop.clone(), cut.clone());
            std::thread::spawn(move || {
                let mut buf = vec![0u8; 4096];
                while !stop.load(Ordering::Relaxed) {
                    let Ok((n, _)) = from.recv_from(&mut buf) else {
                        continue;
                    };
                    if !cut.load(Ordering::Relaxed) {
                        pipe.push(out.clone(), dest, buf[..n].to_vec());
                    }
                }
            });
        }
        for pipe in [ab, ba] {
            let stop = stop.clone();
            std::thread::spawn(move || pipe.run(&stop));
        }
        Self {
            to_a: face_b.local_addr().unwrap(),
            to_b: face_a.local_addr().unwrap(),
            a_to_b: ab_counters,
            b_to_a: ba_counters,
            cut,
            stop,
        }
    }
}
