//! Webcam capture through the Media Foundation source reader, which also
//! decodes MJPEG and converts the camera's own pixel format to RGB32.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, Once};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::core::{Error, HRESULT, PWSTR};

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
/// How long dropping waits for the reader: a stalled driver must not hang
/// the app, but a healthy one should have released the camera on return.
const STOP_WAIT: Duration = Duration::from_secs(1);

/// Tightly packed BGRA pixels, top row first.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

#[derive(Default)]
struct Slot {
    /// The newest frame not yet taken, and why the camera stopped.
    state: Mutex<(Option<Frame>, Option<String>)>,
    cv: Condvar,
}

pub struct CameraCapture {
    slot: Arc<Slot>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl CameraCapture {
    /// `index` into [`names`].
    pub fn new(index: u32) -> Result<Self, String> {
        let slot = Arc::new(Slot::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = {
            let (slot, stop) = (slot.clone(), stop.clone());
            std::thread::Builder::new()
                .name("zc-camera".into())
                .spawn(move || run(index, &slot, &stop, ready_tx))
                .map_err(|e| e.to_string())?
        };
        ready_rx
            .recv()
            .map_err(|_| "camera thread died".to_string())??;
        Ok(Self {
            slot,
            stop,
            thread: Some(thread),
        })
    }

    /// The newest frame, waiting up to `timeout` for one. An error means the
    /// camera has stopped for good.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Option<Frame>, String> {
        let state = self
            .slot
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (mut state, _) = self
            .slot
            .cv
            .wait_timeout_while(state, timeout, |s| s.0.is_none() && s.1.is_none())
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match (state.0.take(), &state.1) {
            (Some(f), _) => Ok(Some(f)),
            (None, Some(why)) => Err(why.clone()),
            (None, None) => Ok(None),
        }
    }
}

impl Drop for CameraCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let start = Instant::now();
            while !t.is_finished() && start.elapsed() < STOP_WAIT {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

fn start_up() {
    static START: Once = Once::new();
    // SAFETY: plain COM and Media Foundation start-up; both are reference
    // counted and safe to repeat.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        START.call_once(|| {
            let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
        });
    }
}

/// The cameras' names, in the order [`CameraCapture::new`] counts them.
pub fn names() -> Vec<String> {
    // Its own thread: the caller's (perhaps the window's) COM apartment is
    // not ours to choose.
    std::thread::spawn(|| {
        start_up();
        devices()
            .unwrap_or_default()
            .iter()
            .map(friendly_name)
            .collect()
    })
    .join()
    .unwrap_or_default()
}

fn devices() -> windows::core::Result<Vec<IMFActivate>> {
    // SAFETY: COM calls with arguments that outlive them. The array and each
    // reference in it are ours to release.
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.ok_or_else(Error::empty)?;
        attrs.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )?;
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0;
        MFEnumDeviceSources(&attrs, &mut list, &mut count)?;
        if list.is_null() {
            return Ok(Vec::new());
        }
        let out = (0..count as usize)
            .filter_map(|i| std::ptr::read(list.add(i)))
            .collect();
        CoTaskMemFree(Some(list as *const _));
        Ok(out)
    }
}

fn friendly_name(device: &IMFActivate) -> String {
    let mut name = PWSTR::null();
    let mut len = 0;
    // SAFETY: the string is allocated for us and freed once copied.
    unsafe {
        if device
            .GetAllocatedString(&MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, &mut name, &mut len)
            .is_err()
        {
            return "Camera".into();
        }
        let out = name.to_string().unwrap_or_else(|_| "Camera".into());
        CoTaskMemFree(Some(name.0 as *const _));
        out
    }
}

fn explain(e: Error) -> String {
    let code = e.code();
    // MF_E_HW_MFT_FAILED_START_STREAMING and
    // MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED: someone else has it.
    if code == HRESULT(0xC00D3704_u32 as i32) || code == MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED {
        "the camera is busy (another app may be using it)".into()
    } else if code == MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED {
        "camera stopped: it was unplugged or turned off".into()
    } else if code == E_ACCESSDENIED {
        "Windows is blocking the camera (Settings > Privacy & security > Camera)".into()
    } else {
        format!("camera stopped: {e}")
    }
}

fn run(index: u32, slot: &Slot, stop: &AtomicBool, ready: mpsc::Sender<Result<(), String>>) {
    start_up();
    let source = devices().map_err(explain).and_then(|list| {
        let device = list.get(index as usize).ok_or("that camera is gone")?;
        // SAFETY: COM call on a live activator.
        unsafe { device.ActivateObject::<IMFMediaSource>() }.map_err(explain)
    });
    let source = match source {
        Ok(s) => s,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    match open_reader(&source) {
        Ok(reader) => {
            let _ = ready.send(Ok(()));
            if let Err(why) = read(&reader, slot, stop) {
                slot.state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .1 = Some(why);
                slot.cv.notify_all();
            }
        }
        Err(e) => {
            let _ = ready.send(Err(explain(e)));
        }
    }
    // SAFETY: COM call on a live source; the reader is gone by now.
    let _ = unsafe { source.Shutdown() };
}

fn open_reader(source: &IMFMediaSource) -> windows::core::Result<IMFSourceReader> {
    // SAFETY: COM calls on live objects, with arguments that outlive them.
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.ok_or_else(Error::empty)?;
        attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromMediaSource(source, &attrs)?;

        let natives: Vec<IMFMediaType> = (0..)
            .map_while(|i| reader.GetNativeMediaType(STREAM, i).ok())
            .collect();
        let modes: Vec<(u32, u32, f64)> = natives
            .iter()
            .map(|t| {
                let size = t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                let rate = t.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
                let fps = (rate >> 32) as f64 / (rate as u32).max(1) as f64;
                ((size >> 32) as u32, size as u32, fps)
            })
            .collect();
        if let Some(t) = natives.get(best_mode(&modes)) {
            reader.SetCurrentMediaType(STREAM, None, t)?;
        }
        let rgb = MFCreateMediaType()?;
        rgb.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        rgb.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        reader.SetCurrentMediaType(STREAM, None, &rgb)?;
        Ok(reader)
    }
}

