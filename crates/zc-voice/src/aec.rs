//! Acoustic echo cancellation: removes what our own speakers play from
//! the microphone, so people on speakers instead of headphones don't hear
//! themselves back.
//!
//! First the delay from speaker to mic (buffering on both sides plus the
//! room) is found, up to [`MAX_DELAY_MS`], by matching how loud the two
//! are over time. Then a partitioned-block frequency-domain adaptive
//! filter (multidelay filter, as in Speex and WebRTC) learns the
//! [`FILTER_MS`] of echo from there on and subtracts its estimate. A short
//! filter behind a found delay learns in a second or two, where one
//! covering the whole delay would take many. Its learning
//! rate follows Valin's method: it slows down when we talk over the far
//! end (double talk), so our own voice doesn't wreck what it learned.
//! What it can't model (speaker distortion, a moving room) is turned down
//! afterwards per frequency by a residual echo suppressor. That one also
//! learns how loud the echo is next to what the speakers play, so it holds
//! the echo down before the filter has learned the room and where it can't.
//! While only the far end is heard, everything is faded out.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

/// Samples per block (5 ms at 48 kHz); a 20 ms frame is four.
pub const BLOCK: usize = 240;
/// The longest delay looked for: speaker and mic buffering plus the room.
pub const MAX_DELAY_MS: usize = 400;
/// How much echo after the delay the filter models (the room's tail).
pub const FILTER_MS: usize = 150;
const PARTS: usize = FILTER_MS * 48 / BLOCK;
const MAX_LAG: usize = MAX_DELAY_MS * 48 / BLOCK;
/// Blocks of loudness compared when looking for the delay (2 s), and how
/// many are enough for a first look (0.75 s).
const DELAY_WINDOW: usize = 400;
const DELAY_FIRST: usize = 150;
/// The filter starts this many blocks before the found delay, for
/// reflections that arrive a little early and for a delay found a little
/// late. Delay changes within it (the mic and speaker clocks drifting
/// apart) are left to the filter to follow, instead of starting over.
const DELAY_MARGIN: usize = 4;
const BINS: usize = BLOCK + 1;
/// The canceller works in 16-bit units, like Speex, so its constants
/// carry over.
const SCALE: f32 = 32768.0;
/// Least share of the echo assumed to leak past the filter.
const MIN_LEAK: f32 = 0.005;
/// The residual suppressor never turns a frequency down further than this
/// (about -26 dB): deeper cuts sound like dropouts.
const MIN_GAIN: f32 = 0.05;

type C = Complex<f32>;

/// Learning rate over Speex's: our 5 ms blocks give it more, smaller
/// steps, and twice the rate still stays stable on real speech.
const RATE_BOOST: f32 = 2.0;

/// What the speakers played, as the canceller's reference, kept against
/// the clock: the speaker side says when each stretch was handed over, and
/// the mic side reads what was playing when its own samples came in. The
/// two devices start at different moments, run on clocks that drift apart
/// and drop out now and then; counting samples alone goes wrong on each.
#[derive(Default)]
pub struct Reference {
    inner: Mutex<RefState>,
}

#[derive(Default)]
struct RefState {
    buf: VecDeque<f32>,
    /// Position of the first sample in `buf`, counted from the start.
    first: u64,
    /// Where the speakers were, and when.
    at: Option<(f64, f64)>,
}

/// Reference kept, in samples (2 s): far more than the mic side lags.
const REF_KEEP: usize = 48_000 * 2;
/// With no word from the speakers for this long, they have stopped.
const SPEAKER_STALL: f64 = 0.2;

/// Seconds on the clock both sides use.
pub fn now() -> f64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

impl Reference {
    /// Interleaved stereo at 48 kHz, as the mixer makes it.
    pub fn push_stereo(&self, pcm: &[f32]) {
        let mut s = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.buf.extend(
            pcm.chunks(2)
                .map(|p| (p[0] + p.get(1).copied().unwrap_or(p[0])) * 0.5),
        );
        if s.buf.len() > REF_KEEP {
            let drop = s.buf.len() - REF_KEEP;
            s.buf.drain(..drop);
            s.first += drop as u64;
        }
    }

    /// The speakers took all that was pushed but the last `waiting`
    /// samples, at time `t` (see [`now`]).
    pub fn played(&self, waiting: f64, t: f64) {
        let mut s = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let pushed = (s.first + s.buf.len() as u64) as f64;
        s.at = Some((pushed - waiting, t));
    }

    /// Where the speakers are at time `t`; none if they never started.
    pub fn position(&self, t: f64) -> Option<f64> {
        let (pos, at) = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .at?;
        Some(pos + 48_000.0 * (t - at).clamp(0.0, SPEAKER_STALL))
    }

    /// `n` samples from position `from` (which may fall between samples),
    /// silence where there is nothing.
    fn read(&self, from: f64, step: f64, n: usize) -> Vec<f32> {
        let s = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let at = |i: i64| -> f32 {
            let i = i - s.first as i64;
            if i < 0 {
                0.0
            } else {
                s.buf.get(i as usize).copied().unwrap_or(0.0)
            }
        };
        (0..n)
            .map(|k| {
                let x = from + k as f64 * step;
                let i = x.floor() as i64;
                let f = (x - i as f64) as f32;
                let (a, b, c, d) = (at(i - 1), at(i), at(i + 1), at(i + 2));
                // Cubic (Catmull-Rom) between the samples.
                b + 0.5
                    * f
                    * (c - a + f * (2.0 * a - 5.0 * b + 4.0 * c - d + f * (3.0 * (b - c) + d - a)))
            })
            .collect()
    }
}

/// The reference is read this far behind the speakers' position (20 ms), so
/// what is asked for has always been pushed. It only adds to the echo's
/// delay, which the canceller finds by itself.
const REF_BEHIND: f64 = 960.0;
/// The two sides further apart than this from what was expected (15 ms), a
/// few times in a row: something dropped out, and the reading moves there.
const REF_JUMP: f64 = 720.0;
const REF_JUMP_AFTER: usize = 5;
/// Observations averaged once settled (about 5 s of mic blocks).
const REF_AVERAGE: f64 = 500.0;
/// The reading speeds up or slows down by at most this share.
const REF_SLEW: f64 = 0.0005;

