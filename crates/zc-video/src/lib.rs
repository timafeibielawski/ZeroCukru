//! Screen sharing (DESIGN §9): capture the screen, encode H.264, and decode
//! it on the viewer's side.
//!
//! This first version encodes in software with OpenH264, compiled from
//! source. GPU encoders (NVENC/AMF/QSV/VAAPI), AV1 and simulcast come later.
//! Building OpenH264 ourselves means Cisco's H.264 patent licence (which only
//! covers their binaries) does not apply; fine for a non-commercial
//! prototype, to revisit before any wider release.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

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
    thread: Option<JoinHandle<()>>,
}

impl Share {
    /// Starts capturing the primary monitor; `on_frame` gets every encoded
    /// frame on the capture thread and returns `true` to make the next frame
    /// a keyframe (a viewer fell behind).
    pub fn start(
        quality: Quality,
        on_frame: impl FnMut(EncodedFrame) -> bool + Send + 'static,
    ) -> Result<Share> {
        let stop = Arc::new(AtomicBool::new(false));
        let keyframe = Arc::new(AtomicBool::new(true));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let thread = {
            let stop = stop.clone();
            let keyframe = keyframe.clone();
            std::thread::Builder::new()
                .name("zc-screen".into())
                .spawn(move || capture_loop(quality, stop, keyframe, ready_tx, on_frame))
                .map_err(|e| Error::Capture(e.to_string()))?
        };
        ready_rx
            .recv()
            .map_err(|_| Error::Capture("capture thread died".into()))??;
        Ok(Share {
            stop,
            keyframe,
            thread: Some(thread),
        })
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

fn open_recorder(fps: u32) -> Result<(xcap::VideoRecorder, xcap::FrameReceiver)> {
    let monitors = xcap::Monitor::all().map_err(cap)?;
    let monitor = monitors
        .iter()
        .find(|m| m.is_primary().unwrap_or(false))
        .or(monitors.first())
        .ok_or_else(|| cap("no monitor found"))?;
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
    r.map_err(cap)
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
    if (sw, sh) == (dw, dh) {
        return src.to_vec();
    }
    let xs: Vec<usize> = (0..dw)
        .map(|x| ((x as u64 * sw as u64 / dw as u64) as usize) * 4)
        .collect();
    let mut out = Vec::with_capacity((dw * dh * 4) as usize);
    for y in 0..dh {
        let row = (y as u64 * sh as u64 / dh as u64) as usize * sw as usize * 4;
        for &x in &xs {
            out.extend_from_slice(&src[row + x..row + x + 4]);
        }
    }
    out
}

fn capture_loop(
    q: Quality,
    stop: Arc<AtomicBool>,
    keyframe: Arc<AtomicBool>,
    ready: std::sync::mpsc::Sender<Result<()>>,
    mut on_frame: impl FnMut(EncodedFrame) -> bool,
) {
    let (recorder, frames) = match open_recorder(q.fps).and_then(|r| {
        r.0.start().map_err(cap)?;
        Ok(r)
    }) {
        Ok(r) => r,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let mut encoder = match new_encoder(q) {
        Ok(e) => e,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let _ = ready.send(Ok(()));
    let mut size = (0, 0);
    let mut yuv = YUVBuffer::new(2, 2);
    while !stop.load(Ordering::Relaxed) {
        let frame = match frames.recv_timeout(Duration::from_millis(200)) {
            Ok(f) => f,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => break,
        };
        if frame.raw.is_empty() || frame.width < 16 || frame.height < 16 {
            continue;
        }
        let (w, h) = target_size(frame.width, frame.height, q.max_height);
        if (w, h) != size {
            size = (w, h);
            yuv = YUVBuffer::new(w as usize, h as usize);
            keyframe.store(true, Ordering::Relaxed);
        }
        let rgba = scale_rgba(&frame.raw, frame.width, frame.height, w, h);
        yuv.read_rgba8(RgbaSliceU8::new(&rgba, (w as usize, h as usize)));
        if keyframe.swap(false, Ordering::Relaxed) {
            encoder.force_intra_frame();
        }
        let encoded = match encoder.encode(&yuv) {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!("encode failed: {e}");
                continue;
            }
        };
        let kind = encoded.frame_type();
        if matches!(kind, FrameType::Skip | FrameType::Invalid) {
            continue;
        }
        let data = encoded.to_vec();
        if data.is_empty() {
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
    let _ = recorder.stop();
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
