//! H.264 on the graphics card through Windows Media Foundation (NVENC, AMD
//! AMF or Intel Quick Sync, whichever the system offers first). Encoding
//! a 1080p frame takes the GPU a millisecond or two, against 15–20 ms of
//! CPU in openh264, and leaves the CPU to the game being shared. Anything
//! that goes wrong here falls back to openh264 (see `capture_loop`).
//!
//! Hardware encoders are asynchronous transforms: they say when they want
//! input and when output is ready through events, which we poll so a
//! misbehaving driver can never hang the capture thread.

use std::mem::ManuallyDrop;
use std::sync::Once;
use std::time::{Duration, Instant};

use openh264::formats::YUVSource;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::Variant::VARIANT;
use windows::core::Interface;

/// How long to wait for the encoder before giving up on it.
const STALL: Duration = Duration::from_millis(500);
/// How long to wait for a frame's output after handing it over, before
/// returning and collecting it with the next frame.
const OUTPUT_WAIT: Duration = Duration::from_millis(40);

/// Constrained Baseline: what every decoder handles, openh264's included.
const PROFILE: u32 = 66;

pub struct HwEncoder {
    mft: IMFTransform,
    events: IMFMediaEventGenerator,
    codec: Option<ICodecAPI>,
    name: String,
    width: u32,
    height: u32,
    fps: u32,
    frame: i64,
    /// Inputs the encoder has asked for and not yet received.
    wanted: u32,
}

// The transform is free-threaded (MTA) and only used from the capture
// thread that made it.
unsafe impl Send for HwEncoder {}

fn err(what: &str, e: windows::core::Error) -> String {
    format!("{what}: {e}")
}

/// One encoded frame: H.264 Annex B, and whether it starts a new picture
/// a viewer can join at.
pub struct HwFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
}

