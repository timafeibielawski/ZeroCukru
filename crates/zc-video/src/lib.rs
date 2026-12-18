//! Screen sharing (DESIGN §9): capture a screen or one window, encode H.264,
//! and decode it on the viewer's side.
//!
//! On Windows the graphics card encodes when it can (`hw`, Media
//! Foundation); otherwise OpenH264, compiled from source, encodes on the
//! CPU. AV1 and simulcast come later. Building OpenH264 ourselves means Cisco's H.264 patent licence (which only
//! covers their binaries) does not apply; fine for a non-commercial
//! prototype, to revisit before any wider release.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[cfg(windows)]
mod hw;

use openh264::OpenH264API;
use openh264::decoder::Decoder;
use openh264::encoder::{
    BitRate, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, RateControlMode,
    UsageType,
};
use openh264::formats::{YUVBuffer, YUVSource};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("screen capture: {0}")]
    Capture(String),
    #[error("video codec: {0}")]
    Codec(String),
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(windows)]
mod wgc_window;

/// Windows smaller than this are toolbars and popups, not worth sharing.
const MIN_WINDOW: u32 = 120;
/// The sharer's own preview: small and at 10 fps is plenty.
const PREVIEW_HEIGHT: u32 = 360;
const PREVIEW_INTERVAL: Duration = Duration::from_millis(100);

/// What to share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    MainScreen,
    /// A monitor, by id.
    Screen(u32),
    /// One window, by id; other windows covering it are not captured.
    Window(u32),
}

#[derive(Clone, Debug)]
pub struct SourceInfo {
    pub source: Source,
    /// "Screen 1 (main)", or the window's title.
    pub title: String,
    /// The monitor's name, or the window's app.
    pub detail: String,
    pub width: u32,
    pub height: u32,
}

/// Screens, then windows, that can be shared right now.
pub fn sources() -> Vec<SourceInfo> {
    let mut out = Vec::new();
    if let Ok(monitors) = xcap::Monitor::all() {
        for (i, m) in monitors.iter().enumerate() {
            let Ok(id) = m.id() else { continue };
            let main = if m.is_primary().unwrap_or(false) {
                " (main)"
            } else {
                ""
            };
            out.push(SourceInfo {
                source: Source::Screen(id),
                title: format!("Screen {}{main}", i + 1),
                detail: m.friendly_name().or_else(|_| m.name()).unwrap_or_default(),
                width: m.width().unwrap_or(0),
                height: m.height().unwrap_or(0),
            });
        }
    }
    if let Ok(windows) = xcap::Window::all() {
        let me = std::process::id();
        for w in windows {
            let title = w.title().unwrap_or_default();
            let (width, height) = (w.width().unwrap_or(0), w.height().unwrap_or(0));
            // Minimized windows deliver no frames, so they can't be shared.
            if title.trim().is_empty()
                || width < MIN_WINDOW
                || height < MIN_WINDOW
                || w.is_minimized().unwrap_or(true)
                || w.pid().ok() == Some(me)
            {
                continue;
            }
            let Ok(id) = w.id() else { continue };
            out.push(SourceInfo {
                source: Source::Window(id),
                title,
                detail: w.app_name().unwrap_or_default(),
                width,
                height,
            });
        }
    }
    out
}

/// The sharer's view of their own stream. Frames are only made while
/// something asks for them, so a hidden preview costs nothing.
#[derive(Default)]
pub struct Preview {
    wanted: AtomicBool,
    counter: AtomicU64,
    frame: Mutex<Option<(u64, Arc<Image>)>>,
}

impl Preview {
    pub fn set_wanted(&self, on: bool) {
        self.wanted.store(on, Ordering::Relaxed);
    }

    /// The newest preview frame, with a number that changes with each one.
    pub fn latest(&self) -> Option<(u64, Arc<Image>)> {
        self.frame.lock().unwrap().clone()
    }

    fn wanted(&self) -> bool {
        self.wanted.load(Ordering::Relaxed)
    }