/// The mic's side of the [`Reference`]: how far the speakers' position is
/// ahead of the mic's, followed smoothly.
#[derive(Default)]
pub struct Aligner {
    /// Mic samples taken in, and handed on.
    heard: f64,
    read: f64,
    /// The offset seen (averaged), and the one in use.
    seen: f64,
    used: f64,
    count: f64,
    off: Vec<f64>,
}

impl Aligner {
    /// `n` more mic samples (at 48 kHz) came in while the speakers stood at
    /// `speaker`.
    pub fn heard(&mut self, n: usize, speaker: Option<f64>) {
        self.heard += n as f64;
        let Some(speaker) = speaker else { return };
        let offset = speaker - self.heard;
        if self.count == 0.0 {
            (self.seen, self.used, self.count) = (offset, offset, 1.0);
            return;
        }
        if (offset - self.seen).abs() > REF_JUMP {
            self.off.push(offset);
            if self.off.len() >= REF_JUMP_AFTER {
                self.off.sort_by(f64::total_cmp);
                let mid = self.off[self.off.len() / 2];
                tracing::debug!("echo reference moved {:.0} ms", (mid - self.seen) / 48.0);
                (self.seen, self.used, self.count) = (mid, mid, 1.0);
                self.off.clear();
            }
            return;
        }
        self.off.clear();
        self.count = (self.count + 1.0).min(REF_AVERAGE);
        self.seen += (offset - self.seen) / self.count;
    }

    /// What the speakers played with the next `n` mic samples.
    pub fn pull(&mut self, r: &Reference, n: usize) -> Vec<f32> {
        let from = self.read + self.used - REF_BEHIND;
        self.read += n as f64;
        if self.count == 0.0 {
            return vec![0.0; n];
        }
        let most = REF_SLEW * n as f64;
        let turn = (self.seen - self.used).clamp(-most, most);
        self.used += turn;
        r.read(from, 1.0 + turn / n as f64, n)
    }
}

/// Bands the residual echo's loudness is learned in, as edges in bins of
/// 100 Hz.
const BANDS: [usize; 18] = [
    1, 2, 3, 4, 5, 7, 9, 12, 15, 19, 24, 30, 38, 48, 62, 82, 120, 241,
];
const NBANDS: usize = BANDS.len() - 1;
/// The echo comes a little after what made it: the far end's loudness
/// counts for this many blocks (80 ms), then fades as the room does.
const FAR_HOLD: usize = 16;
/// While the delay isn't known the echo may be any of this late.
const FAR_HOLD_UNKNOWN: usize = MAX_LAG + FAR_HOLD;
/// How fast that is, per block.
const ROOM_DECAY: f32 = 0.87;
/// The echo is taken to be this many times (6 dB) stronger than learned:
/// syllables stand out of the average.
const OVER: f32 = 4.0;
/// Quietest and loudest the echo is ever taken to be, next to the far end.
const PATH_MIN: f32 = 1e-5;
const PATH_MAX: f32 = 1000.0;
/// Before anything is known: 20 dB louder than the far end, as loud speakers
/// and a boosted mic make it. It comes down within a second or two of
/// hearing otherwise.
const PATH_START: f32 = 100.0;
/// Far-end power in a band that counts as playing (16-bit units, windowed).
const FAR_ON: f32 = 2e7;
/// After we were heard, the fade-out waits this many blocks (200 ms).
const NEAR_HOLD: u32 = 40;
/// How far everything is faded while only the far end is heard (-30 dB).
const DUCK: f32 = 0.03;

/// Learns, per band, how loud the echo left in the mic is next to what the
/// speakers play, without needing the exact waveform.
struct EchoPath {
    /// Far-end power of the last blocks, and its loudness as held.
    recent: VecDeque<[f32; NBANDS]>,
    far: [f32; NBANDS],
    /// Mic power (after the filter), smoothed.
    mic: [f32; NBANDS],
    /// The same, fading like `far`, to compare the two fairly.
    mic_held: [f32; NBANDS],
    /// Echo power over far-end power.
    path: [f32; NBANDS],
    /// Running averages of both sides' loudness, for whether they move
    /// together: far, mic, far², mic², far·mic.
    stats: [f32; 5],
    steps: u32,
    near_hold: u32,
    duck: f32,
    /// Blocks the far end has been playing for.
    playing_for: usize,
}

impl EchoPath {
    fn new() -> Self {
        Self {
            recent: VecDeque::with_capacity(FAR_HOLD_UNKNOWN + 1),
            far: [0.0; NBANDS],
            mic: [0.0; NBANDS],
            mic_held: [0.0; NBANDS],
            path: [PATH_START; NBANDS],
            stats: [0.0; 5],
            steps: 0,
            near_hold: 0,
            duck: 1.0,
            playing_for: 0,
        }
    }

