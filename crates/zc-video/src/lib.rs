//! Screen sharing (DESIGN §9): capture a screen or one window, encode H.264,
//! and decode it on the viewer's side.
//!
//! On Windows the graphics card encodes when it can (`hw`, Media
//! Foundation); otherwise OpenH264, compiled from source, encodes on the
//! CPU. AV1 and simulcast come later. Building OpenH264 ourselves means Cisco's H.264 patent licence (which only
//! covers their binaries) does not apply; fine for a non-commercial
//! prototype, to revisit before any wider release.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[cfg(windows)]
mod camera;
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
    /// A webcam, by its place in [`cameras`].
    Camera(u32),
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
                detail: app_name(&w.app_name().unwrap_or_default()),
                width,
                height,
            });
        }
    }
    out
}

/// An app that doesn't say its name comes as the path of its file, which
/// can hold the user's name: only the file's own name is kept.
fn app_name(detail: &str) -> String {
    let file = detail.rsplit(['\\', '/']).next().unwrap_or(detail);
    let cut = file.len().saturating_sub(4);
    match file.get(cut..) {
        Some(end) if end.eq_ignore_ascii_case(".exe") => file[..cut].to_string(),
        _ => file.to_string(),
    }
}

/// What viewers see a stream called: the app of a window (never its title,
/// which can be private), "Screen 1" or "Camera".
pub fn source_name(source: Source) -> String {
    let found = || sources().into_iter().find(|s| s.source == source);
    let name = match source {
        Source::Camera(_) => return "Camera".into(),
        Source::MainScreen => return "Screen".into(),
        Source::Screen(_) => found().map(|s| s.title.trim_end_matches(" (main)").to_string()),
        Source::Window(_) => found().map(|s| s.detail),
    };
    name.filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "Window".into())
}

/// Webcams that can be shared. Not part of [`sources`]: looking for them is
/// slower.
pub fn cameras() -> Vec<SourceInfo> {
    #[cfg(windows)]
    let names = camera::names();
    #[cfg(not(windows))]
    let names = Vec::<String>::new();
    (0..)
        .zip(names)
        .map(|(i, title)| SourceInfo {
            source: Source::Camera(i),
            title,
            detail: "Camera".into(),
            width: 0,
            height: 0,
        })
        .collect()
}

/// The sharer's view of their own stream. Frames are only made while
/// something asks for them, so a hidden preview costs nothing.
#[derive(Default)]
pub struct Preview {
    /// When it was last asked for.
    wanted: Mutex<Option<Instant>>,
    counter: AtomicU64,
    frame: Mutex<Option<(u64, Arc<Image>)>>,
}

impl Preview {
    /// Asks for frames for the next second; keep asking while it is shown.
    pub fn set_wanted(&self, on: bool) {
        *self
            .wanted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = on.then(Instant::now);
    }