    fn put(&self, img: Image) {
        let n = self.counter.fetch_add(1, Ordering::Relaxed) + 1;
        *self.frame.lock().unwrap() = Some((n, Arc::new(img)));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quality {
    /// Frames are scaled down to at most this height.
    pub max_height: u32,
    pub fps: u32,
    pub bitrate: u32,
}

impl Quality {
    pub const HD_30: Quality = Quality {
        max_height: 720,
        fps: 30,
        bitrate: 2_500_000,
    };
    pub const FULL_HD_30: Quality = Quality {
        max_height: 1080,
        fps: 30,
        bitrate: 6_000_000,
    };
    pub const FULL_HD_60: Quality = Quality {
        max_height: 1080,
        fps: 60,
        bitrate: 7_000_000,
    };

    pub fn label(&self) -> String {
        format!("{}p{}", self.max_height, self.fps)
    }
}

pub struct EncodedFrame {
    /// H.264 Annex B.
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub width: u32,
    pub height: u32,
}

/// A running screen share. Dropping it stops capture.
pub struct Share {
    stop: Arc<AtomicBool>,
    keyframe: Arc<AtomicBool>,
    preview: Arc<Preview>,
    thread: Option<JoinHandle<()>>,
}

impl Share {
    /// Starts capturing `source`. `on_frame` gets every encoded frame on the
    /// capture thread and replies whether the next frame must be a keyframe
    /// (a viewer fell behind) and what bitrate the links can take. `on_end` runs if capture stops by itself, for
    /// example because the shared window was closed.
    pub fn start(
        source: Source,
        quality: Quality,
        on_frame: impl FnMut(EncodedFrame) -> FrameReply + Send + 'static,
        on_end: impl FnOnce(String) + Send + 'static,
    ) -> Result<Share> {
        let stop = Arc::new(AtomicBool::new(false));
        let keyframe = Arc::new(AtomicBool::new(true));
        let preview = Arc::new(Preview::default());
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let thread = {
            let job = Job {
                source,
                quality,
                stop: stop.clone(),
                keyframe: keyframe.clone(),
                preview: preview.clone(),
            };
            std::thread::Builder::new()
                .name("zc-screen".into())
                .spawn(move || capture_loop(job, ready_tx, on_frame, on_end))
                .map_err(|e| Error::Capture(e.to_string()))?
        };
        ready_rx
            .recv()
            .map_err(|_| Error::Capture("capture thread died".into()))??;
        Ok(Share {
            stop,
            keyframe,
            preview,
            thread: Some(thread),
        })
    }

    /// What the sharer sees of their own stream.
    pub fn preview(&self) -> Arc<Preview> {
        self.preview.clone()
    }

    /// Makes the next frame a keyframe, for a viewer who just joined or lost
    /// frames.
    pub fn request_keyframe(&self) {
        self.keyframe.store(true, Ordering::Relaxed);
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn cap(e: impl std::fmt::Display) -> Error {
    Error::Capture(e.to_string())
}

fn codec(e: impl std::fmt::Display) -> Error {
    Error::Codec(e.to_string())
}

/// Raw pixels from a capture source.
struct Raw {
    width: u32,
    height: u32,
    data: Vec<u8>,
    /// Blue first (Windows Graphics Capture) instead of red first.
    bgra: bool,
}

enum Grab {
    Frame(Raw),
    /// Nothing changed on screen.
    Idle,
    Ended(String),
}

enum Grabber {
    Screen {
        recorder: xcap::VideoRecorder,
        frames: xcap::FrameReceiver,
    },
    #[cfg(windows)]
    Window(wgc_window::WindowCapture, Pace),
    #[cfg(not(windows))]
    Window(xcap::Window, Pace),
}

/// Paces polled capture: waits only for what is left of the frame interval
/// after encoding, instead of a whole interval on top of it.
struct Pace(Option<Instant>);

impl Pace {
    fn wait(&mut self, interval: Duration) {
        let now = Instant::now();
        let due = self.0.map_or(now, |last| last + interval);
        if due > now {
            std::thread::sleep(due - now);
        }
        // Behind by more than a frame: start counting afresh.
        self.0 = Some(if now > due + interval { now } else { due });
    }
}

impl Grabber {
    fn open(source: Source, fps: u32) -> Result<Self> {
        let monitor = match source {
            #[cfg(windows)]
            Source::Window(id) => {
                return wgc_window::WindowCapture::new(id)
                    .map(|w| Grabber::Window(w, Pace(None)))
                    .map_err(cap);
            }
            #[cfg(not(windows))]
            Source::Window(id) => {
                let w = xcap::Window::all()
                    .map_err(cap)?
                    .into_iter()
                    .find(|w| w.id().ok() == Some(id))
                    .ok_or_else(|| cap("that window is gone"))?;
                return Ok(Grabber::Window(w, Pace(None)));
            }
            Source::Screen(id) => {
                let monitors = xcap::Monitor::all().map_err(cap)?;
                monitors
                    .into_iter()
                    .find(|m| m.id().ok() == Some(id))
                    .ok_or_else(|| cap("that screen is gone"))?
            }
            Source::MainScreen => {
                let monitors = xcap::Monitor::all().map_err(cap)?;
                let main = monitors
                    .iter()
                    .position(|m| m.is_primary().unwrap_or(false))
                    .unwrap_or(0);
                monitors
                    .into_iter()
                    .nth(main)
                    .ok_or_else(|| cap("no monitor found"))?
            }
        };
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let r = monitor.video_recorder_with_options(
            xcap::VideoRecorderOptions::default()
                .fps(fps)
                .channel_capacity(1),
        );
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let r = {
            let _ = fps;
            monitor.video_recorder()
        };
        let (recorder, frames) = r.map_err(cap)?;
        recorder.start().map_err(cap)?;
        Ok(Grabber::Screen { recorder, frames })
    }

    /// The next frame, waiting at most `wait`.
    fn next(&mut self, wait: Duration) -> Grab {
        match self {
            Grabber::Screen { frames, .. } => match frames.recv_timeout(wait) {
                Ok(f) => Grab::Frame(Raw {
                    width: f.width,
                    height: f.height,
                    data: f.raw,
                    bgra: false,
                }),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Grab::Idle,
                Err(_) => Grab::Ended("screen capture stopped".into()),
            },
            #[cfg(windows)]
            Grabber::Window(w, pace) => {
                pace.wait(wait);
                if w.is_closed() {
                    return Grab::Ended("the shared window was closed".into());
                }
                match w.latest() {
                    Ok(Some(f)) => Grab::Frame(Raw {
                        width: f.width,
                        height: f.height,
                        data: f.data,
                        bgra: true,
                    }),
                    Ok(None) => Grab::Idle,
                    Err(e) => Grab::Ended(format!("window capture failed: {e}")),
                }
            }
            #[cfg(not(windows))]
            Grabber::Window(w, pace) => {
                pace.wait(wait);
                match w.capture_image() {
                    Ok(img) => Grab::Frame(Raw {
                        width: img.width(),
                        height: img.height(),
                        data: img.into_raw(),
                        bgra: false,
                    }),
                    Err(e) => Grab::Ended(format!("window capture failed: {e}")),
                }
            }
        }
    }
}

impl Drop for Grabber {
    fn drop(&mut self) {
        if let Grabber::Screen { recorder, .. } = self {
            let _ = recorder.stop();
        }
    }
}

fn new_encoder(q: Quality) -> Result<Encoder> {
    new_encoder_with(q, Speed::Fast)
}

/// Encoder speed presets, compared in `stage_timings`.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(not(test), allow(dead_code))]
enum Speed {
    /// openh264 defaults.
    Default,
    /// Low complexity, no background analysis or adaptive quantisation.
    Fast,
}

fn new_encoder_with(q: Quality, speed: Speed) -> Result<Encoder> {
    let threads = encoder_threads() as u16;
    let config = EncoderConfig::new()
        .bitrate(BitRate::from_bps(q.bitrate))
        .max_frame_rate(FrameRate::from_hz(q.fps as f32))
        .usage_type(UsageType::ScreenContentRealTime)
        .rate_control_mode(RateControlMode::Bitrate)
        .skip_frames(true)
        .intra_frame_period(IntraFramePeriod::from_num_frames(q.fps * 10))
        .num_threads(threads);
    let config = match speed {
        Speed::Default => config,
        Speed::Fast => config
            .complexity(openh264::encoder::Complexity::Low)
            .background_detection(false)
            .adaptive_quantization(false),
    };
    Encoder::with_api_config(OpenH264API::from_source(), config).map_err(codec)
}

/// The process that owns a shared window, so its sound can go along.
pub fn window_process(id: u32) -> Option<u32> {
    xcap::Window::all()
        .ok()?
        .into_iter()
        .find(|w| w.id().ok() == Some(id))?
        .pid()
        .ok()
}

/// Output size: at most `max_height` tall, even dimensions (needed by 4:2:0).
pub fn target_size(width: u32, height: u32, max_height: u32) -> (u32, u32) {
    let (w, h) = if height > max_height {
        let w = (width as u64 * max_height as u64 / height as u64) as u32;
        (w, max_height)
    } else {
        (width, height)
    };
    (w & !1, h & !1)
}

/// Nearest-neighbour scaling of tightly packed RGBA.
pub fn scale_rgba(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    scale_to_rgba(src, sw, sh, dw, dh, false)
}

/// Bilinear scaling to RGBA (see [`taps`]), from RGBA or (with `bgra`)
/// BGRA. Rows are split across cores: at 1440p this is most of a frame's
/// work outside the encoder.
fn scale_to_rgba(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32, bgra: bool) -> Vec<u8> {
    if (sw, sh) == (dw, dh) && !bgra {
        return src.to_vec();
    }
    let cols = taps(sw, dw);
    let lines = taps(sh, dh);
    let stride = sw as usize * 4;
    let order = if bgra { [2, 1, 0, 3] } else { [0, 1, 2, 3] };
    let px = |row: usize, col: usize| {
        let at = row * stride + col * 4;
        order.map(|c| src[at + c] as i32)
    };
    let mix = |a: [i32; 4], b: [i32; 4], w: i32| {
        [0, 1, 2, 3].map(|c| (a[c] * (256 - w) + b[c] * w + 128) >> 8)
    };
    let row_bytes = dw as usize * 4;
    let mut out = vec![0u8; row_bytes * dh as usize];
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().min(8))
        .unwrap_or(1);
    let rows_each = (dh as usize).div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        for (chunk, rows) in out.chunks_mut(rows_each * row_bytes).enumerate() {
            let (cols, lines, px, mix) = (&cols, &lines, &px, &mix);
            scope.spawn(move || {
                for (i, row) in rows.chunks_exact_mut(row_bytes).enumerate() {
                    let (r0, r1, wy) = lines[chunk * rows_each + i];
                    for (o, &(c0, c1, wx)) in row.as_chunks_mut::<4>().0.iter_mut().zip(cols) {
                        let mut v = px(r0, c0);
                        if wx != 0 || wy != 0 {
                            let top = mix(v, px(r0, c1), wx);
                            v = if wy == 0 {
                                top
                            } else {
                                mix(top, mix(px(r1, c0), px(r1, c1), wx), wy)
                            };
                        }
                        *o = v.map(|c| c as u8);
                    }
                }
            });
        }
    });
    out
}

/// A frame ready for the encoder: 4:2:0 planes and a fingerprint of the
/// picture, to notice when nothing changed.
struct Planes {
    width: u32,
    height: u32,
    yuv: YUVBuffer,
    print: u64,
}

/// Where each of `d` pixels in a line reads from in a line of `s`: the
/// two nearest source pixels and the second one's weight, out of 256.
/// Bilinear: a 1440p or 4K screen shrunk to 1080p keeps thin lines and
/// small text whole, where picking one pixel each dropped or doubled them.
fn taps(s: u32, d: u32) -> Vec<(usize, usize, i32)> {
    let last = s.max(1) as usize - 1;
    (0..d)
        .map(|i| {
            if s == d {
                return (i as usize, i as usize, 0);
            }
            let x = ((i as f64 + 0.5) * s as f64 / d as f64 - 0.5).max(0.0);
            let a = (x as usize).min(last);
            let w = ((x - a as f64) * 256.0).round() as i32;
            (a, (a + 1).min(last), w.clamp(0, 256))
        })
        .collect()
}

/// Scales RGBA (or BGRA) straight into 4:2:0 YUV in one pass, rows split
/// across cores. Same BT.601 limited-range maths as openh264's own
/// converter, in integers, so colours are unchanged; it saves a full-size
/// intermediate picture and a second pass over it.
fn to_planes(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32, bgra: bool) -> Planes {
    let (w, h) = (dw as usize, dh as usize);
    let (ri, bi) = if bgra { (2, 0) } else { (0, 2) };
    let cols = taps(sw, dw);
    let lines = taps(sh, dh);
    let stride = sw as usize * 4;
    // One source pixel's red, green and blue.
    let px = |row: usize, col: usize| {
        let at = row * stride + col * 4;
        [src[at + ri] as i32, src[at + 1] as i32, src[at + bi] as i32]
    };
    let mix = |a: [i32; 3], b: [i32; 3], w: i32| {
        [0, 1, 2].map(|c| (a[c] * (256 - w) + b[c] * w + 128) >> 8)
    };
    let sample = |row: (usize, usize, i32), col: (usize, usize, i32)| {
        let (r0, r1, wy) = row;
        let (c0, c1, wx) = col;
        if wx == 0 && wy == 0 {
            return px(r0, c0);
        }
        let top = mix(px(r0, c0), px(r0, c1), wx);
        if wy == 0 {
            return top;
        }
        mix(top, mix(px(r1, c0), px(r1, c1), wx), wy)
    };
    let mut out = vec![0u8; w * h * 3 / 2];
    let (yp, uv) = out.split_at_mut(w * h);
    let (up, vp) = uv.split_at_mut(w * h / 4);
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().min(8))
        .unwrap_or(1);
    let pairs_each = (h / 2).div_ceil(threads).max(1);
    let prints: Vec<u64> = std::thread::scope(|scope| {
        let jobs: Vec<_> = yp
            .chunks_mut(pairs_each * 2 * w)
            .zip(up.chunks_mut(pairs_each * w / 2))
            .zip(vp.chunks_mut(pairs_each * w / 2))
            .enumerate()
            .map(|(chunk, ((ys, us), vs))| {
                let (cols, lines, sample) = (&cols, &lines, &sample);
                scope.spawn(move || {
                    for p in 0..ys.len() / (2 * w) {
                        let top = (chunk * pairs_each + p) * 2;
                        let rows = [lines[top], lines[(top + 1).min(lines.len() - 1)]];
                        let (y0, y1) = ys[p * 2 * w..(p + 1) * 2 * w].split_at_mut(w);
                        for i in 0..w / 2 {
                            let mut sum = [0i32; 3];
                            for (r, yrow) in [(0, &mut *y0), (1, &mut *y1)] {
                                for dx in 0..2 {
                                    let [cr, cg, cb] = sample(rows[r], cols[i * 2 + dx]);
                                    yrow[i * 2 + dx] =
                                        (((66 * cr + 129 * cg + 25 * cb) >> 8) + 16) as u8;
                                    sum[0] += cr;
                                    sum[1] += cg;
                                    sum[2] += cb;
                                }
                            }
                            let [cr, cg, cb] = sum;
                            let at = p * w / 2 + i;
                            us[at] = ((-38 * cr - 74 * cg + 112 * cb + (128 << 10)) >> 10) as u8;
                            vs[at] = ((112 * cr - 94 * cg - 18 * cb + (128 << 10)) >> 10) as u8;
                        }
                    }
                    // Light fingerprint of the brightness plane (colour
                    // changes without any brightness change are rare enough).
                    ys.as_chunks::<8>().0.iter().fold(0u64, |h, c| {
                        (h.rotate_left(5) ^ u64::from_le_bytes(*c))
                            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
                    })
                })
            })
            .collect();
        jobs.into_iter().map(|j| j.join().unwrap()).collect()
    });
    let print = prints.iter().fold(0u64, |h, p| {
        (h.rotate_left(7) ^ p).wrapping_mul(0x100_0000_01B3)
    });
    Planes {
        width: dw,
        height: dh,
        yuv: YUVBuffer::from_vec(out, w, h),
        print,
    }
}

