//! Screen sharing (DESIGN §9): capture a screen or one window, encode H.264,
//! and decode it on the viewer's side.
//!
//! This first version encodes in software with OpenH264, compiled from
//! source. GPU encoders (NVENC/AMF/QSV/VAAPI), AV1 and simulcast come later.
//! Building OpenH264 ourselves means Cisco's H.264 patent licence (which only
//! covers their binaries) does not apply; fine for a non-commercial
//! prototype, to revisit before any wider release.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use openh264::OpenH264API;
use openh264::decoder::Decoder;
use openh264::encoder::{
    BitRate, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, RateControlMode,
    UsageType,
};
use openh264::formats::{RgbaSliceU8, YUVBuffer, YUVSource};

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
        bitrate: 4_500_000,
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
    /// capture thread and returns `true` to make the next frame a keyframe
    /// (a viewer fell behind). `on_end` runs if capture stops by itself, for
    /// example because the shared window was closed.
    pub fn start(
        source: Source,
        quality: Quality,
        on_frame: impl FnMut(EncodedFrame) -> bool + Send + 'static,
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
    Window(wgc_window::WindowCapture),
    #[cfg(not(windows))]
    Window(xcap::Window),
}

impl Grabber {
    fn open(source: Source, fps: u32) -> Result<Self> {
        let monitor = match source {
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
            Grabber::Window(w) => {
                std::thread::sleep(wait);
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
            Grabber::Window(w) => {
                std::thread::sleep(wait);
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
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().min(4) as u16)
        .unwrap_or(2);
    let config = EncoderConfig::new()
        .bitrate(BitRate::from_bps(q.bitrate))
        .max_frame_rate(FrameRate::from_hz(q.fps as f32))
        .usage_type(UsageType::ScreenContentRealTime)
        .rate_control_mode(RateControlMode::Bitrate)
        .skip_frames(true)
        .intra_frame_period(IntraFramePeriod::from_num_frames(q.fps * 10))
        .num_threads(threads);
    Encoder::with_api_config(OpenH264API::from_source(), config).map_err(codec)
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

/// Nearest-neighbour scaling to RGBA, from RGBA or (with `bgra`) BGRA.
fn scale_to_rgba(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32, bgra: bool) -> Vec<u8> {
    if (sw, sh) == (dw, dh) && !bgra {
        return src.to_vec();
    }
    let xs: Vec<usize> = (0..dw)
        .map(|x| ((x as u64 * sw as u64 / dw as u64) as usize) * 4)
        .collect();
    let mut out = Vec::with_capacity((dw * dh * 4) as usize);
    for y in 0..dh {
        let row = (y as u64 * sh as u64 / dh as u64) as usize * sw as usize * 4;
        for &x in &xs {
            let p = &src[row + x..row + x + 4];
            if bgra {
                out.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
            } else {
                out.extend_from_slice(p);
            }
        }
    }
    out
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
    mut on_frame: impl FnMut(EncodedFrame) -> bool,
    on_end: impl FnOnce(String),
) {
    let Job {
        source,
        quality: q,
        stop,
        keyframe,
        preview,
    } = job;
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
    let mut yuv = YUVBuffer::new(2, 2);
    // The last captured picture, scaled: re-encoded as a keyframe when a
    // viewer joins while nothing on screen is changing.
    let mut last: Option<(u32, u32, Vec<u8>)> = None;
    let mut last_preview = Instant::now() - PREVIEW_INTERVAL;
    let mut ended = None;
    while !stop.load(Ordering::Relaxed) {
        match grabber.next(interval) {
            Grab::Frame(raw) => {
                if raw.data.is_empty() || raw.width < 16 || raw.height < 16 {
                    continue;
                }
                let (w, h) = target_size(raw.width, raw.height, q.max_height);
                let px = scale_to_rgba(&raw.data, raw.width, raw.height, w, h, raw.bgra);
                last = Some((w, h, px));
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
        let Some((w, h, px)) = &last else { continue };
        let (w, h) = (*w, *h);
        if preview.wanted() && last_preview.elapsed() >= PREVIEW_INTERVAL {
            last_preview = Instant::now();
            let (pw, ph) = target_size(w, h, PREVIEW_HEIGHT);
            preview.put(Image {
                width: pw as usize,
                height: ph as usize,
                rgba: scale_rgba(px, w, h, pw, ph),
            });
        }
        if (w, h) != size {
            size = (w, h);
            yuv = YUVBuffer::new(w as usize, h as usize);
            keyframe.store(true, Ordering::Relaxed);
        }
        yuv.read_rgba8(RgbaSliceU8::new(px, (w as usize, h as usize)));
        let forced = keyframe.swap(false, Ordering::Relaxed);
        if forced {
            encoder.force_intra_frame();
        }
        let encoded = match encoder.encode(&yuv) {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!("encode failed: {e}");
                keyframe.fetch_or(forced, Ordering::Relaxed);
                continue;
            }
        };
        let kind = encoded.frame_type();
        let data = encoded.to_vec();
        if matches!(kind, FrameType::Skip | FrameType::Invalid) || data.is_empty() {
            // The rate control dropped it; a keyframe someone needs is still owed.
            keyframe.fetch_or(forced, Ordering::Relaxed);
            continue;
        }
        if on_frame(EncodedFrame {
            data,
            keyframe: matches!(kind, FrameType::IDR | FrameType::I),
            width: w,
            height: h,
        }) {
            keyframe.store(true, Ordering::Relaxed);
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
                false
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
}