impl HwEncoder {
    pub fn new(width: u32, height: u32, fps: u32, bitrate: u32) -> Result<Self, String> {
        static START: Once = Once::new();
        // SAFETY: plain COM and Media Foundation start-up; both are
        // reference counted and safe to repeat on any thread.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            START.call_once(|| {
                let _ = MFStartup(MF_VERSION, MFSTARTUP_LITE);
            });
        }
        // Laptops often list the integrated GPU's encoder first; some
        // encoders only take pictures already on their own GPU. Use the
        // first one that accepts ours.
        let mut tried = vec![];
        for (activate, name) in hardware_encoders()? {
            // SAFETY: COM call on a live activator.
            let made = unsafe { activate.ActivateObject::<IMFTransform>() }
                .map_err(|e| err("start", e))
                .and_then(|mft| Self::configure(mft, name.clone(), width, height, fps, bitrate));
            match made {
                Ok(e) => return Ok(e),
                Err(e) => tried.push(format!("{name}: {e}")),
            }
        }
        Err(if tried.is_empty() {
            "no hardware H.264 encoder".into()
        } else {
            tried.join("; ")
        })
    }

    fn configure(
        mft: IMFTransform,
        name: String,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
    ) -> Result<Self, String> {
        // SAFETY: COM calls on a live transform, with arguments that
        // outlive each call.
        unsafe {
            let attrs = mft.GetAttributes().map_err(|e| err("attributes", e))?;
            attrs
                .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                .map_err(|e| err("unlock", e))?;
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            let events: IMFMediaEventGenerator = mft.cast().map_err(|e| err("events", e))?;
            let codec: Option<ICodecAPI> = mft.cast().ok();
            if let Some(c) = &codec {
                // Best effort: drivers differ in what they accept.
                let _ = c.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
                let mode = std::env::var("ZC_RC_MODE")
                    .ok()
                    .and_then(|v| v.parse::<u32>().ok())
                    .unwrap_or(eAVEncCommonRateControlMode_LowDelayVBR.0 as u32);
                let _ = c.SetValue(&CODECAPI_AVEncCommonRateControlMode, &VARIANT::from(mode));
                let _ = c.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bitrate));
                if let Ok(v) = std::env::var("ZC_RC_MAX").map(|v| v.parse::<f64>().unwrap_or(1.0)) {
                    let _ = c.SetValue(
                        &CODECAPI_AVEncCommonMaxBitRate,
                        &VARIANT::from((bitrate as f64 * v) as u32),
                    );
                }
                if let Ok(v) = std::env::var("ZC_RC_BUF").map(|v| v.parse::<f64>().unwrap_or(1.0)) {
                    let _ = c.SetValue(
                        &CODECAPI_AVEncCommonBufferSize,
                        &VARIANT::from((bitrate as f64 * v) as u32),
                    );
                }
                if let Ok(v) = std::env::var("ZC_RC_MAXQP").map(|v| v.parse::<u32>().unwrap_or(51)) {
                    let _ = c.SetValue(&CODECAPI_AVEncVideoMaxQP, &VARIANT::from(v));
                }
                let _ = c.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(fps * 10));
                let _ = c.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32));
            }

            let size = ((width as u64) << 32) | height as u64;
            let rate = ((fps as u64) << 32) | 1;
            let out = MFCreateMediaType().map_err(|e| err("type", e))?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok();
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).ok();
            out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate).ok();
            out.SetUINT64(&MF_MT_FRAME_SIZE, size).ok();
            out.SetUINT64(&MF_MT_FRAME_RATE, rate).ok();
            out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1).ok();
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .ok();
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, PROFILE).ok();
            mft.SetOutputType(0, &out, 0)
                .map_err(|e| err("output type", e))?;

            let input = MFCreateMediaType().map_err(|e| err("type", e))?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ok();
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).ok();
            input.SetUINT64(&MF_MT_FRAME_SIZE, size).ok();
            input.SetUINT64(&MF_MT_FRAME_RATE, rate).ok();
            input
                .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1)
                .ok();
            input
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .ok();
            mft.SetInputType(0, &input, 0)
                .map_err(|e| err("input type", e))?;

            mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)
                .map_err(|e| err("flush", e))?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(|e| err("begin", e))?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(|e| err("start", e))?;
            Ok(Self {
                mft,
                events,
                codec,
                name,
                width,
                height,
                fps: fps.max(1),
                frame: 0,
                wanted: 0,
            })
        }
    }

    /// The encoder's own name, such as "NVIDIA H.264 Encoder MFT".
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Temporary: what the encoder says to a bitrate change.
    pub fn probe_bitrate(&mut self, bps: u32) -> String {
        let Some(c) = &self.codec else {
            return "no codec api".into();
        };
        let mut out = String::new();
        // SAFETY: COM calls on a live interface.
        unsafe {
            let r = c.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bps));
            out += &format!("set mean {bps}: {r:?}; ");
            if std::env::var("ZC_RC_MAX").is_ok() {
                let m = std::env::var("ZC_RC_MAX").unwrap().parse::<f64>().unwrap_or(1.0);
                let r = c.SetValue(&CODECAPI_AVEncCommonMaxBitRate, &VARIANT::from((bps as f64 * m) as u32));
                out += &format!("set max: {r:?}; ");
            }
            match c.GetValue(&CODECAPI_AVEncCommonMeanBitRate) {
                Ok(v) => out += &format!("mean now {:?}; ", u32::try_from(&v)),
                Err(e) => out += &format!("get mean: {e}; "),
            }
            match c.GetValue(&CODECAPI_AVEncCommonRateControlMode) {
                Ok(v) => out += &format!("mode {:?}; ", u32::try_from(&v)),
                Err(e) => out += &format!("get mode: {e}; "),
            }
            match c.GetValue(&CODECAPI_AVEncCommonMaxBitRate) {
                Ok(v) => out += &format!("max {:?}; ", u32::try_from(&v)),
                Err(e) => out += &format!("get max: {e}; "),
            }
            match c.GetValue(&CODECAPI_AVEncCommonBufferSize) {
                Ok(v) => out += &format!("buffer {:?}; ", u32::try_from(&v)),
                Err(e) => out += &format!("get buffer: {e}; "),
            }
        }
        out
    }

    pub fn set_bitrate(&mut self, bps: u32) {
        if let Some(c) = &self.codec {
            // SAFETY: COM call on a live interface.
            let _ = unsafe { c.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bps)) };
        }
    }

    /// Hands over one 4:2:0 picture and returns whatever the encoder has
    /// finished so far (usually that picture; with some drivers the one
    /// before).
    pub fn encode(&mut self, yuv: &impl YUVSource, keyframe: bool) -> Result<Vec<HwFrame>, String> {
        let mut out = vec![];
        let start = Instant::now();
        self.pump(&mut out)?;
        while self.wanted == 0 {
            if start.elapsed() > STALL {
                return Err("the hardware encoder stopped asking for frames".into());
            }
            std::thread::sleep(Duration::from_micros(500));
            self.pump(&mut out)?;
        }
        // SAFETY: COM calls on live objects; the buffer is locked while we
        // write into it and sized for exactly one NV12 picture.
        unsafe {
            if keyframe && let Some(c) = &self.codec {
                let _ = c.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
            }
            let (w, h) = (self.width as usize, self.height as usize);
            let len = w * h * 3 / 2;
            let buffer = MFCreateMemoryBuffer(len as u32).map_err(|e| err("buffer", e))?;
            let mut ptr = std::ptr::null_mut();
            buffer
                .Lock(&mut ptr, None, None)
                .map_err(|e| err("lock", e))?;
            let dst = std::slice::from_raw_parts_mut(ptr, len);
            write_nv12(yuv, w, h, dst);
            buffer.Unlock().ok();
            buffer.SetCurrentLength(len as u32).ok();
            let sample = MFCreateSample().map_err(|e| err("sample", e))?;
            sample
                .AddBuffer(&buffer)
                .map_err(|e| err("add buffer", e))?;
            let tick = 10_000_000 / self.fps as i64;
            sample.SetSampleTime(self.frame * tick).ok();
            sample.SetSampleDuration(tick).ok();
            self.frame += 1;
            self.mft
                .ProcessInput(0, &sample, 0)
                .map_err(|e| err("encode", e))?;
            self.wanted -= 1;
        }
        // Wait briefly for this picture, so it goes out now rather than
        // with the next one.
        let had = out.len();
        let start = Instant::now();
        while out.len() == had && start.elapsed() < OUTPUT_WAIT {
            if !self.pump(&mut out)? {
                std::thread::sleep(Duration::from_micros(250));
            }
        }
        Ok(out)
    }

    /// Handles waiting events without blocking. Returns whether any came.
    fn pump(&mut self, out: &mut Vec<HwFrame>) -> Result<bool, String> {
        let mut any = false;
        loop {
            // SAFETY: COM call on a live interface.
            let event = match unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(e) => e,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(any),
                Err(e) => return Err(err("events", e)),
            };
            any = true;
            // SAFETY: as above.
            let kind = unsafe { event.GetType() }.map_err(|e| err("event", e))?;
            if kind == METransformNeedInput.0 as u32 {
                self.wanted += 1;
            } else if kind == METransformHaveOutput.0 as u32
                && let Some(f) = self.take_output()?
            {
                out.push(f);
            }
        }
    }

    fn take_output(&mut self) -> Result<Option<HwFrame>, String> {
        // SAFETY: the encoder provides its own samples; we take ownership
        // of what it puts in the buffer and release it once read.
        unsafe {
            let mut bufs = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(None),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0;
            let r = self.mft.ProcessOutput(0, &mut bufs, &mut status);
            let sample = ManuallyDrop::take(&mut bufs[0].pSample);
            drop(ManuallyDrop::take(&mut bufs[0].pEvents));
            match r {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // The driver settled its output format; accept it.
                    let t = self
                        .mft
                        .GetOutputAvailableType(0, 0)
                        .map_err(|e| err("new output type", e))?;
                    self.mft
                        .SetOutputType(0, &t, 0)
                        .map_err(|e| err("new output type", e))?;
                    return Ok(None);
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(e) => return Err(err("output", e)),
            }
            let Some(sample) = sample else {
                return Ok(None);
            };
            let buffer = sample
                .ConvertToContiguousBuffer()
                .map_err(|e| err("output buffer", e))?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0u32;
            buffer
                .Lock(&mut ptr, None, Some(&mut len))
                .map_err(|e| err("lock", e))?;
            let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
            buffer.Unlock().ok();
            if data.is_empty() {
                return Ok(None);
            }
            let keyframe = has_idr(&data);
            Ok(Some(HwFrame { data, keyframe }))
        }
    }
}