/// What the sender wants after a frame.
#[derive(Debug, Clone, Copy)]
pub struct FrameReply {
    /// Make the next frame a keyframe.
    pub keyframe: bool,
    /// Bitrate in thousandths of the quality's own (clamped to
    /// [`MIN_RATE`]..=1000).
    pub rate: u32,
}

/// The lowest bitrate a slow link pushes the encoder to, in thousandths.
pub const MIN_RATE: u32 = 150;

/// Splits each frame into one slice per encoder thread. openh264 only
/// encodes slices in parallel, and the crate always asks for a single
/// slice, so without this the threads we ask for sit idle. Applied after
/// the encoder has started (it starts on the first frame of each size).
fn use_slices(encoder: &mut Encoder, slices: u32) {
    use openh264_sys2::{ENCODER_OPTION_SVC_ENCODE_PARAM_EXT, SEncParamExt, SM_FIXEDSLCNUM_SLICE};
    let mut params = SEncParamExt::default();
    // SAFETY: the encoder is initialized (a frame was encoded at this size)
    // and both options read or write exactly one SEncParamExt.
    unsafe {
        let api = encoder.raw_api();
        if api.get_option(
            ENCODER_OPTION_SVC_ENCODE_PARAM_EXT,
            (&raw mut params).cast(),
        ) != 0
        {
            return;
        }
        let layer = &mut params.sSpatialLayers[0].sSliceArgument;
        if layer.uiSliceMode == SM_FIXEDSLCNUM_SLICE && layer.uiSliceNum == slices {
            return;
        }
        layer.uiSliceMode = SM_FIXEDSLCNUM_SLICE;
        layer.uiSliceNum = slices;
        // openh264 lowered this to 1 for the single slice; ask again.
        params.iMultipleThreadIdc = slices as _;
        if api.set_option(
            ENCODER_OPTION_SVC_ENCODE_PARAM_EXT,
            (&raw mut params).cast(),
        ) != 0
        {
            tracing::warn!("could not split frames into {slices} slices");
        }
    }
}