/// Of (width, height, fps) modes, the one to ask for: at most 720 tall,
/// smooth before large, then as large and fast as there is. The first mode
/// if all are bigger.
fn best_mode(modes: &[(u32, u32, f64)]) -> usize {
    modes
        .iter()
        .enumerate()
        .filter(|(_, m)| m.1 <= 720)
        .max_by_key(|&(_, &(w, h, fps))| {
            (
                fps >= 25.0,
                h,
                (fps * 100.0) as u64,
                u32::MAX - w.abs_diff(1280),
            )
        })
        .map_or(0, |(i, _)| i)
}

/// Width, height and row stride (negative: bottom row first) of what the
/// reader now delivers.
fn format(reader: &IMFSourceReader) -> windows::core::Result<(u32, u32, i32)> {
    // SAFETY: COM calls on live objects.
    unsafe {
        let t = reader.GetCurrentMediaType(STREAM)?;
        let size = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (width, height) = ((size >> 32) as u32, size as u32);
        let stride = match t.GetUINT32(&MF_MT_DEFAULT_STRIDE) {
            Ok(s) => s as i32,
            Err(_) => MFGetStrideForBitmapInfoHeader(MFVideoFormat_RGB32.data1, width)?,
        };
        Ok((width, height, stride))
    }
}

/// Reads until told to stop.
fn read(reader: &IMFSourceReader, slot: &Slot, stop: &AtomicBool) -> Result<(), String> {
    let (mut width, mut height, mut stride) = format(reader).map_err(explain)?;
    while !stop.load(Ordering::Relaxed) {
        let mut flags = 0;
        let mut sample = None;
        // SAFETY: the out pointers are live locals.
        unsafe { reader.ReadSample(STREAM, 0, None, Some(&mut flags), None, Some(&mut sample)) }
            .map_err(explain)?;
        let gone = MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0;
        if flags & gone as u32 != 0 {
            return Err("camera stopped".into());
        }
        if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
            (width, height, stride) = format(reader).map_err(explain)?;
        }
        let Some(sample) = sample else { continue };
        // SAFETY: the buffer stays locked, and so valid for `len` bytes,
        // while it is copied.
        let data = unsafe {
            let buffer = sample.ConvertToContiguousBuffer().map_err(explain)?;
            let mut at = std::ptr::null_mut();
            let mut len = 0;
            buffer
                .Lock(&mut at, None, Some(&mut len))
                .map_err(explain)?;
            let data = upright(
                std::slice::from_raw_parts(at, len as usize),
                width,
                height,
                stride,
            );
            let _ = buffer.Unlock();
            data
        };
        let data = data.ok_or("camera stopped: it sent a short picture")?;
        slot.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0 = Some(Frame {
            width,
            height,
            data,
        });
        slot.cv.notify_all();
    }
    Ok(())
}

/// Copies RGB32 rows into a tight, top-down, opaque picture.
fn upright(src: &[u8], width: u32, height: u32, stride: i32) -> Option<Vec<u8>> {
    let (row, rows) = (width as usize * 4, height as usize);
    if row == 0 || rows == 0 {
        return None;
    }
    // A contiguous copy may have dropped the padding the type speaks of.
    let mut step = stride.unsigned_abs() as usize;
    if step < row || src.len() < step * (rows - 1) + row {
        step = row;
    }
    if src.len() < step * (rows - 1) + row {
        return None;
    }
    let mut out = Vec::with_capacity(row * rows);
    for y in 0..rows {
        let from = if stride < 0 { rows - 1 - y } else { y } * step;
        out.extend_from_slice(&src[from..from + row]);
    }
    // The fourth byte of RGB32 is unused, often zero: see-through as BGRA.
    for px in out.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bottom_up_pictures_are_flipped() {
        let src = [1, 1, 1, 0, 2, 2, 2, 0];
        assert_eq!(
            upright(&src, 1, 2, -4).unwrap(),
            [2, 2, 2, 255, 1, 1, 1, 255]
        );
        assert_eq!(
            upright(&src, 1, 2, 4).unwrap(),
            [1, 1, 1, 255, 2, 2, 2, 255]
        );
        assert!(upright(&src, 1, 3, 4).is_none());
    }

    #[test]
    fn mode_is_smooth_and_at_most_720() {
        let modes = [
            (1920, 1080, 30.0),
            (1280, 720, 10.0),
            (640, 480, 30.0),
            (1280, 720, 30.0),
        ];
        assert_eq!(best_mode(&modes), 3);
        assert_eq!(best_mode(&modes[..3]), 2);
        assert_eq!(best_mode(&modes[..1]), 0);
    }

    /// `cargo test -p zc-video --release camera -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn camera_frames() {
        let names = names();
        println!("cameras: {names:?}");
        let cam = CameraCapture::new(0).unwrap();
        let start = Instant::now();
        let mut frames = 0;
        while frames < 10 {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "only {frames} frames"
            );
            if let Some(f) = cam.recv_timeout(Duration::from_millis(500)).unwrap() {
                frames += 1;
                println!("frame {frames}: {}x{}", f.width, f.height);
            }
        }
    }
}
