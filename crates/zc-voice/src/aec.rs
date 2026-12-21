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
//! afterwards per frequency by a residual echo suppressor.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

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
/// Blocks of loudness compared when looking for the delay (2 s).
const DELAY_WINDOW: usize = 400;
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

/// What the speakers played, as the canceller's reference. The speaker
/// callback pushes, the microphone side pulls the same amount it captures.
#[derive(Default)]
pub struct Reference {
    inner: Mutex<RefState>,
}

#[derive(Default)]
struct RefState {
    buf: VecDeque<f32>,
    /// Samples handed out as silence because none had come yet; skipped
    /// when they do, so the two sides stay lined up.
    owed: usize,
    /// Times the reference had to be re-lined up.
    pub resyncs: u64,
}

/// More reference waiting than this (in samples) means the speaker side
/// ran ahead: drop down to [`REF_KEEP`] so the echo still comes after its
/// reference.
const REF_MAX: usize = 48 * 60;
const REF_KEEP: usize = 48 * 10;

impl Reference {
    /// Interleaved stereo at 48 kHz, as the mixer makes it.
    pub fn push_stereo(&self, pcm: &[f32]) {
        let mut s = self.inner.lock().unwrap();
        for p in pcm.chunks(2) {
            let v = (p[0] + p.get(1).copied().unwrap_or(p[0])) * 0.5;
            if s.owed > 0 {
                s.owed -= 1;
            } else {
                s.buf.push_back(v);
            }
        }
        // Nobody pulling (listening without a mic): keep it bounded.
        if s.buf.len() > 2 * REF_MAX {
            let drop = s.buf.len() - REF_MAX;
            s.buf.drain(..drop);
        }
    }

    /// The next `n` samples (silence where none came yet).
    pub fn pull(&self, n: usize) -> Vec<f32> {
        let mut s = self.inner.lock().unwrap();
        if s.buf.len() > REF_MAX + n {
            let drop = s.buf.len() - REF_KEEP - n;
            s.buf.drain(..drop);
            s.resyncs += 1;
        }
        let have = s.buf.len().min(n);
        let mut out: Vec<f32> = s.buf.drain(..have).collect();
        if have < n {
            s.owed = (s.owed + n - have).min(REF_MAX);
            out.resize(n, 0.0);
        }
        out
    }

    pub fn resyncs(&self) -> u64 {
        self.inner.lock().unwrap().resyncs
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
    // Scratch.
    time: Vec<f32>,
    spec: Vec<C>,
    /// Far-end samples kept to apply the delay.
    history: VecDeque<f32>,
    /// The delay applied to the far end, in samples.
    delay: usize,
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
            time: vec![0.0; 2 * BLOCK],
            spec: vec![C::default(); BINS],
            history: VecDeque::new(),
            delay: 0,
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

    /// The reference was cut and lined up again: the delay is unknown.
    pub fn realign(&mut self) {
        self.forget();
        self.candidate = None;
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
        if self.far_env.len() < keep || !self.blocks.is_multiple_of(50) {
            return;
        }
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
            let fx = &f[MAX_LAG - lag..MAX_LAG - lag + DELAY_WINDOW];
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
        if count >= 3 && want.abs_diff(self.delay) > DELAY_MARGIN * BLOCK {
            self.move_delay(want);
        }
    }

    /// Moves the delay and the filter with it, the opposite way, so what
    /// it learned stays where it was. Refused when that would cut off
    /// echo the filter has found: then the search was fooled (by us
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
        if total > 0.0 && dropped > 0.1 * total {
            return;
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
        let mut es = self.forward(&ef_frame);
        let ys = self.forward(&yf_frame);
        let residual_share = self.leak.clamp(0.05, 1.0);
        for k in 0..BINS {
            let e2 = es[k].norm_sqr() + 1.0;
            let r = residual_share * ys[k].norm_sqr();
            let g = ((e2 - 2.0 * r) / e2).clamp(MIN_GAIN, 1.0);
            // Drop fast, recover a little slower: no flutter.
            self.gain[k] = if g < self.gain[k] {
                g
            } else {
                0.6 * self.gain[k] + 0.4 * g
            };
            es[k] *= self.gain[k];
        }
        let out = self.inverse(&es);
        for i in 0..BLOCK {
            mic[i] = (self.overlap[i] + out[i] * self.window[i]) / SCALE;
            self.overlap[i] = out[BLOCK + i] * self.window[BLOCK + i];
        }

        // A strong echo estimate and the filter took most of the mic away
        // (9 dB or more): nobody here was talking.
        self.echo_only = self.adapted && syy > n * 1e4 && sdd > 8.0 * see;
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

    #[test]
    fn reference_stays_lined_up() {
        let r = Reference::default();
        // Nothing yet: silence, owed.
        assert_eq!(r.pull(4), vec![0.0; 4]);
        // The first four that come stand for the silence handed out.
        r.push_stereo(&[1.0, 1.0, 2.0, 2.0, 3.0, 3.0, 4.0, 4.0, 5.0, 5.0]);
        assert_eq!(r.pull(1), vec![5.0]);
        // Far too much waiting: cut back.
        r.push_stereo(&vec![0.5; 2 * (REF_MAX + 1000)]);
        assert_eq!(r.pull(10).len(), 10);
        assert_eq!(r.resyncs(), 1);
    }
}