fn encoder_threads() -> u32 {
    std::thread::available_parallelism()
        .map(|n| n.get().min(4) as u32)
        .unwrap_or(2)
}

/// `ENCODER_OPTION_BITRATE` in openh264's API and its argument.
const OPTION_BITRATE: i32 = 5;
const SPATIAL_LAYER_ALL: i32 = 4;
#[repr(C)]
struct BitrateInfo {
    layer: i32,
    bitrate: i32,
}

fn set_encoder_bitrate(encoder: &mut Encoder, bps: u32) {
    let mut info = BitrateInfo {
        layer: SPATIAL_LAYER_ALL,
        bitrate: bps as i32,
    };
    // SAFETY: the encoder is alive and the option takes a pointer to this
    // exact layout (SBitrateInfo), read during the call.
    let r = unsafe {
        encoder
            .raw_api()
            .set_option(OPTION_BITRATE as _, (&mut info as *mut BitrateInfo).cast())
    };
    if r != 0 {
        tracing::warn!("could not change the video bitrate ({r})");
    }
}

struct Job {
    source: Source,
    quality: Quality,
    stop: Arc<AtomicBool>,
    keyframe: Arc<AtomicBool>,
    preview: Arc<Preview>,
}

fn capture_loop(
    job: Job,
    ready: std::sync::mpsc::Sender<Result<()>>,
    mut on_frame: impl FnMut(EncodedFrame) -> FrameReply,
    on_end: impl FnOnce(String),
) {
    let Job {
        source,
        quality: q,
        stop,
        keyframe,
        preview,
    } = job;
    let mut rate = 1000;
    let mut applied_rate = 1000;
    let opened = Grabber::open(source, q.fps).and_then(|g| new_encoder(q).map(|e| (g, e)));
    let (mut grabber, mut encoder) = match opened {
        Ok(v) => v,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    let interval = Duration::from_secs_f64(1.0 / q.fps.max(1) as f64);
    let mut size = (0, 0);
    let mut sliced = false;
    // The graphics card's encoder when there is one; openh264 otherwise,
    // or for the rest of the share if the card's encoder fails.
    #[cfg(windows)]
    let mut gpu: Option<hw::HwEncoder> = None;
    #[cfg(windows)]
    let mut gpu_ok = std::env::var("ZC_SOFTWARE_VIDEO").as_deref() != Ok("1");
    // The last captured picture: re-encoded as a keyframe when a viewer
    // joins while nothing on screen is changing.
    let mut last: Option<Planes> = None;
    let mut last_preview = Instant::now() - PREVIEW_INTERVAL;
    let mut ended = None;
    while !stop.load(Ordering::Relaxed) {
        match grabber.next(interval) {
            Grab::Frame(raw) => {
                if raw.data.is_empty() || raw.width < 16 || raw.height < 16 {
                    continue;
                }
                if preview.wanted() && last_preview.elapsed() >= PREVIEW_INTERVAL {
                    last_preview = Instant::now();
                    let (pw, ph) = target_size(raw.width, raw.height, PREVIEW_HEIGHT);
                    preview.put(Image {
                        width: pw as usize,
                        height: ph as usize,
                        rgba: scale_to_rgba(&raw.data, raw.width, raw.height, pw, ph, raw.bgra),
                    });
                }
                let (w, h) = target_size(raw.width, raw.height, q.max_height);
                let planes = to_planes(&raw.data, raw.width, raw.height, w, h, raw.bgra);
                let same = last
                    .as_ref()
                    .is_some_and(|l| (l.width, l.height, l.print) == (w, h, planes.print));
                last = Some(planes);
                // Nothing changed (a redraw of the same picture): send
                // nothing, unless someone needs a keyframe.
                if same && !keyframe.load(Ordering::Relaxed) {
                    continue;
                }
            }
            Grab::Idle => {
                if last.is_none() || !keyframe.load(Ordering::Relaxed) {
                    continue;
                }
            }
            Grab::Ended(why) => {
                ended = Some(why);
                break;
            }
        }
        let Some(planes) = &last else { continue };
        let (w, h) = (planes.width, planes.height);
        let bps = (q.bitrate as u64 * rate as u64 / 1000) as u32;
        if (w, h) != size {
            size = (w, h);
            keyframe.store(true, Ordering::Relaxed);
            sliced = false;
            #[cfg(windows)]
            if gpu_ok {
                gpu = None;
                match hw::HwEncoder::new(w, h, q.fps, bps) {
                    Ok(e) => {
                        tracing::info!("encoding on {}", e.name());
                        gpu = Some(e);
                    }
                    Err(e) => {
                        tracing::info!("no graphics card encoder, using the CPU: {e}");
                        gpu_ok = false;
                    }
                }
            }
        }
        if rate != applied_rate {
            applied_rate = rate;
            #[cfg(windows)]
            if let Some(g) = gpu.as_mut() {
                g.set_bitrate(bps);
            }
            set_encoder_bitrate(&mut encoder, bps);
        }
        let forced = keyframe.swap(false, Ordering::Relaxed);
        // (data, keyframe) for each finished frame.
        let mut done: Vec<(Vec<u8>, bool)> = vec![];
        let mut on_gpu = false;
        #[cfg(windows)]
        if let Some(g) = gpu.as_mut() {
            on_gpu = true;
            match g.encode(&planes.yuv, forced) {
                Ok(frames) => done.extend(frames.into_iter().map(|f| (f.data, f.keyframe))),
                Err(e) => {
                    tracing::warn!("graphics card encoder failed, using the CPU: {e}");
                    gpu = None;
                    gpu_ok = false;
                    keyframe.store(true, Ordering::Relaxed);
                    applied_rate = 0;
                    continue;
                }
            }
        }
        if !on_gpu {
            if forced {
                encoder.force_intra_frame();
            }
            let encoded = match encoder.encode(&planes.yuv) {
                Ok(b) => b,
                Err(e) => {
                    tracing::warn!("encode failed: {e}");
                    keyframe.fetch_or(forced, Ordering::Relaxed);
                    continue;
                }
            };
            let kind = encoded.frame_type();
            let data = encoded.to_vec();
            if !sliced {
                // The encoder (re)started on this frame; now it can be split.
                sliced = true;
                use_slices(&mut encoder, encoder_threads());
                applied_rate = 0;
            }
            if !matches!(kind, FrameType::Skip | FrameType::Invalid) && !data.is_empty() {
                done.push((data, matches!(kind, FrameType::IDR | FrameType::I)));
            }
        }
        if done.is_empty() {
            // Dropped by rate control or still in the encoder; a keyframe
            // someone needs is still owed.
            keyframe.fetch_or(forced, Ordering::Relaxed);
            continue;
        }
        for (data, key) in done {
            let reply = on_frame(EncodedFrame {
                data,
                keyframe: key,
                width: w,
                height: h,
            });
            rate = reply.rate.clamp(MIN_RATE, 1000);
            if reply.keyframe {
                keyframe.store(true, Ordering::Relaxed);
            }
        }
    }
    drop(grabber);
    if let Some(why) = ended
        && !stop.load(Ordering::Relaxed)
    {
        on_end(why);
    }
}

/// A decoded frame, ready to show.
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

pub struct VideoDecoder {
    decoder: Decoder,
}

impl VideoDecoder {
    pub fn new() -> Result<Self> {
        Ok(Self {
            decoder: Decoder::new().map_err(codec)?,
        })
    }

    pub fn decode(&mut self, data: &[u8]) -> Result<Option<Image>> {
        let Some(yuv) = self.decoder.decode(data).map_err(codec)? else {
            return Ok(None);
        };
        let (width, height) = yuv.dimensions();
        let mut rgba = vec![0u8; width * height * 4];
        yuv.write_rgba8(&mut rgba);
        Ok(Some(Image {
            width,
            height,
            rgba,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openh264::formats::RgbaSliceU8;

    /// The one-pass converter gives what scaling and then openh264's own
    /// conversion gave, and notices changes.
    #[test]
    fn one_pass_matches_two_passes() {
        let (sw, sh, w, h) = (37u32, 23u32, 20u32, 12u32);
        let mut seed = 7u32;
        let src: Vec<u8> = (0..sw * sh * 4)
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (seed >> 16) as u8
            })
            .collect();
        for bgra in [false, true] {
            let px = scale_to_rgba(&src, sw, sh, w, h, bgra);
            let mut old = YUVBuffer::new(w as usize, h as usize);
            old.read_rgba8(RgbaSliceU8::new(&px, (w as usize, h as usize)));
            let new = to_planes(&src, sw, sh, w, h, bgra);
            assert_eq!(old.y(), new.yuv.y());
            // openh264's SIMD path rounds colour slightly differently.
            for (a, b) in old
                .u()
                .iter()
                .zip(new.yuv.u())
                .chain(old.v().iter().zip(new.yuv.v()))
            {
                assert!(a.abs_diff(*b) <= 1, "{a} vs {b}");
            }
        }
        let a = to_planes(&src, sw, sh, w, h, false).print;
        let mut changed = src.clone();
        changed[0] ^= 0xff;
        changed[1] ^= 0xff;
        assert_eq!(a, to_planes(&src, sw, sh, w, h, false).print);
        assert_ne!(a, to_planes(&changed, sw, sh, w, h, false).print);
    }

    #[test]
    fn shrinking_keeps_thin_lines() {
        // A one-pixel white line on black, at every column of a 2560 wide
        // screen shrunk to 1920: it must never vanish.
        let (sw, sh, dw, dh) = (2560u32, 16u32, 1920u32, 12u32);
        for col in 0..40 {
            let mut src = vec![0u8; (sw * sh * 4) as usize];
            for y in 0..sh {
                let at = ((y * sw + col) * 4) as usize;
                src[at..at + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
            let planes = to_planes(&src, sw, sh, dw, dh, false);
            let brightest = planes.yuv.y()[..dw as usize].iter().max().copied();
            assert!(
                brightest > Some(16 + 60),
                "line at {col} lost: {brightest:?}"
            );
        }
    }

    #[test]
    fn sizes_are_even_and_capped() {
        assert_eq!(target_size(2560, 1440, 1080), (1920, 1080));
        assert_eq!(target_size(1920, 1080, 1080), (1920, 1080));
        assert_eq!(target_size(1365, 767, 1080), (1364, 766));
        let src = vec![9u8; 4 * 4 * 4];
        assert_eq!(scale_rgba(&src, 4, 4, 2, 2).len(), 2 * 2 * 4);
        // Window capture hands over BGRA; the encoder wants RGBA.
        let bgra = [1u8, 2, 3, 4].repeat(4);
        assert_eq!(scale_to_rgba(&bgra, 2, 2, 2, 2, true)[..4], [3, 2, 1, 4]);
    }

    /// Needs a desktop and an open ZeroCukru window, so it only runs when
    /// asked: `cargo test -p zc-video -- --ignored`.
    #[test]
    #[ignore]
    fn shares_one_window() {
        let window = sources()
            .into_iter()
            .find(|s| matches!(s.source, Source::Window(_)) && s.title == "ZeroCukru")
            .expect("open ZeroCukru first");
        let frames = Arc::new(AtomicU64::new(0));
        let counted = frames.clone();
        let share = Share::start(
            window.source,
            Quality::HD_30,
            move |f| {
                assert!(!f.data.is_empty() && f.width % 2 == 0 && f.height % 2 == 0);
                counted.fetch_add(1, Ordering::Relaxed);
                FrameReply {
                    keyframe: false,
                    rate: 1000,
                }
            },
            |why| panic!("capture ended: {why}"),
        )
        .unwrap();
        share.preview().set_wanted(true);
        std::thread::sleep(Duration::from_millis(1500));
        assert!(frames.load(Ordering::Relaxed) >= 1, "no frames encoded");
        let (_, img) = share.preview().latest().expect("no preview frame");
        assert!(img.height <= PREVIEW_HEIGHT as usize && img.width > 0);
        // A viewer joining a still window still gets a keyframe.
        let before = frames.load(Ordering::Relaxed);
        share.request_keyframe();
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            frames.load(Ordering::Relaxed) > before,
            "keyframe not re-sent"
        );
    }

    #[test]
    fn preview_only_when_wanted() {
        let p = Preview::default();
        assert!(!p.wanted());
        p.set_wanted(true);
        p.put(Image {
            width: 2,
            height: 2,
            rgba: vec![0; 16],
        });
        let (a, _) = p.latest().unwrap();
        p.put(Image {
            width: 2,
            height: 2,
            rgba: vec![0; 16],
        });
        assert_ne!(p.latest().unwrap().0, a);
    }

    #[test]
    fn encode_then_decode_a_frame() {
        let (w, h) = (320usize, 240usize);
        let rgba: Vec<u8> = (0..w * h)
            .flat_map(|i| [(i % 255) as u8, (i / w % 255) as u8, 128, 255])
            .collect();
        let mut yuv = YUVBuffer::new(w, h);
        yuv.read_rgba8(RgbaSliceU8::new(&rgba, (w, h)));
        let mut enc = new_encoder(Quality::HD_30).unwrap();
        enc.force_intra_frame();
        let data = enc.encode(&yuv).unwrap().to_vec();
        assert!(!data.is_empty());
        let img = VideoDecoder::new().unwrap().decode(&data).unwrap().unwrap();
        assert_eq!((img.width, img.height), (w, h));
        assert_eq!(img.rgba.len(), w * h * 4);
    }

    /// Times each stage of sharing at 1080p60 on this PC. Run with
    /// `cargo test --release -p zc-video stage_timings -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn stage_timings() {
        let (sw, sh) = (2560u32, 1440u32);
        let q = Quality::FULL_HD_60;
        let (w, h) = target_size(sw, sh, q.max_height);
        for (speed, sliced) in [
            (Speed::Default, false),
            (Speed::Fast, false),
            (Speed::Fast, true),
        ] {
            let mut enc = new_encoder_with(q, speed).unwrap();
            let mut yuv = YUVBuffer::new(w as usize, h as usize);
            let n = 120;
            let (mut t_scale, mut t_yuv, mut t_enc, mut bytes) = (0.0, 0.0, 0.0, 0usize);
            let mut t_fused = 0.0;
            for f in 0..n {
                // A desktop-ish picture with a moving block, so frames differ.
                let raw: Vec<u8> = (0..sh)
                    .flat_map(|y| {
                        (0..sw).flat_map(move |x| {
                            let moving = (x / 64 + y / 64 + f) % 7 == 0;
                            let v = if moving {
                                230
                            } else {
                                ((x ^ y) & 0x3f) as u8 + 20
                            };
                            [v, v / 2, 255 - v, 255]
                        })
                    })
                    .collect();
                let t = Instant::now();
                let px = scale_to_rgba(&raw, sw, sh, w, h, true);
                t_scale += t.elapsed().as_secs_f64();
                let t = Instant::now();
                yuv.read_rgba8(RgbaSliceU8::new(&px, (w as usize, h as usize)));
                t_yuv += t.elapsed().as_secs_f64();
                let t = Instant::now();
                let planes = to_planes(&raw, sw, sh, w, h, true);
                t_fused += t.elapsed().as_secs_f64();
                let t = Instant::now();
                let out = enc.encode(&planes.yuv).unwrap().to_vec();
                if sliced && f == 0 {
                    use_slices(&mut enc, encoder_threads());
                }
                t_enc += t.elapsed().as_secs_f64();
                bytes += out.len();
            }
            let ms = |t: f64| t * 1000.0 / n as f64;
            println!(
                "{speed:?} sliced={sliced} per frame: was scale {:.2} + to YUV {:.2} ms, now one pass {:.2} ms, encode {:.2} ms -> {:.0} fps max, {:.1} Mbit/s at 60",
                ms(t_scale),
                ms(t_yuv),
                ms(t_fused),
                ms(t_enc),
                1000.0 / (ms(t_fused) + ms(t_enc)),
                bytes as f64 * 8.0 / n as f64 * 60.0 / 1e6
            );
        }
        // The real screen: how many frames capture hands over in 3 s.
        let mut g = Grabber::open(Source::MainScreen, 60).unwrap();
        let t = Instant::now();
        let mut frames = 0;
        let mut size = (0, 0);
        while t.elapsed() < Duration::from_secs(3) {
            if let Grab::Frame(r) = g.next(Duration::from_millis(16)) {
                frames += 1;
                size = (r.width, r.height);
            }
        }
        println!(
            "screen capture: {:.0} fps at {}x{}",
            frames as f64 / 3.0,
            size.0,
            size.1
        );
    }

    /// CPU time this process has used so far.
    #[cfg(windows)]
    fn process_cpu() -> Duration {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let (mut a, mut b, mut k, mut u) = Default::default();
        // SAFETY: plain query on our own process handle.
        unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u) }.unwrap();
        let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) * 100;
        Duration::from_nanos(t(k) + t(u))
    }

    #[cfg(not(windows))]
    fn process_cpu() -> Duration {
        Duration::ZERO
    }

    /// Frame rate a sharer really sends: shares the window titled by
    /// `ZC_FPS_WINDOW` (a moving picture) at 1080p60 for 5 s.
    /// `cargo test --release -p zc-video share_fps -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn share_fps() {
        let title = std::env::var("ZC_FPS_WINDOW").unwrap_or("motion test".into());
        let window = sources()
            .into_iter()
            .find(|s| s.title == title)
            .unwrap_or_else(|| {
                panic!(
                    "open the window first; have {:?}",
                    sources()
                        .iter()
                        .map(|s| s.title.clone())
                        .collect::<Vec<_>>()
                )
            });
        let stats = Arc::new(std::sync::Mutex::new((0usize, 0usize, 0usize)));
        let s2 = stats.clone();
        let share = Share::start(
            window.source,
            Quality::FULL_HD_60,
            move |f| {
                let mut s = s2.lock().unwrap();
                s.0 += 1;
                s.1 += f.data.len();
                s.2 += f.keyframe as usize;
                FrameReply {
                    keyframe: false,
                    rate: 1000,
                }
            },
            |why| panic!("capture ended: {why}"),
        )
        .unwrap();
        std::thread::sleep(Duration::from_secs(1));
        *stats.lock().unwrap() = (0, 0, 0);
        let cpu0 = process_cpu();
        std::thread::sleep(Duration::from_secs(5));
        println!(
            "CPU while sharing: {:.0}% of one core",
            (process_cpu() - cpu0).as_secs_f64() / 5.0 * 100.0
        );
        let (n, bytes, keys) = *stats.lock().unwrap();
        drop(share);
        // Capture alone, no encoding: what the window itself delivers.
        let mut g = Grabber::open(window.source, 60).unwrap();
        let t = Instant::now();
        let (mut got, mut work) = (0, Duration::ZERO);
        while t.elapsed() < Duration::from_secs(3) {
            if let Grab::Frame(raw) = g.next(Duration::from_millis(16)) {
                got += 1;
                let w0 = Instant::now();
                let (w, h) = target_size(raw.width, raw.height, 1080);
                let px = scale_to_rgba(&raw.data, raw.width, raw.height, w, h, raw.bgra);
                std::hint::black_box(px);
                work += w0.elapsed();
            }
        }
        println!(
            "capture alone: {:.1} fps, convert {:.2} ms/frame",
            got as f64 / 3.0,
            work.as_secs_f64() * 1000.0 / got.max(1) as f64
        );
        println!(
            "{:.1} fps, {:.2} Mbit/s, {keys} keyframes",
            n as f64 / 5.0,
            bytes as f64 * 8.0 / 5.0 / 1e6
        );
    }

    /// The GPU encoder makes frames our own decoder can show, keyframes
    /// on request, and is fast. Needs a hardware H.264 encoder.
    /// `cargo test --release -p zc-video gpu_encoder -- --ignored --nocapture`
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn gpu_encoder() {
        let (sw, sh, w, h) = (2560u32, 1440u32, 1920u32, 1080u32);
        let mut enc = hw::HwEncoder::new(w, h, 60, 7_000_000).expect("no GPU encoder");
        println!("using {}", enc.name());
        let mut dec = VideoDecoder::new().unwrap();
        let (mut frames, mut keys, mut shown, mut bytes) = (0, 0, 0, 0);
        let mut t_enc = Duration::ZERO;
        for f in 0..120u32 {
            let raw: Vec<u8> = (0..sh)
                .flat_map(|y| {
                    (0..sw).flat_map(move |x| {
                        let v = if (x / 64 + y / 64 + f) % 7 == 0 {
                            230
                        } else {
                            ((x ^ y) & 0x3f) as u8 + 20
                        };
                        [v, v / 2, 255 - v, 255]
                    })
                })
                .collect();
            let planes = to_planes(&raw, sw, sh, w, h, true);
            let t = Instant::now();
            let out = enc.encode(&planes.yuv, f == 60).unwrap();
            t_enc += t.elapsed();
            for o in out {
                frames += 1;
                keys += o.keyframe as u32;
                bytes += o.data.len();
                if let Some(img) = dec.decode(&o.data).unwrap() {
                    assert_eq!((img.width, img.height), (w as usize, h as usize));
                    shown += 1;
                }
            }
        }
        println!(
            "{frames} frames out, {shown} shown, {keys} keyframes, {:.2} ms per frame, {:.1} Mbit/s at 60",
            t_enc.as_secs_f64() * 1000.0 / 120.0,
            bytes as f64 * 8.0 / frames.max(1) as f64 * 60.0 / 1e6
        );
        assert!(frames >= 115, "frames went missing");
        assert!(shown >= 115, "decoder could not show them");
        assert!(keys >= 2, "first frame and the requested one are keyframes");
    }
}
