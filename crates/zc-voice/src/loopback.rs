//! What the computer is playing, for screen sharing with sound.
//!
//! Uses Windows' per-process loopback (Windows 10 2004+): sharing a window
//! takes only that app's sound; sharing a screen takes everything except
//! ZeroCukru itself, so viewers never hear the call (or themselves) back.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{BLOB, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{HRESULT, IUnknown, Interface, Ref, implement};

use crate::opus::{Encoder, FRAME, Mode};
use crate::{Error, Result};

/// Screen sound is music, films and games: wider than voice. What it starts
/// with.
pub const SCREEN_AUDIO_BITRATE: i32 = crate::tune::STEREO;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const CHANNELS: usize = 2;
/// Quieter than this the frame is not sent (a still screen costs nothing).
const SILENT: f32 = 1e-4;

#[derive(Clone, Copy, Debug)]
pub enum Target {
    /// Everything playing except this app.
    AllButUs,
    /// Only this process and its children (the shared window's app).
    App(u32),
}

/// Captures and encodes until dropped.
pub struct SystemAudio {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SystemAudio {
    /// `on_packet` gets every 20 ms Opus packet with its sequence number and samples;
    /// silent stretches send nothing (the numbers still advance). `bitrate`
    /// is asked twice a second.
    pub fn start(
        target: Target,
        bitrate: impl Fn() -> i32 + Send + 'static,
        mut on_packet: impl FnMut(u32, Vec<u8>, &[f32]) + Send + 'static,
    ) -> Result<SystemAudio> {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = {
            let stop = stop.clone();
            std::thread::Builder::new()
                .name("zc-screen-audio".into())
                .spawn(move || {
                    // SAFETY: COM is initialised for this thread only and
                    // released when it ends.
                    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                    crate::device::raise_priority();
                    match open(target) {
                        Ok((client, capture)) => {
                            let _ = ready_tx.send(Ok(()));
                            if let Err(e) = run(&client, &capture, &stop, &bitrate, &mut on_packet)
                            {
                                tracing::warn!("screen audio stopped: {e}");
                            }
                            // SAFETY: the client is ours and alive.
                            let _ = unsafe { client.Stop() };
                        }
                        Err(e) => {
                            let _ = ready_tx.send(Err(e));
                        }
                    }
                    unsafe { CoUninitialize() };
                })
                .map_err(dev)?
        };
        ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| Error::Device("system audio did not start".into()))??;
        Ok(SystemAudio {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for SystemAudio {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn dev(e: impl std::fmt::Display) -> Error {
    Error::Device(e.to_string())
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(Mutex<Option<mpsc::Sender<()>>>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(
        &self,
        _op: Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        if let Some(tx) = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = tx.send(());
        }
        Ok(())
    }
}

fn open(target: Target) -> Result<(IAudioClient, IAudioCaptureClient)> {
    let (pid, mode) = match target {
        Target::AllButUs => (
            std::process::id(),
            PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
        ),
        Target::App(pid) => (pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE),
    };
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: mode,
            },
        },
    };
    // Borrowed blob: never dropped as a PROPVARIANT (that would free our
    // stack memory), hence ManuallyDrop.
    let prop = std::mem::ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: (&mut params as *mut AUDIOCLIENT_ACTIVATION_PARAMS).cast(),
                    },
                },
            }),
        },
    });
    let (tx, rx) = mpsc::channel();
    let handler: IActivateAudioInterfaceCompletionHandler = Activated(Mutex::new(Some(tx))).into();
    // SAFETY: `params` and `prop` outlive the call, which copies them.
    let op = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*prop as *const PROPVARIANT),
            &handler,
        )
    }
    .map_err(dev)?;
    rx.recv_timeout(Duration::from_secs(5))
        .map_err(|_| Error::Device("system audio did not answer".into()))?;
    let mut hr = HRESULT(0);
    let mut unknown: Option<IUnknown> = None;
    // SAFETY: the operation completed (the handler ran).
    unsafe { op.GetActivateResult(&mut hr, &mut unknown) }.map_err(dev)?;
    hr.ok().map_err(dev)?;
    let client: IAudioClient = unknown
        .ok_or_else(|| Error::Device("no audio client".into()))?
        .cast()
        .map_err(dev)?;
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: CHANNELS as u16,
        nSamplesPerSec: crate::SAMPLE_RATE,
        nAvgBytesPerSec: crate::SAMPLE_RATE * (CHANNELS * 4) as u32,
        nBlockAlign: (CHANNELS * 4) as u16,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    // SAFETY: the format is a plain struct that outlives the call.
    unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            2_000_000, // 200 ms
            0,
            &format,
            None,
        )
    }
    .map_err(dev)?;
    // SAFETY: the client was just initialised.
    let capture: IAudioCaptureClient = unsafe { client.GetService() }.map_err(dev)?;
    unsafe { client.Start() }.map_err(dev)?;
    Ok((client, capture))
}