    /// Takes the far-end and mic power per bin. Returns the echo expected
    /// per band, and whether only the far end is heard. `located`: the
    /// echo's delay is known, and `far` moved by it.
    fn step(&mut self, far: &[f32], mic: &[f32], located: bool) -> ([f32; NBANDS], bool) {
        let bands = |x: &[f32]| -> [f32; NBANDS] {
            std::array::from_fn(|b| x[BANDS[b]..BANDS[b + 1]].iter().sum())
        };
        self.recent.push_back(bands(far));
        let hold = if located { FAR_HOLD } else { FAR_HOLD_UNKNOWN };
        while self.recent.len() > hold {
            self.recent.pop_front();
        }
        let raw = bands(mic);
        let (mut fl, mut ml) = (0.0f32, 0.0f32);
        for b in 0..NBANDS {
            let f = self.recent.iter().map(|r| r[b]).fold(0.0, f32::max);
            self.far[b] = (self.far[b] * ROOM_DECAY).max(f);
            self.mic[b] += 0.3 * (raw[b] - self.mic[b]);
            self.mic_held[b] = (self.mic_held[b] * ROOM_DECAY).max(self.mic[b]);
            // 200 Hz to 4 kHz, where voices are.
            if (2..13).contains(&b) {
                fl += self.far[b];
                ml += self.mic[b];
            }
        }
        let playing = fl > FAR_ON;
        self.playing_for = if playing { self.playing_for + 1 } else { 0 };
        // A quiet mic says nothing while the echo may still be on its way.
        let arrived = located || self.playing_for > MAX_LAG;
        // Do the two get louder and quieter together (over about 1 s)?
        let (x, y) = ((fl + 1e5).ln(), (ml + 1e3).ln());
        self.steps = self.steps.saturating_add(1);
        let k = (1.0 / self.steps as f32).max(0.005);
        for (s, v) in self.stats.iter_mut().zip([x, y, x * x, y * y, x * y]) {
            *s += k * (v - *s);
        }
        let [mx, my, xx, yy, xy] = self.stats;
        let (vx, vy) = (xx - mx * mx, yy - my * my);
        let together = if vx > 0.05 && vy > 0.05 {
            (xy - mx * my) / (vx * vy).sqrt()
        } else {
            0.0
        };
        let mut echo = [0.0f32; NBANDS];
        let (mut heard, mut on) = (0, 0);
        for b in 0..NBANDS {
            if playing && self.far[b] > FAR_ON * 0.02 {
                let ratio = self.mic_held[b] / self.far[b];
                // The mic is never quieter than the echo in it, so a lower
                // ratio is believed soon. A higher one may be us talking:
                // only when both sides move together is it the echo.
                let k = if ratio < self.path[b] {
                    if arrived { 0.975 } else { 1.0 }
                } else if together > 0.7 {
                    1.1
                } else {
                    1.0006
                };
                let to = self.path[b] * k;
                self.path[b] = if ratio < self.path[b] {
                    to.max(ratio)
                } else {
                    to.min(ratio)
                }
                .clamp(PATH_MIN, PATH_MAX);
            }
            echo[b] = OVER * self.path[b] * self.far[b];
            if (2..13).contains(&b) {
                on += 1;
                heard += (self.mic[b] > 2.0 * echo[b] && self.mic[b] > 1e6) as u32;
            }
        }
        // We talk when a good part of the bands holds more than the echo.
        if heard * 3 >= on {
            self.near_hold = NEAR_HOLD;
        } else {
            self.near_hold = self.near_hold.saturating_sub(1);
        }
        (echo, playing && self.near_hold == 0)
    }
}

pub struct EchoCanceller {
    fwd: Arc<dyn RealToComplex<f32>>,
    inv: Arc<dyn ComplexToReal<f32>>,
    /// The previous far-end block (the first half of each FFT frame).
    x_prev: Vec<f32>,
    /// Spectra of the last [`PARTS`] far-end frames, newest first.
    xs: VecDeque<Vec<C>>,
    /// The filter that learns, one spectrum per partition.
    w: Vec<Vec<C>>,
    /// The filter the output uses: the learning one's last good state.
    /// Talking over the far end can throw the learning one off; this one
    /// takes its updates only once they prove better, and gives it back a
    /// good state when it goes wrong (Speex's two-path canceller).
    fw: Vec<Vec<C>>,
    davg1: f32,
    davg2: f32,
    dvar1: f32,
    dvar2: f32,
    /// Blocks in a row the output came out louder than the mic.
    worse: u32,
    /// Smoothed far-end power per bin.
    power: Vec<f32>,
    adapted: bool,
    sum_adapt: f32,
    /// Smoothed error and echo powers per bin, for the leak estimate.
    eh: Vec<f32>,
    yh: Vec<f32>,
    pey: f32,
    pyy: f32,
    leak: f32,
    next_constrain: usize,
    // Residual echo suppression, on its own windowed frames.
    window: Vec<f32>,
    e_prev: Vec<f32>,
    y_prev: Vec<f32>,
    overlap: Vec<f32>,
    gain: Vec<f32>,
    x_win_prev: Vec<f32>,
    path: EchoPath,
    // Scratch.
    time: Vec<f32>,
    spec: Vec<C>,
    /// Far-end samples kept to apply the delay.
    history: VecDeque<f32>,
    /// The delay applied to the far end, in samples, and whether it was
    /// found (it starts at none).
    delay: usize,
    located: bool,
    /// Loudness per block of each side, for finding the delay.
    far_env: VecDeque<f32>,
    mic_env: VecDeque<f32>,
    blocks: u64,
    /// A delay seen as best but not yet confirmed: (lag, times).
    candidate: Option<(usize, u32)>,
    /// Smoothed echo return loss enhancement, in dB (how much quieter the
    /// echo got), for the diagnostics panel.
    pub erle_db: f32,
    /// The last block was the far end's echo and nothing else: what's
    /// left of it is not worth sending.
    pub echo_only: bool,
}

impl Default for EchoCanceller {
    fn default() -> Self {
        Self::new()
    }
}