    /// The newest preview frame, with a number that changes with each one.
    pub fn latest(&self) -> Option<(u64, Arc<Image>)> {
        self.frame
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn wanted(&self) -> bool {
        let asked = *self
            .wanted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        asked.is_some_and(|at| at.elapsed() < Duration::from_secs(1))
    }

    fn put(&self, img: Image) {
        let n = self.counter.fetch_add(1, Ordering::Relaxed) + 1;
        *self
            .frame
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((n, Arc::new(img)));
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
    hold: Arc<AtomicBool>,
    preview: Arc<Preview>,
    stats: Arc<ShareStats>,
    thread: Option<JoinHandle<()>>,
}

/// How a share is doing, for the diagnostics panel. Counters only grow;
/// times are recent averages in microseconds.
#[derive(Default)]
pub struct ShareStats {
    /// Pictures the capture delivered.
    pub captured: AtomicU64,
    /// Pictures that were the same as the last one (nothing sent).
    pub unchanged: AtomicU64,
    /// Pictures replaced by a newer one before the encoder got to them.
    pub dropped: AtomicU64,
    /// Pictures left out because the links were still clearing a backlog.
    pub held: AtomicU64,
    /// Frames out of the encoder.
    pub encoded: AtomicU64,
    pub convert_us: AtomicU64,
    pub encode_us: AtomicU64,
    /// The height being sent now (lowered when this PC can't keep up).
    pub height: AtomicU64,
    pub on_gpu: AtomicBool,
    pub encoder: Mutex<String>,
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
        let hold = Arc::new(AtomicBool::new(false));
        let preview = Arc::new(Preview::default());
        let stats = Arc::new(ShareStats::default());
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let thread = {
            let job = Job {
                source,
                quality,
                stop: stop.clone(),
                keyframe: keyframe.clone(),
                hold: hold.clone(),
                preview: preview.clone(),
                stats: stats.clone(),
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
            hold,
            preview,
            stats,
            thread: Some(thread),
        })
    }

    pub fn stats(&self) -> Arc<ShareStats> {
        self.stats.clone()
    }

    /// Set it to make the next frame a keyframe, from any thread.
    pub fn keyframe_handle(&self) -> Arc<AtomicBool> {
        self.keyframe.clone()
    }

    /// While it is set, new pictures are left out instead of encoded: the
    /// links are still clearing a backlog, and more frames would only join
    /// the queue. Nothing is lost to the viewer's decoder (the next frame
    /// follows the last one sent), the picture just waits.
    pub fn hold_handle(&self) -> Arc<AtomicBool> {
        self.hold.clone()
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
    Window(wgc_window::WindowCapture),
    #[cfg(not(windows))]
    Window(xcap::Window),
    #[cfg(windows)]
    Camera(camera::CameraCapture),
}

/// The frame clock: a fixed grid of due times. A frame is taken up to a
/// quarter of a frame early, and a late one doesn't move the grid, so the
/// rate holds at the target. (Restarting the clock on every late frame,
/// as the capture library does, turned 30 fps into about 25 on a 60 Hz
/// screen.)
struct Clock {
    interval: Duration,
    due: Instant,
}

impl Clock {
    fn new(fps: u32) -> Self {
        Self {
            interval: Duration::from_secs_f64(1.0 / fps.max(1) as f64),
            due: Instant::now(),
        }
    }

    /// The earliest a frame for the current slot may be taken.
    fn opens(&self) -> Instant {
        self.due.checked_sub(self.interval / 4).unwrap_or(self.due)
    }

    /// How long to keep looking for a frame for this slot.
    fn closes(&self) -> Instant {
        self.due + self.interval / 2
    }

    /// Moves to the next slot. Far behind (a long stall): start again now,
    /// without a burst of catch-up frames.
    fn advance(&mut self) {
        let now = Instant::now();
        self.due = (self.due + self.interval).max(now - self.interval / 4);
    }
}

#[cfg(test)]
mod clock_tests {
    use super::*;

    /// Frames from a 60 Hz screen, each arriving up to 15 ms late, still
    /// fill every slot of a 30 fps clock.
    #[test]
    fn late_frames_keep_the_rate() {
        let mut c = Clock::new(30);
        let start = c.due;
        let mut taken = 0;
        let mut t = start;
        let mut jitter = 7u64;
        for i in 0..600u32 {
            jitter = (jitter * 31 + 11) % 16;
            let arrival = start + Duration::from_micros(i as u64 * 16_667 + jitter * 1000);
            if arrival < t {
                continue;
            }
            t = arrival;
            if t >= c.opens() {
                taken += 1;
                c.due = (c.due + c.interval).max(t - c.interval / 4);
            }
        }
        // 600 frames at 60 Hz = 10 s: 30 fps is 300 frames.
        assert!(taken >= 295, "{taken}");
    }
}

impl Grabber {
    fn open(source: Source, fps: u32) -> Result<Self> {
        let monitor = match source {
            #[cfg(windows)]
            Source::Camera(i) => {
                return camera::CameraCapture::new(i)
                    .map(Grabber::Camera)
                    .map_err(cap);
            }
            #[cfg(not(windows))]
            Source::Camera(_) => return Err(cap("camera sharing works on Windows only")),
            #[cfg(windows)]
            Source::Window(id) => {
                return wgc_window::WindowCapture::new(id)
                    .map(Grabber::Window)
                    .map_err(cap);
            }
            #[cfg(not(windows))]
            Source::Window(id) => {
                let w = xcap::Window::all()
                    .map_err(cap)?
                    .into_iter()
                    .find(|w| w.id().ok() == Some(id))
                    .ok_or_else(|| cap("that window is gone"))?;
                return Ok(Grabber::Window(w));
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
            // Well above the share's rate: [`Clock`] picks the frames.
            xcap::VideoRecorderOptions::default()
                .fps((fps * 4).min(240))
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

    /// The frame for the clock's current slot: the newest one once the
    /// slot opens, or `Idle` if none came before it closes.
    fn next(&mut self, clock: &Clock) -> Grab {
        match self {
            Grabber::Screen { frames, .. } => {
                let mut newest = None;
                loop {
                    let now = Instant::now();
                    if newest.is_some() && now >= clock.opens() {
                        break;
                    }
                    let until = if newest.is_some() {
                        clock.opens()
                    } else {
                        clock.closes()
                    };
                    if now >= until {
                        break;
                    }
                    match frames.recv_timeout(until - now) {
                        Ok(f) => newest = Some(f),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Err(_) => return Grab::Ended("screen capture stopped".into()),
                    }
                }
                match newest {
                    Some(f) => Grab::Frame(Raw {
                        width: f.width,
                        height: f.height,
                        data: f.raw,
                        bgra: false,
                    }),
                    None => Grab::Idle,
                }
            }
            #[cfg(windows)]
            Grabber::Camera(c) => {
                let mut newest = None;
                loop {
                    let now = Instant::now();
                    if newest.is_some() && now >= clock.opens() {
                        break;
                    }
                    let until = if newest.is_some() {
                        clock.opens()
                    } else {
                        clock.closes()
                    };
                    if now >= until {
                        break;
                    }
                    match c.recv_timeout(until - now) {
                        Ok(Some(f)) => newest = Some(f),
                        Ok(None) => {}
                        Err(why) => return Grab::Ended(why),
                    }
                }
                match newest {
                    Some(f) => Grab::Frame(Raw {
                        width: f.width,
                        height: f.height,
                        data: f.data,
                        bgra: true,
                    }),
                    None => Grab::Idle,
                }
            }
            #[cfg(windows)]
            Grabber::Window(w) => {
                // Windows keep their newest frame for us: look once the slot
                // opens, then every couple of ms until one comes.
                let opens = clock.opens();
                let now = Instant::now();
                if opens > now {
                    std::thread::sleep(opens - now);
                }
                loop {
                    if w.is_closed() {
                        return Grab::Ended("the shared window was closed".into());
                    }
                    match w.latest() {
                        Ok(Some(f)) => {
                            return Grab::Frame(Raw {
                                width: f.width,
                                height: f.height,
                                data: f.data,
                                bgra: true,
                            });
                        }
                        Ok(None) if Instant::now() < clock.closes() => {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        Ok(None) => return Grab::Idle,
                        Err(e) => return Grab::Ended(format!("window capture failed: {e}")),
                    }
                }
            }
            #[cfg(not(windows))]
            Grabber::Window(w) => {
                let opens = clock.opens();
                let now = Instant::now();
                if opens > now {
                    std::thread::sleep(opens - now);
                }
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
    hold: Arc<AtomicBool>,
    preview: Arc<Preview>,
    stats: Arc<ShareStats>,
}

/// Heights a share steps down through when this PC can't keep the frame
/// rate up at full size, largest first.
fn steps(max_height: u32) -> Vec<u32> {
    let mut v: Vec<u32> = [max_height, 900, 720, 540]
        .into_iter()
        .filter(|h| *h <= max_height)
        .collect();
    v.dedup();
    v
}

/// The fewest frames a second a share should send; below it the picture
/// gets smaller instead.
pub const MIN_FPS: f64 = 25.0;
/// How long the frame rate must stay low before stepping down, and stay
/// comfortable before stepping back up.
const STEP_DOWN_AFTER: Duration = Duration::from_secs(2);
const STEP_UP_AFTER: Duration = Duration::from_secs(15);

/// A running average.
fn ema(cell: &AtomicU64, us: u64) {
    let old = cell.load(Ordering::Relaxed);
    let new = if old == 0 { us } else { (old * 7 + us) / 8 };
    cell.store(new, Ordering::Relaxed);
}

/// The newest picture waiting for the encoder. A newer one replaces it:
/// sending what's on screen now beats sending everything late.
#[derive(Default)]
struct Mailbox {
    slot: Mutex<(Option<Arc<Planes>>, bool)>,
    cv: std::sync::Condvar,
}

impl Mailbox {
    fn put(&self, p: Arc<Planes>) -> bool {
        let mut s = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let replaced = s.0.replace(p).is_some();
        self.cv.notify_one();
        replaced
    }

    fn close(&self) {
        self.slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .1 = true;
        self.cv.notify_one();
    }

    /// The next picture, or `None` once closed.
    fn take(&self) -> Option<Arc<Planes>> {
        let mut s = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if let Some(p) = s.0.take() {
                return Some(p);
            }
            if s.1 {
                return None;
            }
            s = self
                .cv
                .wait(s)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

/// Capture and scaling run on this thread, encoding on another, so the
/// two overlap: a frame costs the slower of the two, not their sum.
fn capture_loop(
    job: Job,
    ready: std::sync::mpsc::Sender<Result<()>>,
    on_frame: impl FnMut(EncodedFrame) -> FrameReply + Send + 'static,
    on_end: impl FnOnce(String),
) {
    let Job {
        source,
        quality: q,
        stop,
        keyframe,
        hold,
        preview,
        stats,
    } = job;
    let opened = Grabber::open(source, q.fps).and_then(|g| new_encoder(q).map(|e| (g, e)));
    let (mut grabber, encoder) = match opened {
        Ok(v) => v,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    let mailbox = Arc::new(Mailbox::default());
    // The size the bitrate allows (an index into `steps`), set by the
    // encoder thread.
    let rate_step = Arc::new(AtomicUsize::new(0));
    let encoding = {
        let (mailbox, keyframe, hold, stats, rate_step) = (
            mailbox.clone(),
            keyframe.clone(),
            hold.clone(),
            stats.clone(),
            rate_step.clone(),
        );
        std::thread::Builder::new()
            .name("zc-screen-encode".into())
            .spawn(move || {
                let shared = EncodeShared {
                    mailbox: &mailbox,
                    keyframe: &keyframe,
                    hold: &hold,
                    stats: &stats,
                    rate_step: &rate_step,
                };
                encode_loop(q, encoder, shared, on_frame)
            })
    };
    let mut clock = Clock::new(q.fps);
    let heights = steps(q.max_height);
    let mut step = 0usize;
    let mut low_since: Option<Instant> = None;
    let mut fine_since = Instant::now();
    // The last captured picture: re-encoded as a keyframe when a viewer
    // joins while nothing on screen is changing.
    let mut last: Option<Arc<Planes>> = None;
    let mut last_preview = Instant::now() - PREVIEW_INTERVAL;
    let mut ended = None;
    while !stop.load(Ordering::Relaxed) {
        let grabbed = grabber.next(&clock);
        clock.advance();
        match grabbed {
            Grab::Frame(raw) => {
                if raw.data.is_empty() || raw.width < 16 || raw.height < 16 {
                    continue;
                }
                stats.captured.fetch_add(1, Ordering::Relaxed);
                if preview.wanted() && last_preview.elapsed() >= PREVIEW_INTERVAL {
                    last_preview = Instant::now();
                    let (pw, ph) = target_size(raw.width, raw.height, PREVIEW_HEIGHT);
                    preview.put(Image {
                        width: pw as usize,
                        height: ph as usize,
                        rgba: scale_to_rgba(&raw.data, raw.width, raw.height, pw, ph, raw.bgra),
                    });
                }
                // The smaller of what this PC and what the bitrate allow.
                let at = step
                    .max(rate_step.load(Ordering::Relaxed))
                    .min(heights.len() - 1);
                let (w, h) = target_size(raw.width, raw.height, heights[at]);
                let t = Instant::now();
                let planes = to_planes(&raw.data, raw.width, raw.height, w, h, raw.bgra);
                ema(&stats.convert_us, t.elapsed().as_micros() as u64);
                stats.height.store(h as u64, Ordering::Relaxed);
                let same = last
                    .as_ref()
                    .is_some_and(|l| (l.width, l.height, l.print) == (w, h, planes.print));
                let planes = Arc::new(planes);
                last = Some(planes.clone());
                // Nothing changed (a redraw of the same picture): send
                // nothing, unless someone needs a keyframe.
                if same && !keyframe.load(Ordering::Relaxed) {
                    stats.unchanged.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                if mailbox.put(planes) {
                    stats.dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
            Grab::Idle => {
                if let Some(l) = &last
                    && keyframe.load(Ordering::Relaxed)
                {
                    mailbox.put(l.clone());
                }
            }
            Grab::Ended(why) => {
                ended = Some(why);
                break;
            }
        }
        // Keep at least MIN_FPS: if either stage is too slow for it, send
        // a smaller picture; go back up once there is plenty of room.
        let busy = stats
            .convert_us
            .load(Ordering::Relaxed)
            .max(stats.encode_us.load(Ordering::Relaxed)) as f64;
        let can = if busy > 0.0 { 1e6 / busy } else { f64::MAX };
        let want = (q.fps as f64).clamp(MIN_FPS + 2.0, 30.0);
        if can < want {
            fine_since = Instant::now();
            let since = *low_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= STEP_DOWN_AFTER && step + 1 < heights.len() {
                step += 1;
                low_since = None;
                tracing::info!(
                    "screen share: this PC can't keep up, sending {}p",
                    heights[step]
                );
            }
        } else {
            low_since = None;
            // Room for the next size up too (it costs about (up/now)^2).
            let up = heights.get(step.wrapping_sub(1)).copied();
            if let Some(up) = up {
                let grow = (up as f64 / heights[step] as f64).powi(2);
                if can >= want * grow * 1.2 && fine_since.elapsed() >= STEP_UP_AFTER {
                    step -= 1;
                    fine_since = Instant::now();
                }
            }
        }
    }
    mailbox.close();
    if let Ok(t) = encoding {
        let _ = t.join();
    }
    drop(grabber);
    if let Some(why) = ended
        && !stop.load(Ordering::Relaxed)
    {
        on_end(why);
    }
}

/// What the encode thread shares with the capture thread.
struct EncodeShared<'a> {
    mailbox: &'a Mailbox,
    keyframe: &'a AtomicBool,
    hold: &'a AtomicBool,
    stats: &'a ShareStats,
    rate_step: &'a AtomicUsize,
}

/// A bitrate below this share of the full one, times the picture's share of
/// the full pixel count, calls for the next size down: a smaller picture at
/// a low bitrate looks sharper than a big one starved of bits.
const BITS_PER_PIXEL_SHARE: f64 = 0.7;
/// How long the bitrate must allow a bigger picture before it comes back.
const SIZE_UP_AFTER: Duration = Duration::from_secs(4);
/// Over this many times the bitrate asked for, for this long, the card's
/// encoder is not following it and the CPU encoder takes over.
const OVERSHOOT: f64 = 1.4;
const OVERSHOOT_FOR: Duration = Duration::from_secs(3);
/// How long the full bitrate must hold before the card's encoder is tried
/// again.
const CARD_AGAIN_AFTER: Duration = Duration::from_secs(10);

/// The size index (into `heights`) that a bitrate of `rate` thousandths
/// allows.
fn step_for_rate(rate: u32, heights: &[u32]) -> usize {
    let max = heights[0] as f64;
    heights
        .iter()
        .position(|h| (*h as f64 / max).powi(2) * BITS_PER_PIXEL_SHARE * 1000.0 <= rate as f64)
        .unwrap_or(heights.len() - 1)
}

/// What an encoder actually produced lately, in bits a second.
#[derive(Default)]
struct Output {
    frames: VecDeque<(Instant, usize)>,
}

impl Output {
    const SPAN: Duration = Duration::from_millis(1500);

    fn add(&mut self, now: Instant, bytes: usize) {
        self.frames.push_back((now, bytes));
        while self
            .frames
            .front()
            .is_some_and(|(t, _)| now.duration_since(*t) > Self::SPAN)
        {
            self.frames.pop_front();
        }
    }

    /// `None` until a whole second has been seen.
    fn bps(&self, now: Instant) -> Option<f64> {
        let first = self.frames.front()?.0;
        let span = now.duration_since(first);
        if span < Duration::from_secs(1) {
            return None;
        }
        let bytes: usize = self.frames.iter().map(|(_, b)| b).sum();
        Some(bytes as f64 * 8.0 / span.as_secs_f64())
    }

    fn clear(&mut self) {
        self.frames.clear();
    }
}

fn encode_loop(
    q: Quality,
    mut encoder: Encoder,
    shared: EncodeShared,
    mut on_frame: impl FnMut(EncodedFrame) -> FrameReply,
) {
    let EncodeShared {
        mailbox,
        keyframe,
        hold,
        stats,
        rate_step,
    } = shared;
    let heights = steps(q.max_height);
    let mut size_wish = (0usize, Instant::now());
    let mut output = Output::default();
    // The card's encoder made far more than asked and was set aside.
    #[cfg(windows)]
    let mut card_set_aside = false;
    #[cfg(windows)]
    let mut over_since: Option<Instant> = None;
    #[cfg(windows)]
    let mut full_since: Option<Instant> = None;
    let mut rate = 1000;
    let mut applied_rate = 1000;
    let mut size = (0, 0);
    let mut sliced = false;
    // The graphics card's encoder when there is one; openh264 otherwise,
    // or for the rest of the share if the card's encoder fails.
    #[cfg(windows)]
    let mut gpu: Option<hw::HwEncoder> = None;
    #[cfg(windows)]
    let mut gpu_ok = std::env::var("ZC_SOFTWARE_VIDEO").as_deref() != Ok("1");
    *stats
        .encoder
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = "CPU (openh264)".into();
    while let Some(planes) = mailbox.take() {
        // Links still busy with what is already on its way: leave this
        // picture out (a keyframe somebody is waiting for goes anyway).
        if hold.load(Ordering::Relaxed) && !keyframe.load(Ordering::Relaxed) {
            stats.held.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let (w, h) = (planes.width, planes.height);
        let bps = (q.bitrate as u64 * rate as u64 / 1000) as u32;
        let now = Instant::now();
        // The picture size for this bitrate: down at once, back up only
        // once the bitrate has allowed it for a while.
        let want = step_for_rate(rate, &heights);
        let current = rate_step.load(Ordering::Relaxed);
        if want != size_wish.0 {
            size_wish = (want, now);
        }
        if want > current || (want < current && now - size_wish.1 >= SIZE_UP_AFTER) {
            rate_step.store(want, Ordering::Relaxed);
        }
        // An encoder that takes the bitrate and ignores it (some graphics
        // card drivers do) would keep the stream too big for the link: hand
        // over to the CPU encoder, which follows it, until the link is back
        // to full speed.
        #[cfg(windows)]
        if gpu.is_some() {
            let over = rate < 950 && output.bps(now).is_some_and(|m| m > bps as f64 * OVERSHOOT);
            if !over {
                over_since = None;
            } else if now - *over_since.get_or_insert(now) >= OVERSHOOT_FOR {
                tracing::info!("the graphics card's encoder ignores the bitrate; using the CPU");
                gpu = None;
                card_set_aside = true;
                over_since = None;
                stats.on_gpu.store(false, Ordering::Relaxed);
                *stats
                    .encoder
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) =
                    "CPU (openh264; the card's encoder ignored the bitrate)".into();
                keyframe.store(true, Ordering::Relaxed);
                encoder = new_encoder(q).unwrap_or(encoder);
                sliced = false;
                applied_rate = 0;
                output.clear();
            }
        } else if card_set_aside {
            if rate < 1000 {
                full_since = None;
            } else if now - *full_since.get_or_insert(now) >= CARD_AGAIN_AFTER {
                // Back to full speed: the card can have it again.
                card_set_aside = false;
                full_since = None;
                size = (0, 0);
            }
        }
        if (w, h) != size {
            size = (w, h);
            output.clear();
            keyframe.store(true, Ordering::Relaxed);
            sliced = false;
            // A new encoder starts at the current rate.
            encoder = match new_encoder(q) {
                Ok(e) => e,
                Err(_) => encoder,
            };
            applied_rate = 0;
            #[cfg(windows)]
            if gpu_ok && !card_set_aside {
                gpu = None;
                match hw::HwEncoder::new(w, h, q.fps, bps) {
                    Ok(e) => {
                        tracing::info!("encoding on {}", e.name());
                        *stats
                            .encoder
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            e.name().to_string();
                        stats.on_gpu.store(true, Ordering::Relaxed);
                        gpu = Some(e);
                    }
                    Err(e) => {
                        tracing::info!("no graphics card encoder, using the CPU: {e}");
                        stats.on_gpu.store(false, Ordering::Relaxed);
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
        let started = Instant::now();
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
                    stats.on_gpu.store(false, Ordering::Relaxed);
                    *stats
                        .encoder
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        format!("CPU (openh264; card failed: {e})");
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
        ema(&stats.encode_us, started.elapsed().as_micros() as u64);
        if done.is_empty() {
            // Dropped by rate control or still in the encoder; a keyframe
            // someone needs is still owed.
            keyframe.fetch_or(forced, Ordering::Relaxed);
            continue;
        }
        for (data, key) in done {
            stats.encoded.fetch_add(1, Ordering::Relaxed);
            output.add(Instant::now(), data.len());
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
    fn a_stream_name_never_shows_a_path() {
        assert_eq!(app_name(r"C:\Users\tim\game\Doom.exe"), "Doom");
        assert_eq!(app_name("Google Chrome"), "Google Chrome");
        assert_eq!(app_name("Żółw"), "Żółw");
        assert_eq!(app_name(""), "");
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

    /// Which graphics card encoder a share picks, and how long it takes per
    /// 1080p frame including the wait for its output. Run with
    /// `cargo test --release -p zc-video gpu_timings -- --ignored --nocapture`.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn gpu_timings() {
        let (w, h) = (1920u32, 1080u32);
        for (q, label) in [
            (Quality::FULL_HD_30, "1080p30"),
            (Quality::FULL_HD_60, "1080p60"),
        ] {
            let mut enc = hw::HwEncoder::new(w, h, q.fps, q.bitrate).unwrap();
            let mut times = vec![];
            let mut out = 0usize;
            let mut dec = VideoDecoder::new().unwrap();
            let mut dtimes = vec![];
            for f in 0..180u32 {
                let raw: Vec<u8> = (0..h)
                    .flat_map(|y| {
                        (0..w).flat_map(move |x| {
                            let v = if (x / 64 + y / 64 + f) % 7 == 0 {
                                230
                            } else {
                                ((x ^ y) & 0x3f) as u8 + 20
                            };
                            [v, v / 2, 255 - v, 255]
                        })
                    })
                    .collect();
                let planes = to_planes(&raw, w, h, w, h, true);
                let t = Instant::now();
                let frames = enc.encode(&planes.yuv, f == 0).unwrap();
                times.push(t.elapsed().as_secs_f64() * 1000.0);
                out += frames.len();
                for fr in frames {
                    let t = Instant::now();
                    let _ = dec.decode(&fr.data);
                    dtimes.push(t.elapsed().as_secs_f64() * 1000.0);
                }
            }
            dtimes.sort_by(f64::total_cmp);
            let d = dtimes.len();
            println!(
                "{label} viewer decode + RGBA: p50 {:.1} ms, p95 {:.1} ms, max {:.1} ms",
                dtimes[d / 2],
                dtimes[d * 95 / 100],
                dtimes[d - 1]
            );
            times.sort_by(f64::total_cmp);
            println!(
                "{label} on {}: p50 {:.1} ms, p95 {:.1} ms, max {:.1} ms, {out} of 180 frames out",
                enc.name(),
                times[90],
                times[171],
                times[179]
            );
        }
    }

    #[test]
    fn size_follows_bitrate() {
        let h = steps(1080);
        assert_eq!(step_for_rate(1000, &h), 0);
        assert_eq!(step_for_rate(700, &h), 0);
        assert_eq!(h[step_for_rate(600, &h)], 900);
        assert_eq!(h[step_for_rate(400, &h)], 720);
        assert_eq!(h[step_for_rate(150, &h)], 540);
        assert_eq!(step_for_rate(150, &steps(540)), 0);
    }

    /// Shares the main screen for a few seconds at each quality and prints
    /// what the pipeline managed. Needs something moving on screen. Run with
    /// `cargo test --release -p zc-video screen_share_rate -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn screen_share_rate() {
        // ZC_FPS_WINDOW names a window to share instead of the screen.
        let source = std::env::var("ZC_FPS_WINDOW")
            .ok()
            .and_then(|t| sources().into_iter().find(|s| s.title == t))
            .map_or(Source::MainScreen, |s| s.source);
        for q in [Quality::FULL_HD_30, Quality::FULL_HD_60] {
            let sent = Arc::new(AtomicU64::new(0));
            let s2 = sent.clone();
            let share = Share::start(
                source,
                q,
                move |_| {
                    s2.fetch_add(1, Ordering::Relaxed);
                    FrameReply {
                        keyframe: false,
                        rate: 1000,
                    }
                },
                |why| panic!("capture ended: {why}"),
            )
            .unwrap();
            std::thread::sleep(Duration::from_secs(2));
            let st = share.stats();
            let (c0, e0, s0) = (
                st.captured.load(Ordering::Relaxed),
                st.encoded.load(Ordering::Relaxed),
                sent.load(Ordering::Relaxed),
            );
            std::thread::sleep(Duration::from_secs(6));
            let per = |a: u64, b: u64| (a - b) as f64 / 6.0;
            println!(
                "{}: captured {:.1}/s, encoded {:.1}/s, sent {:.1}/s, {}p, scale {:.1} ms, encode {:.1} ms on {}, unchanged {}, too late {}",
                q.label(),
                per(st.captured.load(Ordering::Relaxed), c0),
                per(st.encoded.load(Ordering::Relaxed), e0),
                per(sent.load(Ordering::Relaxed), s0),
                st.height.load(Ordering::Relaxed),
                st.convert_us.load(Ordering::Relaxed) as f64 / 1000.0,
                st.encode_us.load(Ordering::Relaxed) as f64 / 1000.0,
                st.encoder
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
                st.unchanged.load(Ordering::Relaxed),
                st.dropped.load(Ordering::Relaxed),
            );
        }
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
        let mut clock = Clock::new(60);
        let t = Instant::now();
        let mut frames = 0;
        let mut size = (0, 0);
        while t.elapsed() < Duration::from_secs(3) {
            let grabbed = g.next(&clock);
            clock.advance();
            if let Grab::Frame(r) = grabbed {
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
                let mut s = s2.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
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
        *stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = (0, 0, 0);
        let cpu0 = process_cpu();
        std::thread::sleep(Duration::from_secs(5));
        println!(
            "CPU while sharing: {:.0}% of one core",
            (process_cpu() - cpu0).as_secs_f64() / 5.0 * 100.0
        );
        let (n, bytes, keys) = *stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(share);
        // Capture alone, no encoding: what the window itself delivers.
        let mut g = Grabber::open(window.source, 60).unwrap();
        let mut clock = Clock::new(60);
        let t = Instant::now();
        let (mut got, mut work) = (0, Duration::ZERO);
        while t.elapsed() < Duration::from_secs(3) {
            let grabbed = g.next(&clock);
            clock.advance();
            if let Grab::Frame(raw) = grabbed {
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

/// Looks for crashes in the codecs, which are not Rust. Run one at a time
/// with `cargo test --release -p zc-video crash_hunt -- --ignored`;
/// ZC_HUNT_SECS sets how long.
#[cfg(test)]
mod crash_hunt {
    use super::*;

    fn secs() -> Duration {
        let s = std::env::var("ZC_HUNT_SECS").map_or(15, |s| s.parse().unwrap());
        Duration::from_secs(s)
    }

    fn rng(seed: u64) -> impl FnMut(usize) -> usize {
        let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        move |n| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s % n as u64) as usize
        }
    }

    const SIZES: [(u32, u32); 6] = [
        (320, 240),
        (1280, 720),
        (642, 362),
        (1920, 1080),
        (1080, 1918),
        (98, 50),
    ];

    fn picture(w: u32, h: u32, f: u32) -> Planes {
        let raw: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let (x, y) = (i % w, i / w);
                let v = ((x / 16 + y / 16 + f) % 7 * 30) as u8;
                [v, v / 2, 255 - v, 255]
            })
            .collect();
        to_planes(&raw, w, h, w, h, true)
    }

    /// Streams change size, lose frames and arrive damaged.
    #[test]
    #[ignore]
    fn decoder_takes_anything() {
        let clips: Vec<Vec<Vec<u8>>> = SIZES
            .iter()
            .map(|&(w, h)| {
                let mut enc = new_encoder(Quality::HD_30).unwrap();
                (0..24)
                    .map(|f| {
                        if f % 8 == 0 {
                            enc.force_intra_frame();
                        }
                        enc.encode(&picture(w, h, f).yuv).unwrap().to_vec()
                    })
                    .collect()
            })
            .collect();
        let until = Instant::now() + secs();
        std::thread::scope(|s| {
            for n in 0..4u64 {
                let clips = &clips;
                s.spawn(move || {
                    let mut r = rng(n + 1);
                    let (mut frames, mut shown) = (0u32, 0u32);
                    while Instant::now() < until {
                        let mut dec = VideoDecoder::new().unwrap();
                        for _ in 0..r(300) {
                            let clip = &clips[r(clips.len())];
                            let from = r(clip.len());
                            for f in &clip[from..(from + 1 + r(6)).min(clip.len())] {
                                let mut f = f.clone();
                                // Thread 0 only loses frames, as the network does.
                                match (n, r(5)) {
                                    (0, _) => {}
                                    (_, 0) if !f.is_empty() => f.truncate(r(f.len()) + 1),
                                    (_, 1) if !f.is_empty() => {
                                        for _ in 0..1 + r(8) {
                                            let at = r(f.len());
                                            f[at] ^= 1 << r(8);
                                        }
                                    }
                                    (_, 2) => f.clear(),
                                    _ => {}
                                }
                                frames += 1;
                                shown += matches!(dec.decode(&f), Ok(Some(_))) as u32;
                            }
                        }
                    }
                    println!("decoder {n}: {frames} frames, {shown} shown");
                });
            }
        });
    }

    /// Shares that start, change size and stop, two at a time.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn gpu_encoders_come_and_go() {
        let until = Instant::now() + secs();
        std::thread::scope(|s| {
            for n in 0..2u64 {
                s.spawn(move || {
                    let mut r = rng(n + 1);
                    let (mut made, mut failed) = (0u32, 0u32);
                    while Instant::now() < until {
                        let (w, h) = SIZES[r(SIZES.len())];
                        match hw::HwEncoder::new(w, h, 60, 4_000_000) {
                            Ok(mut e) => {
                                made += 1;
                                for f in 0..r(12) as u32 {
                                    if r(4) == 0 {
                                        e.set_bitrate(500_000 + r(9_000_000) as u32);
                                    }
                                    if let Err(e) = e.encode(&picture(w, h, f).yuv, r(3) == 0) {
                                        println!("{w}x{h}: {e}");
                                        break;
                                    }
                                }
                            }
                            Err(e) => {
                                failed += 1;
                                if failed == 1 {
                                    println!("{w}x{h}: {e}");
                                }
                            }
                        }
                    }
                    println!("encoder {n}: {made} made, {failed} refused");
                });
            }
        });
    }
}