impl Drop for HwEncoder {
    fn drop(&mut self) {
        // SAFETY: COM calls on a live transform.
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            // Async transforms implement IMFShutdown; releasing them
            // without it can leak driver resources.
            if let Ok(s) = self.mft.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
        }
    }
}

/// Hardware H.264 encoders, in the order Windows prefers them.
fn hardware_encoders() -> Result<Vec<(IMFActivate, String)>, String> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: MFTEnumEx fills a CoTaskMem array of `count` activators,
    // which we take (moving each out) and free.
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &mut list,
            &mut count,
        )
        .map_err(|e| err("listing encoders", e))?;
        let all: Vec<Option<IMFActivate>> = (0..count as usize)
            .map(|i| std::ptr::read(list.add(i)))
            .collect();
        if !list.is_null() {
            CoTaskMemFree(Some(list.cast()));
        }
        Ok(all
            .into_iter()
            .flatten()
            .map(|a| {
                let name = friendly_name(&a);
                (a, name)
            })
            .collect())
    }
}

fn friendly_name(a: &IMFActivate) -> String {
    let mut s = windows::core::PWSTR::null();
    let mut n = 0;
    // SAFETY: the string is allocated by Media Foundation and freed here.
    unsafe {
        if a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut s, &mut n)
            .is_err()
        {
            return "hardware encoder".into();
        }
        let name = s.to_string().unwrap_or_default();
        CoTaskMemFree(Some(s.0 as _));
        name
    }
}

/// I420 planes to NV12 (one luma plane, then interleaved U and V).
fn write_nv12(yuv: &impl YUVSource, w: usize, h: usize, dst: &mut [u8]) {
    let (ys, us, vs) = yuv.strides();
    let (y, u, v) = (yuv.y(), yuv.u(), yuv.v());
    let (luma, chroma) = dst.split_at_mut(w * h);
    for (row, out) in luma.chunks_exact_mut(w).enumerate() {
        out.copy_from_slice(&y[row * ys..row * ys + w]);
    }
    for (row, out) in chroma.chunks_exact_mut(w).enumerate() {
        let (ur, vr) = (
            &u[row * us..row * us + w / 2],
            &v[row * vs..row * vs + w / 2],
        );
        for ((pair, &a), &b) in out.as_chunks_mut::<2>().0.iter_mut().zip(ur).zip(vr) {
            *pair = [a, b];
        }
    }
}

/// Whether an Annex B stream holds an IDR slice (NAL type 5).
pub fn has_idr(data: &[u8]) -> bool {
    data.windows(4)
        .any(|w| w[..3] == [0, 0, 1] && w[3] & 0x1f == 5)
}