impl EchoCanceller {
    pub fn new() -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        let fwd = planner.plan_fft_forward(2 * BLOCK);
        let inv = planner.plan_fft_inverse(2 * BLOCK);
        // A square-root Hann window: windowed twice (analysis and
        // synthesis) at 50% overlap it adds back up to exactly one.
        let window = (0..2 * BLOCK)
            .map(|i| (std::f32::consts::PI * (i as f32 + 0.5) / (2 * BLOCK) as f32).sin())
            .collect();
        Self {
            fwd,
            inv,
            x_prev: vec![0.0; BLOCK],
            xs: (0..PARTS).map(|_| vec![C::default(); BINS]).collect(),
            w: (0..PARTS).map(|_| vec![C::default(); BINS]).collect(),
            fw: (0..PARTS).map(|_| vec![C::default(); BINS]).collect(),
            davg1: 0.0,
            davg2: 0.0,
            dvar1: 0.0,
            dvar2: 0.0,
            worse: 0,
            power: vec![0.0; BINS],
            adapted: false,
            sum_adapt: 0.0,
            eh: vec![0.0; BINS],
            yh: vec![0.0; BINS],
            pey: 1.0,
            pyy: 1.0,
            leak: 0.0,
            next_constrain: 0,
            window,
            e_prev: vec![0.0; BLOCK],
            y_prev: vec![0.0; BLOCK],
            overlap: vec![0.0; BLOCK],
            gain: vec![1.0; BINS],
            x_win_prev: vec![0.0; BLOCK],
            path: EchoPath::new(),
            time: vec![0.0; 2 * BLOCK],
            spec: vec![C::default(); BINS],
            history: VecDeque::new(),
            delay: 0,
            located: false,
            far_env: VecDeque::new(),
            mic_env: VecDeque::new(),
            blocks: 0,
            candidate: None,
            erle_db: 0.0,
            echo_only: false,
        }
    }

    /// The echo delay in use, in ms.
    pub fn delay_ms(&self) -> usize {
        self.delay / 48
    }

    /// Starts learning the echo path afresh (after the delay moved).
    fn forget(&mut self) {
        self.w.iter_mut().for_each(|w| w.fill(C::default()));
        self.fw.iter_mut().for_each(|w| w.fill(C::default()));
        self.worse = 0;
        self.xs.iter_mut().for_each(|x| x.fill(C::default()));
        self.x_prev.fill(0.0);
        self.adapted = false;
        self.sum_adapt = 0.0;
        self.pey = 1.0;
        self.pyy = 1.0;
    }

    /// Finds the delay at which the mic's loudness best follows the far
    /// end's, and moves the filter there once it is sure.
    fn track_delay(&mut self, far: &[f32], mic: &[f32]) {
        let level = |x: &[f32]| (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32 + 1.0).ln();
        self.far_env.push_back(level(far));
        self.mic_env.push_back(level(mic));
        let keep = DELAY_WINDOW + MAX_LAG;
        while self.far_env.len() > keep {
            self.far_env.pop_front();
            self.mic_env.pop_front();
        }
        self.blocks += 1;
        if self.far_env.len() < DELAY_FIRST + MAX_LAG || !self.blocks.is_multiple_of(50) {
            return;
        }
        let window = self.far_env.len() - MAX_LAG;
        let m: Vec<f32> = self.mic_env.iter().skip(MAX_LAG).copied().collect();
        let f: Vec<f32> = self.far_env.iter().copied().collect();
        let stats = |x: &[f32]| {
            let mean = x.iter().sum::<f32>() / x.len() as f32;
            let var = x.iter().map(|v| (v - mean) * (v - mean)).sum::<f32>();
            (mean, var)
        };
        let (mm, mv) = stats(&m);
        let mut best = (0usize, 0.0f32);
        for lag in 0..=MAX_LAG {
            let fx = &f[MAX_LAG - lag..MAX_LAG - lag + window];
            let (fm, fv) = stats(fx);
            // The far end has to have said something to learn from.
            if fv < 1.0 || mv < 1e-6 {
                return;
            }
            let cov: f32 = m.iter().zip(fx).map(|(a, b)| (a - mm) * (b - fm)).sum();
            let corr = cov / (mv * fv).sqrt();
            if corr > best.1 {
                best = (lag, corr);
            }
        }
        if best.1 < 0.5 {
            return;
        }
        let lag = best.0;
        let count = match self.candidate {
            Some((l, n)) if l.abs_diff(lag) <= 1 => n + 1,
            _ => 1,
        };
        self.candidate = Some((lag, count));
        let want = lag.saturating_sub(DELAY_MARGIN) * BLOCK;
        if count >= 3 {
            if want.abs_diff(self.delay) > DELAY_MARGIN * BLOCK {
                self.move_delay(want);
            } else {
                self.located = true;
            }
        }
    }

    /// Moves the delay and the filter with it, the opposite way, so what
    /// it learned stays where it was. Refused when that would cut off
    /// echo the filter does remove: then the search was fooled (by us
    /// talking over the far end, say), not the filter.
    fn move_delay(&mut self, want: usize) {
        let k = (want as isize - self.delay as isize) / BLOCK as isize;
        let energy: Vec<f32> = self
            .fw
            .iter()
            .map(|w| w.iter().map(|c| c.norm_sqr()).sum())
            .collect();
        let total: f32 = energy.iter().sum();
        let n = k.unsigned_abs().min(PARTS);
        let dropped: f32 = if k > 0 {
            energy[..n].iter().sum()
        } else {
            energy[PARTS - n..].iter().sum()
        };
        // A filter that takes nothing away found no echo: what it learned at
        // the wrong delay is noise, and mustn't keep it there.
        if self.erle_db > 3.0 && dropped > 0.1 * total {
            return;
        }
        self.located = true;
        // The echo's loudness was measured against the wrong moments: back
        // to expecting much, rather than letting it through meanwhile.
        for p in &mut self.path.path {
            *p = p.max(PATH_START);
        }
        tracing::debug!("echo delay {} ms", want / 48);
        for w in [&mut self.w, &mut self.fw] {
            if k > 0 {
                w.rotate_left(n);
            } else {
                w.rotate_right(n);
            }
            let cleared = if k > 0 { PARTS - n..PARTS } else { 0..n };
            for p in &mut w[cleared] {
                p.fill(C::default());
            }
        }
        self.delay = want;
        // The far end's history as seen from the new delay.
        let end = self.history.len() as isize - want as isize;
        let block = |s: &Self, from: isize| -> Vec<f32> {
            (from..from + BLOCK as isize)
                .map(|i| {
                    if i >= 0 {
                        s.history.get(i as usize).copied().unwrap_or(0.0)
                    } else {
                        0.0
                    }
                })
                .collect()
        };
        for i in 0..PARTS {
            let to = end - (i * BLOCK) as isize;
            let mut frame = block(self, to - 2 * BLOCK as isize);
            frame.extend(block(self, to - BLOCK as isize));
            self.xs[i] = self.forward(&frame);
        }
        self.x_prev = block(self, end - BLOCK as isize);
    }

    fn forward(&mut self, frame: &[f32]) -> Vec<C> {
        self.time.copy_from_slice(frame);
        let mut out = vec![C::default(); BINS];
        let _ = self.fwd.process(&mut self.time, &mut out);
        out
    }

    /// Back to time; divides by the FFT length.
    fn inverse(&mut self, spec: &[C]) -> Vec<f32> {
        self.spec.copy_from_slice(spec);
        self.spec[0].im = 0.0;
        self.spec[BINS - 1].im = 0.0;
        let mut out = vec![0.0; 2 * BLOCK];
        let _ = self.inv.process(&mut self.spec, &mut out);
        let k = 1.0 / (2 * BLOCK) as f32;
        out.iter_mut().for_each(|v| *v *= k);
        out
    }

    /// Cleans `mic` (one [`BLOCK`], in -1..1) of the echo of `far`, the
    /// same stretch of what the speakers were sent. The result comes out
    /// one block later (the suppressor's overlap).
    pub fn process(&mut self, mic: &mut [f32], far: &[f32]) {
        debug_assert_eq!(mic.len(), BLOCK);
        debug_assert_eq!(far.len(), BLOCK);
        let n = BLOCK as f32;
        let far: Vec<f32> = far.iter().map(|v| v * SCALE).collect();
        let near: Vec<f32> = mic.iter().map(|v| v * SCALE).collect();
        self.track_delay(&far, &near);
        // The far end as it was `delay` ago.
        self.history.extend(far.iter().copied());
        let keep = (MAX_LAG + PARTS + 2) * BLOCK;
        while self.history.len() > keep {
            self.history.pop_front();
        }
        let end = self.history.len().saturating_sub(self.delay);
        let far: Vec<f32> = if end >= BLOCK {
            self.history.range(end - BLOCK..end).copied().collect()
        } else {
            vec![0.0; BLOCK]
        };

        // The newest far-end frame: the last block and this one.
        let mut frame = self.x_prev.clone();
        frame.extend_from_slice(&far);
        self.x_prev.copy_from_slice(&far);
        let x0 = self.forward(&frame);
        self.xs.pop_back();
        self.xs.push_front(x0);

        // Echo estimates: both filters applied to the far end's history.
        let estimate = |w: &[Vec<C>], xs: &VecDeque<Vec<C>>| {
            let mut yf = vec![C::default(); BINS];
            for (w, x) in w.iter().zip(xs) {
                for k in 0..BINS {
                    yf[k] += w[k] * x[k];
                }
            }
            yf
        };
        let yf = estimate(&self.w, &self.xs);
        let mut y: Vec<f32> = self.inverse(&yf)[BLOCK..].to_vec();
        let mut e: Vec<f32> = near.iter().zip(&y).map(|(d, y)| d - y).collect();
        let fyf = estimate(&self.fw, &self.xs);
        let mut fy: Vec<f32> = self.inverse(&fyf)[BLOCK..].to_vec();
        let mut fe: Vec<f32> = near.iter().zip(&fy).map(|(d, y)| d - y).collect();

        // Which filter does better, judged over a few blocks.
        let sdd: f32 = near.iter().map(|v| v * v).sum();
        let see0: f32 = e.iter().map(|v| v * v).sum();
        let sff: f32 = fe.iter().map(|v| v * v).sum();
        let dbf: f32 = y
            .iter()
            .zip(&fy)
            .map(|(a, b)| (a - b) * (a - b))
            .sum::<f32>()
            + 1.0;
        let diff = sff - see0;
        self.davg1 = 0.6 * self.davg1 + 0.4 * diff;
        self.davg2 = 0.85 * self.davg2 + 0.15 * diff;
        self.dvar1 = 0.36 * self.dvar1 + 0.16 * sff * dbf;
        self.dvar2 = 0.7225 * self.dvar2 + 0.0225 * sff * dbf;
        let better = diff * diff.abs() > sff * dbf
            || self.davg1 * self.davg1.abs() > 0.5 * self.dvar1
            || self.davg2 * self.davg2.abs() > 0.25 * self.dvar2;
        let worse = -diff * diff.abs() > 4.0 * sff * dbf
            || -self.davg1 * self.davg1.abs() > 4.0 * self.dvar1
            || -self.davg2 * self.davg2.abs() > 4.0 * self.dvar2;
        if better {
            self.fw.clone_from(&self.w);
            fy.clone_from(&y);
            fe.clone_from(&e);
            (self.davg1, self.davg2, self.dvar1, self.dvar2) = (0.0, 0.0, 0.0, 0.0);
        } else if worse {
            self.w.clone_from(&self.fw);
            y.clone_from(&fy);
            e.clone_from(&fe);
            (self.davg1, self.davg2, self.dvar1, self.dvar2) = (0.0, 0.0, 0.0, 0.0);
        }
        // Something went badly wrong (the output much louder than the mic
        // for a quarter second, or numbers blew up): start over.
        let sane = sff.is_finite() && see0.is_finite() && sff < n * 1e9;
        self.worse = if sff > sdd + n * 1e4 {
            self.worse + 1
        } else {
            0
        };
        if !sane || self.worse > 50 {
            tracing::debug!("echo canceller reset");
            self.forget();
            mic.copy_from_slice(&near.iter().map(|v| v / SCALE).collect::<Vec<_>>());
            return;
        }

        // Error and (valid) echo spectra, zero-padded in front.
        let mut pad = vec![0.0; BLOCK];
        pad.extend_from_slice(&e);
        let ef = self.forward(&pad);
        let mut pad = vec![0.0; BLOCK];
        pad.extend_from_slice(&y);
        let yv = self.forward(&pad);

        let sxx: f32 = far.iter().map(|v| v * v).sum();
        let see: f32 = e.iter().map(|v| v * v).sum::<f32>() + 1.0;
        let syy: f32 = y.iter().map(|v| v * v).sum();
        let sey: f32 = e.iter().zip(&y).map(|(a, b)| a * b).sum();

        // How much of the error moves with the echo estimate: the share
        // of echo the filter still misses.
        let rf: Vec<f32> = ef.iter().map(|c| c.norm_sqr()).collect();
        let yfp: Vec<f32> = yv.iter().map(|c| c.norm_sqr()).collect();
        let ss = 0.35 / PARTS as f32;
        let (mut pey, mut pyy) = (0.0f32, 0.0f32);
        for k in 0..BINS {
            let de = rf[k] - self.eh[k];
            let dy = yfp[k] - self.yh[k];
            pey += de * dy;
            pyy += dy * dy;
            self.eh[k] = (1.0 - ss) * self.eh[k] + ss * rf[k];
            self.yh[k] = (1.0 - ss) * self.yh[k] + ss * yfp[k];
        }
        let pyy = pyy.sqrt().max(1e-9);
        let pey = pey / pyy;
        let beta0 = 2.0 * n / 48_000.0;
        let beta_max = 0.5 * n / 48_000.0;
        let alpha = (beta0 * syy).min(beta_max * see) / see;
        self.pey = (1.0 - alpha) * self.pey + alpha * pey;
        self.pyy = ((1.0 - alpha) * self.pyy + alpha * pyy).max(1.0);
        self.pey = self.pey.clamp(MIN_LEAK * self.pyy, self.pyy);
        // As Speex scales it: doubled, and anything over half is all.
        let l = self.pey / self.pyy;
        self.leak = if l > 0.5 { 1.0 } else { 2.0 * l };
        let rer = ((0.0001 * sxx + 3.0 * self.leak * syy) / see)
            .max(sey * sey / (1.0 + see * syy))
            .min(0.5);

        // Far-end power per bin, smoothed.
        let xf: Vec<f32> = self.xs[0].iter().map(|c| c.norm_sqr()).collect();
        for k in 0..BINS {
            self.power[k] = (1.0 - ss) * self.power[k] + 1.0 + ss * xf[k];
        }

        // Learning rate per bin.
        let mut rate = vec![0.0f32; BINS];
        if !self.adapted {
            // Until the filter has learned something, a fixed rate that
            // backs off while we talk (the error is then much louder than
            // the far end).
            let r = if sxx > n * 1000.0 {
                (0.25 * sxx).min(0.25 * see) / see
            } else {
                0.0
            };
            for k in 0..BINS {
                rate[k] = r / (self.power[k] + 10.0);
            }
            self.sum_adapt += r;
            if self.sum_adapt > PARTS as f32 && self.leak > 0.03 {
                self.adapted = true;
            }
        } else {
            for k in 0..BINS {
                let e = rf[k] + 1.0;
                let r = (self.leak * yfp[k]).min(0.5 * e);
                let r = 0.7 * r + 0.3 * rer * e;
                rate[k] = r / (e * (self.power[k] + 10.0));
            }
        }
        // Spread over the partitions, as in a multidelay filter.
        let norm = RATE_BOOST / PARTS as f32;
        for (w, x) in self.w.iter_mut().zip(&self.xs) {
            for k in 0..BINS {
                w[k] += x[k].conj() * ef[k] * (rate[k] * norm);
            }
        }
        // Keep partitions proper (causal, BLOCK-long) filters: the first,
        // which matters most, every block, the others in turn.
        let p = 1 + self.next_constrain;
        self.next_constrain = (self.next_constrain + 1) % (PARTS - 1);
        for p in [0, p] {
            let wp = self.w[p].clone();
            let mut t = self.inverse(&wp);
            t[BLOCK..].iter_mut().for_each(|v| *v = 0.0);
            self.w[p] = self.forward(&t);
        }

        // The output is the foreground filter's.
        let (e, y) = (fe, fy);
        let see = sff + 1.0;

        // Residual echo: suppress each frequency by how much of it is
        // still echo.
        let mut ef_frame = self.e_prev.clone();
        ef_frame.extend_from_slice(&e);
        self.e_prev.copy_from_slice(&e);
        let mut yf_frame = self.y_prev.clone();
        yf_frame.extend_from_slice(&y);
        self.y_prev.copy_from_slice(&y);
        for (i, v) in ef_frame.iter_mut().enumerate() {
            *v *= self.window[i];
        }
        for (i, v) in yf_frame.iter_mut().enumerate() {
            *v *= self.window[i];
        }
        // The far end on the same windowed frame, for the echo's loudness.
        let mut xw = self.x_win_prev.clone();
        xw.extend_from_slice(&far);
        self.x_win_prev.copy_from_slice(&far);
        for (v, w) in xw.iter_mut().zip(&self.window) {
            *v *= w;
        }
        let mut es = self.forward(&ef_frame);
        let ys = self.forward(&yf_frame);
        let power = |s: &[C]| s.iter().map(|c| c.norm_sqr()).collect::<Vec<f32>>();
        let xw = power(&self.forward(&xw));
        let (echo, only) = self.path.step(&xw, &power(&es), self.located);
        let mut left = [1.0f32; NBANDS];
        for b in 0..NBANDS {
            let m = self.path.mic[b] + 1.0;
            left[b] = ((m - echo[b]) / m).clamp(0.0, 1.0);
        }
        // Fades out over about 30 ms and back in within 5.
        let to = if only { DUCK } else { 1.0 };
        let duck = &mut self.path.duck;
        *duck = if to < *duck {
            *duck * 0.6 + to * 0.4
        } else {
            to
        };
        let duck = *duck;
        let mut band = 0;
        let residual_share = self.leak.clamp(0.05, 1.0);
        for k in 0..BINS {
            let e2 = es[k].norm_sqr() + 1.0;
            let r = residual_share * ys[k].norm_sqr();
            while band + 1 < NBANDS && k >= BANDS[band + 1] {
                band += 1;
            }
            let g = ((e2 - 2.0 * r) / e2).min(left[band]).clamp(MIN_GAIN, 1.0);
            // Drop fast, recover a little slower: no flutter.
            self.gain[k] = if g < self.gain[k] {
                g
            } else {
                0.6 * self.gain[k] + 0.4 * g
            };
            es[k] *= self.gain[k] * duck;
        }
        let out = self.inverse(&es);
        for i in 0..BLOCK {
            mic[i] = (self.overlap[i] + out[i] * self.window[i]) / SCALE;
            self.overlap[i] = out[BLOCK + i] * self.window[BLOCK + i];
        }

        // Nobody here is talking, by the bands' loudness or because the
        // filter took most of the mic away (9 dB or more).
        self.echo_only =
            only || (self.adapted && syy > n * 1e4 && sdd > 8.0 * see && self.path.near_hold == 0);
        if syy > n * 1000.0 && sdd > 0.0 {
            let erle = 10.0 * (sdd / see).max(1e-3).log10();
            self.erle_db = 0.95 * self.erle_db + 0.05 * erle;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A noisy, talk-like signal: syllables of uneven length and
    /// loudness, with pauses, like speech (no fixed rhythm).
    fn talker(seed: u32, len: usize, amp: f32) -> Vec<f32> {
        let mut rng = seed;
        let next = |rng: &mut u32| {
            *rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (*rng >> 8) as f32 / (1 << 24) as f32
        };
        let mut out = Vec::with_capacity(len);
        let mut lp = 0.0f32;
        while out.len() < len {
            let syllable = (48.0 * (80.0 + 220.0 * next(&mut rng))) as usize;
            let loud = if next(&mut rng) < 0.15 {
                0.0
            } else {
                0.3 + next(&mut rng)
            };
            for i in 0..syllable {
                let shape = (std::f32::consts::PI * i as f32 / syllable as f32).sin();
                lp = 0.85 * lp + 0.15 * (next(&mut rng) - 0.5);
                out.push(lp * 6.0 * amp * loud * shape);
            }
        }
        out.truncate(len);
        out
    }

    /// A room: a delay, then decaying reflections.
    fn room(delay: usize, tail: usize) -> Vec<f32> {
        let mut h = vec![0.0f32; delay + tail];
        let mut rng = 99u32;
        for (i, v) in h[delay..].iter_mut().enumerate() {
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let r = (rng >> 8) as f32 / (1 << 24) as f32 - 0.5;
            *v = r * (-(i as f32) / (tail as f32 / 5.0)).exp() * 0.6;
        }
        h[delay] = 0.5;
        h
    }

    fn convolve(x: &[f32], h: &[f32]) -> Vec<f32> {
        let mut y = vec![0.0; x.len()];
        for (i, out) in y.iter_mut().enumerate() {
            let mut acc = 0.0;
            for (j, hj) in h.iter().enumerate().take(i + 1) {
                if *hj != 0.0 {
                    acc += hj * x[i - j];
                }
            }
            *out = acc;
        }
        y
    }

    fn energy(x: &[f32]) -> f32 {
        x.iter().map(|v| v * v).sum::<f32>() + 1e-12
    }

    #[test]
    fn echo_is_removed_and_our_voice_kept() {
        let secs = 12;
        let len = 48_000 * secs;
        let far = talker(1, len, 0.3);
        // 120 ms of speaker and mic buffering plus a 100 ms room.
        let echo = convolve(&far, &room(48 * 120, 48 * 100));
        // We start talking over the far end for the last 3 seconds.
        let near: Vec<f32> = talker(7, len, 0.2)
            .iter()
            .enumerate()
            .map(|(i, v)| if i >= 48_000 * 9 { *v } else { 0.0 })
            .collect();
        let mut aec = EchoCanceller::new();
        let mut out = vec![0.0f32; len];
        for b in 0..len / BLOCK {
            let r = b * BLOCK..(b + 1) * BLOCK;
            let mut mic: Vec<f32> = echo[r.clone()]
                .iter()
                .zip(&near[r.clone()])
                .map(|(e, n)| e + n)
                .collect();
            aec.process(&mut mic, &far[r.clone()]);
            out[r.clone()].copy_from_slice(&mic);
            if (b + 1) % 200 == 0 && std::env::var("AEC_TRACE").is_ok() {
                let s = (b + 1 - 200) * BLOCK..(b + 1) * BLOCK;
                let d: Vec<f32> = echo[s.clone()]
                    .iter()
                    .zip(&near[s.clone()])
                    .map(|(a, b)| a + b)
                    .collect();
                eprintln!(
                    "t={:.1}s erle {:.1} dB adapted {} leak {:.3} delay {} ms",
                    (b + 1) as f32 * BLOCK as f32 / 48000.0,
                    10.0 * (energy(&d) / energy(&out[s])).log10(),
                    aec.adapted,
                    aec.leak,
                    aec.delay_ms()
                );
            }
        }
        // Echo alone, seconds 5 to 9 (after learning): at least 25 dB down.
        let span = 48_000 * 5..48_000 * 9;
        let erle = 10.0 * (energy(&echo[span.clone()]) / energy(&out[span])).log10();
        assert!(erle > 25.0, "echo only {erle:.1} dB down");
        // Talking over it: our voice comes through, not cut to nothing.
        let talk = 48_000 * 9 + BLOCK..len;
        let kept = 10.0 * (energy(&out[talk.clone()]) / energy(&near[talk])).log10();
        assert!(kept > -6.0, "our voice lost {kept:.1} dB");
    }

    /// Real speech as both sides, and the time it takes:
    /// ZC_SPEECH_WAV=<16-bit 48 kHz mono wav>.
    #[test]
    #[ignore]
    fn real_speech() {
        let Ok(path) = std::env::var("ZC_SPEECH_WAV") else {
            return;
        };
        let b = std::fs::read(path).unwrap();
        let data = b.windows(4).position(|w| w == b"data").unwrap() + 8;
        let speech: Vec<f32> = b[data..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c) as f32 / 32768.0)
            .collect();
        // The far end talks the whole time; we answer over the second half
        // with the same voice shifted, the hardest case.
        let len = speech.len() - speech.len() % BLOCK;
        let far = &speech[..len];
        let echo = convolve(far, &room(48 * 80, 48 * 60));
        let half = len / 2;
        let near: Vec<f32> = (0..len)
            .map(|i| {
                if i >= half {
                    speech[(i + 48_000 * 3) % len] * 0.5
                } else {
                    0.0
                }
            })
            .collect();
        let mut aec = EchoCanceller::new();
        let mut out = vec![0.0f32; len];
        let started = std::time::Instant::now();
        let mut worst = std::time::Duration::ZERO;
        for b in 0..len / BLOCK {
            let r = b * BLOCK..(b + 1) * BLOCK;
            let mut mic: Vec<f32> = echo[r.clone()]
                .iter()
                .zip(&near[r.clone()])
                .map(|(e, n)| e + n)
                .collect();
            let t = std::time::Instant::now();
            aec.process(&mut mic, &far[r.clone()]);
            worst = worst.max(t.elapsed());
            out[r.clone()].copy_from_slice(&mic);
            if (b + 1) % 200 == 0 && std::env::var("AEC_TRACE").is_ok() {
                let s = (b + 1 - 200) * BLOCK..(b + 1) * BLOCK;
                let d: Vec<f32> = echo[s.clone()]
                    .iter()
                    .zip(&near[s.clone()])
                    .map(|(a, b)| a + b)
                    .collect();
                eprintln!(
                    "t={:.0}s in/out {:.1} dB leak {:.3} delay {}",
                    (b + 1) as f32 / 200.0,
                    10.0 * (energy(&d) / energy(&out[s])).log10(),
                    aec.leak,
                    aec.delay_ms()
                );
            }
        }
        let per_block = started.elapsed() / (len / BLOCK) as u32;
        let learned = 48_000 * 6..half;
        let erle = 10.0 * (energy(&echo[learned.clone()]) / energy(&out[learned])).log10();
        let talk = half + BLOCK..len;
        let kept = 10.0 * (energy(&out[talk.clone()]) / energy(&near[talk])).log10();
        eprintln!(
            "{:.1} s of speech: echo {erle:.1} dB down, our voice {kept:+.1} dB, delay {} ms, {per_block:?} a 5 ms block ({worst:?} worst)",
            len as f32 / 48_000.0,
            aec.delay_ms()
        );
    }

    /// Both sides on their own clocks, as devices run them: 10 ms blocks,
    /// the speakers starting `lead` seconds after the mic and running
    /// `ppm` faster, taking a break at `gap`. The far end is a ramp, so
    /// what the mic side reads says which moment it got. Returns how far
    /// off it was at worst once settled, in samples.
    fn worst_misread(lead: f64, ppm: f64, gap: Option<(f64, f64)>) -> f64 {
        let r = Reference::default();
        let mut a = Aligner::default();
        let rate = 48_000.0 * (1.0 + ppm * 1e-6);
        // Speaker position -> real time, block by block.
        let mut times: Vec<f64> = vec![];
        let mut t_spk = lead;
        let mut rng = 5u32;
        let mut jitter = move || {
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (rng >> 8) as f64 / (1 << 24) as f64 * 0.003
        };
        let mut worst = 0.0f64;
        let mut delays: Vec<(f64, f64)> = vec![];
        for block in 1..=12_000usize {
            let t = block as f64 * 0.01;
            while t_spk <= t {
                if let Some((at, len)) = gap
                    && t_spk >= at
                    && t_spk < at + len
                {
                    t_spk = at + len;
                    continue;
                }
                // Ramp: sample value = position / 1e5.
                let p = times.len() * 480;
                let pcm: Vec<f32> = (p..p + 480).flat_map(|i| [(i as f32) / 1e5; 2]).collect();
                r.push_stereo(&pcm);
                times.push(t_spk);
                r.played(0.0, t_spk + jitter());
                t_spk += 480.0 / rate;
            }
            a.heard(480, r.position(t + jitter()));
            if block % 2 == 0 {
                let got = a.pull(&r, 960);
                let p = got[0] as f64 * 1e5;
                let i = (p / 480.0) as usize;
                if p > 0.0 && i < times.len() {
                    let real = times[i] + (p - i as f64 * 480.0) / rate;
                    delays.push((t, (t - 0.02 - real) * 48_000.0));
                }
            }
        }
        let after = |from: f64| delays.iter().filter(move |d| d.0 > from);
        let settled = gap.map_or(5.0, |g| g.0 + g.1 + 5.0);
        let mid = after(settled).map(|d| d.1).sum::<f64>() / after(settled).count() as f64;
        for d in after(settled) {
            worst = worst.max((d.1 - mid).abs());
        }
        worst
    }

    #[test]
    fn reference_follows_the_clock() {
        for (lead, ppm, gap) in [
            (0.0, 0.0, None),
            // The mic opens first, as it always does here.
            (0.08, 0.0, None),
            (0.3, 100.0, None),
            (0.05, -100.0, None),
            // The speakers stop for a while and come back.
            (0.05, 30.0, Some((20.0, 1.3))),
        ] {
            let off = worst_misread(lead, ppm, gap);
            // Within 2 ms for two minutes (the ramp's own rounding included).
            assert!(
                off < 96.0,
                "lead {lead} ppm {ppm} {gap:?}: {off:.0} samples off"
            );
        }
    }

    #[test]
    fn no_speakers_no_reference() {
        let r = Reference::default();
        let mut a = Aligner::default();
        a.heard(480, r.position(1.0));
        assert_eq!(a.pull(&r, 4), vec![0.0; 4]);
    }

    /// A laptop on a desk: a small, distorting speaker close to the mic,
    /// from a cold start, with the far end talking first, us alone next,
    /// then both.
    #[test]
    fn a_distorting_speaker_is_silenced_and_we_are_heard() {
        let len = 48_000 * 18;
        let far = talker(3, len, 0.4);
        let driven: Vec<f32> = far.iter().map(|v| (v * 6.0).tanh() / 8.0).collect();
        let echo = convolve(&driven, &room(48 * 60, 48 * 40));
        let far: Vec<f32> = far
            .iter()
            .enumerate()
            .map(|(i, v)| {
                if (8..12).contains(&(i / 48_000)) {
                    0.0
                } else {
                    *v
                }
            })
            .collect();
        let echo: Vec<f32> = echo
            .iter()
            .enumerate()
            .map(|(i, v)| {
                if (8..12).contains(&(i / 48_000)) {
                    0.0
                } else {
                    *v
                }
            })
            .collect();
        let near: Vec<f32> = talker(9, len, 0.3)
            .iter()
            .enumerate()
            .map(|(i, v)| if i >= 48_000 * 8 { *v } else { 0.0 })
            .collect();
        let mut aec = EchoCanceller::new();
        let mut out = vec![];
        for b in 0..len / BLOCK {
            let r = b * BLOCK..(b + 1) * BLOCK;
            let mut mic: Vec<f32> = r.clone().map(|i| echo[i] + near[i]).collect();
            aec.process(&mut mic, &far[r]);
            out.extend(mic);
        }
        let ratio = |a: &[f32], b: &[f32], from: usize, to: usize| {
            let s = 48_000 * from..48_000 * to;
            10.0 * (energy(&a[s.clone()]) / energy(&b[s])).log10()
        };
        let first = ratio(&echo, &out, 0, 2);
        let then = ratio(&echo, &out, 3, 8);
        let alone = ratio(&out, &near, 9, 12);
        let both = ratio(&out, &near, 13, 18);
        eprintln!("first {first:.1} then {then:.1} alone {alone:.1} both {both:.1}");
        assert!(first > 15.0, "first seconds only {first:.1} dB down");
        assert!(then > 35.0, "echo only {then:.1} dB down");
        assert!(alone.abs() < 1.0, "our voice alone changed {alone:.1} dB");
        assert!(both > -6.0, "our voice lost {both:.1} dB");
    }
}