fn run(
    _client: &IAudioClient,
    capture: &IAudioCaptureClient,
    stop: &AtomicBool,
    bitrate: &impl Fn() -> i32,
    on_packet: &mut impl FnMut(u32, Vec<u8>, &[f32]),
) -> Result<()> {
    let mut encoder = Encoder::new(Mode::Music, CHANNELS, SCREEN_AUDIO_BITRATE)?;
    let mut pending: Vec<f32> = Vec::with_capacity(FRAME * CHANNELS * 4);
    let mut seq: u32 = 0;
    // Process loopback delivers nothing while the app is silent, so the
    // clock is ours: emit a frame every 20 ms, padding with silence.
    let start = std::time::Instant::now();
    let mut frames: u64 = 0;
    while !stop.load(Ordering::Relaxed) {
        loop {
            // SAFETY: the capture client is alive; the buffer is read
            // before it is released.
            let size = unsafe { capture.GetNextPacketSize() }.map_err(dev)?;
            if size == 0 {
                break;
            }
            let mut data = std::ptr::null_mut();
            let mut count = 0u32;
            let mut flags = 0u32;
            unsafe { capture.GetBuffer(&mut data, &mut count, &mut flags, None, None) }
                .map_err(dev)?;
            let n = count as usize * CHANNELS;
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                pending.extend(std::iter::repeat_n(0.0, n));
            } else {
                let samples = unsafe { std::slice::from_raw_parts(data as *const f32, n) };
                pending.extend_from_slice(samples);
            }
            unsafe { capture.ReleaseBuffer(count) }.map_err(dev)?;
        }
        let due = (start.elapsed().as_millis() / 20) as u64;
        while frames < due {
            frames += 1;
            let want = FRAME * CHANNELS;
            let frame: Vec<f32> = if pending.len() >= want {
                pending.drain(..want).collect()
            } else {
                // Short (the app was quiet): pad rather than fall behind.
                let mut f: Vec<f32> = std::mem::take(&mut pending);
                f.resize(want, 0.0);
                f
            };
            seq = seq.wrapping_add(1);
            if frames % 25 == 1 {
                encoder.set_bitrate(bitrate());
            }
            if crate::rms(&frame) < SILENT {
                continue;
            }
            on_packet(seq, encoder.encode(&frame)?, &frame);
        }
        // Never build up more than 100 ms of backlog.
        if pending.len() > FRAME * CHANNELS * 5 {
            let extra = pending.len() - FRAME * CHANNELS * 2;
            pending.drain(..extra);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a sound device; plays nothing itself, just checks capture opens
    /// and runs. `cargo test -p zc-voice loopback -- --ignored`
    #[test]
    #[ignore]
    fn system_audio_opens() {
        let a = SystemAudio::start(Target::AllButUs, || SCREEN_AUDIO_BITRATE, |_, _, _| {})
            .expect("start");
        std::thread::sleep(Duration::from_millis(300));
        drop(a);
    }

    /// Plays a quiet tone from this process and checks that capturing only
    /// this process hears it. Makes a faint beep for a second.
    /// `cargo test -p zc-voice hears_an_app -- --ignored`
    #[test]
    #[ignore]
    fn hears_an_app() {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        let out = cpal::default_host()
            .default_output_device()
            .expect("speakers");
        let cfg = out.default_output_config().unwrap();
        assert_eq!(cfg.sample_format(), cpal::SampleFormat::F32);
        let ch = cfg.channels() as usize;
        let rate = cfg.sample_rate() as f32;
        let mut t = 0f32;
        let tone = out
            .build_output_stream::<f32, _, _>(
                cfg.config(),
                move |buf, _| {
                    for f in buf.chunks_mut(ch) {
                        t += 1.0 / rate;
                        f.fill((t * 440.0 * std::f32::consts::TAU).sin() * 0.05);
                    }
                },
                |_| {},
                None,
            )
            .unwrap();
        tone.play().unwrap();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let h = heard.clone();
        let a = SystemAudio::start(
            Target::App(std::process::id()),
            || SCREEN_AUDIO_BITRATE,
            move |seq, p, _| {
                h.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((seq, p.len()))
            },
        )
        .expect("start");
        std::thread::sleep(Duration::from_millis(1000));
        drop(a);
        drop(tone);
        let heard = heard
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        println!(
            "{} packets, avg {} bytes",
            heard.len(),
            heard.iter().map(|p| p.1).sum::<usize>() / heard.len().max(1)
        );
        assert!(heard.len() > 30, "heard {} packets", heard.len());
    }
}
