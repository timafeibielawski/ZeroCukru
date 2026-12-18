//! Microphone and speakers through `cpal`, plus the encoder thread.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};

use crate::mixer::Mixer;
use crate::opus::{Encoder, FRAME, Mode, SAMPLE_RATE};
use crate::resample::Resampler;
use crate::{Error, Result};

/// Voice bitrate: fullband speech at 40 kbps, room for clear voices plus
/// the redundancy that recovers lost packets (DESIGN §8).
pub const VOICE_BITRATE: i32 = 40_000;
/// Keep sending this many frames after speech stops (400 ms), so word
/// endings are not cut off.
const HANGOVER_FRAMES: u32 = 20;
/// Frames from just before speech is detected (60 ms), sent first so the
/// start of the first word is not cut off.
const PRE_ROLL: usize = 3;
const VOICE_PROBABILITY: f32 = 0.5;

/// Switches the UI can flip while a call runs.
#[derive(Default)]
pub struct AudioSettings {
    pub muted: AtomicBool,
    /// Noise suppression on (the default) or off.
    pub raw_mic: AtomicBool,
    mic_level: AtomicU32,
}

impl AudioSettings {
    pub fn mic_level(&self) -> f32 {
        f32::from_bits(self.mic_level.load(Ordering::Relaxed))
    }
}

/// A microphone or speaker the user can pick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Stable across runs and reboots; what gets saved.
    pub id: String,
    pub name: String,
}

/// Which devices to use; `None` (or one that is gone) means the system's
/// default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceChoice {
    pub input: Option<String>,
    pub output: Option<String>,
}

fn list(devices: impl Iterator<Item = cpal::Device>) -> Vec<DeviceInfo> {
    devices
        .filter_map(|d| {
            let id = d.id().ok()?.to_string();
            let name = d.description().ok()?.name().to_string();
            Some(DeviceInfo { id, name })
        })
        .collect()
}

/// Microphones, in the order Windows lists them.
pub fn input_devices() -> Vec<DeviceInfo> {
    cpal::default_host()
        .input_devices()
        .map(list)
        .unwrap_or_default()
}

/// Speakers and headphones.
pub fn output_devices() -> Vec<DeviceInfo> {
    cpal::default_host()
        .output_devices()
        .map(list)
        .unwrap_or_default()
}

fn pick(host: &cpal::Host, id: Option<&str>) -> Option<cpal::Device> {
    let id: cpal::DeviceId = id?.parse().ok()?;
    host.device_by_id(&id)
}

/// A running call: microphone capture and speaker playback. Dropping it
/// closes both devices.
pub struct Audio {
    pub mixer: Arc<Mutex<Mixer>>,
    pub settings: Arc<AudioSettings>,
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Audio {
    /// Opens the chosen (or default) microphone and speakers.
    /// `on_packet(seq, opus)` is called for every 20 ms of speech; silence
    /// sends nothing.
    pub fn start(
        choice: &DeviceChoice,
        on_packet: impl FnMut(u32, Vec<u8>) + Send + 'static,
    ) -> Result<Audio> {
        Self::open(choice.clone(), Some(Box::new(on_packet)))
    }

    /// Speakers only, no microphone: for watching a share outside a call.
    pub fn playback(choice: &DeviceChoice) -> Result<Audio> {
        Self::open(choice.clone(), None)
    }

    fn open(choice: DeviceChoice, on_packet: Option<OnPacket>) -> Result<Audio> {
        let mixer = Arc::new(Mutex::new(Mixer::default()));
        let settings = Arc::new(AudioSettings::default());
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();
        let thread = {
            let mixer = mixer.clone();
            let settings = settings.clone();
            std::thread::Builder::new()
                .name("zc-audio".into())
                .spawn(move || {
                    // cpal streams must stay on the thread that made them.
                    let streams = open_streams(&choice, mixer, settings, on_packet);
                    match streams {
                        Ok(s) => {
                            let _ = ready_tx.send(Ok(()));
                            let _ = stop_rx.recv();
                            drop(s);
                        }
                        Err(e) => {
                            let _ = ready_tx.send(Err(e));
                        }
                    }
                })
                .map_err(|e| Error::Device(e.to_string()))?
        };
        ready_rx
            .recv()
            .map_err(|_| Error::Device("audio thread died".into()))??;
        Ok(Audio {
            mixer,
            settings,
            stop: Some(stop_tx),
            thread: Some(thread),
        })
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn dev(e: impl std::fmt::Display) -> Error {
    Error::Device(e.to_string())
}

type OnPacket = Box<dyn FnMut(u32, Vec<u8>) + Send + 'static>;

fn open_streams(
    choice: &DeviceChoice,
    mixer: Arc<Mutex<Mixer>>,
    settings: Arc<AudioSettings>,
    on_packet: Option<OnPacket>,
) -> Result<(Option<cpal::Stream>, cpal::Stream)> {
    let host = cpal::default_host();
    let output = pick(&host, choice.output.as_deref())
        .or_else(|| host.default_output_device())
        .ok_or_else(|| dev("no speakers or headphones found"))?;
    let in_stream = match on_packet {
        Some(on_packet) => Some(open_input(&host, choice, settings, on_packet)?),
        None => None,
    };
    let out_cfg = output.default_output_config().map_err(dev)?;
    let out_ch = out_cfg.channels() as usize;
    let out_rate = out_cfg.sample_rate();
    let out_stream = match out_cfg.sample_format() {
        SampleFormat::F32 => {
            build_output::<f32>(&output, out_cfg.config(), out_ch, out_rate, mixer)
        }
        SampleFormat::I16 => {
            build_output::<i16>(&output, out_cfg.config(), out_ch, out_rate, mixer)
        }
        SampleFormat::U16 => {
            build_output::<u16>(&output, out_cfg.config(), out_ch, out_rate, mixer)
        }
        SampleFormat::I32 => {
            build_output::<i32>(&output, out_cfg.config(), out_ch, out_rate, mixer)
        }
        f => Err(dev(format!("unsupported speaker format {f:?}"))),
    }?;
    if let Some(s) = &in_stream {
        s.play().map_err(dev)?;
    }
    out_stream.play().map_err(dev)?;
    Ok((in_stream, out_stream))
}

fn open_input(
    host: &cpal::Host,
    choice: &DeviceChoice,
    settings: Arc<AudioSettings>,
    on_packet: OnPacket,
) -> Result<cpal::Stream> {
    let input = pick(host, choice.input.as_deref())
        .or_else(|| host.default_input_device())
        .ok_or_else(|| dev("no microphone found"))?;
    let in_cfg = input.default_input_config().map_err(dev)?;
    let in_rate = in_cfg.sample_rate();
    let in_ch = in_cfg.channels() as usize;
    let (pcm_tx, pcm_rx) = mpsc::channel::<Vec<f32>>();
    let in_stream = match in_cfg.sample_format() {
        SampleFormat::F32 => build_input::<f32>(&input, in_cfg.config(), in_ch, pcm_tx),
        SampleFormat::I16 => build_input::<i16>(&input, in_cfg.config(), in_ch, pcm_tx),
        SampleFormat::U16 => build_input::<u16>(&input, in_cfg.config(), in_ch, pcm_tx),
        SampleFormat::I32 => build_input::<i32>(&input, in_cfg.config(), in_ch, pcm_tx),
        f => Err(dev(format!("unsupported microphone format {f:?}"))),
    }?;
    std::thread::Builder::new()
        .name("zc-voice-encoder".into())
        .spawn(move || encoder_loop(pcm_rx, in_rate, settings, on_packet))
        .map_err(dev)?;

    Ok(in_stream)
}

fn build_input<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    tx: Sender<Vec<f32>>,
) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    device
        .build_input_stream::<T, _, _>(
            config,
            move |data: &[T], _| {
                let mono = data
                    .chunks(channels)
                    .map(|f| f.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / channels as f32)
                    .collect();
                let _ = tx.send(mono);
            },
            |e| tracing::warn!("microphone: {e}"),
            None,
        )
        .map_err(dev)
}

fn build_output<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    rate: u32,
    mixer: Arc<Mutex<Mixer>>,
) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let mut resampler = Resampler::new(SAMPLE_RATE, rate, 2);
    let mut buf = std::collections::VecDeque::<f32>::new();
    device
        .build_output_stream::<T, _, _>(
            config,
            move |out: &mut [T], _| {
                let frames = out.len() / channels;
                while buf.len() < frames * 2 {
                    let mixed = mixer.lock().map(|mut m| m.mix()).unwrap_or_default();
                    if mixed.is_empty() {
                        break;
                    }
                    buf.extend(resampler.process(&mixed));
                }
                for f in out.chunks_mut(channels) {
                    let l = buf.pop_front().unwrap_or(0.0);
                    let r = buf.pop_front().unwrap_or(0.0);
                    if channels == 1 {
                        f[0] = T::from_sample((l + r) * 0.5);
                    } else {
                        f[0] = T::from_sample(l);
                        f[1] = T::from_sample(r);
                        for s in &mut f[2..] {
                            *s = T::EQUILIBRIUM;
                        }
                    }
                }
            },
            |e| tracing::warn!("speakers: {e}"),
            None,
        )
        .map_err(dev)
}

fn encoder_loop(
    rx: Receiver<Vec<f32>>,
    in_rate: u32,
    settings: Arc<AudioSettings>,
    mut on_packet: impl FnMut(u32, Vec<u8>),
) {
    let Ok(mut encoder) = Encoder::new(Mode::Voice, 1, VOICE_BITRATE) else {
        return;
    };
    let mut resampler = Resampler::new(in_rate, SAMPLE_RATE, 1);
    let mut denoise = nnnoiseless::DenoiseState::new();
    let mut pending: Vec<f32> = Vec::new();
    let mut seq: u32 = 0;
    let mut hangover = 0u32;
    // The encoder runs on every frame, talking or not, so its state is
    // warm when speech starts; only what we send is gated.
    let mut recent: std::collections::VecDeque<(u32, Vec<u8>)> =
        std::collections::VecDeque::with_capacity(PRE_ROLL + 1);
    let half = nnnoiseless::FRAME_SIZE;
    let mut scratch_in = vec![0f32; half];
    let mut scratch_out = vec![0f32; half];
    while let Ok(chunk) = rx.recv() {
        pending.extend(resampler.process(&chunk));
        while pending.len() >= FRAME {
            let mut frame: Vec<f32> = pending.drain(..FRAME).collect();
            seq = seq.wrapping_add(1);
            let mut voice = 1.0f32;
            if !settings.raw_mic.load(Ordering::Relaxed) {
                voice = 0.0;
                // RNNoise works on 10 ms blocks in 16-bit range.
                for block in frame.chunks_mut(half) {
                    for (d, s) in scratch_in.iter_mut().zip(block.iter()) {
                        *d = s * 32767.0;
                    }
                    voice = voice.max(denoise.process_frame(&mut scratch_out, &scratch_in));
                    for (d, s) in block.iter_mut().zip(scratch_out.iter()) {
                        *d = s / 32767.0;
                    }
                }
            }
            let muted = settings.muted.load(Ordering::Relaxed);
            let level = if muted { 0.0 } else { crate::rms(&frame) };
            settings.mic_level.store(level.to_bits(), Ordering::Relaxed);
            if muted {
                recent.clear();
                hangover = 0;
                continue;
            }
            // Packets of 2 bytes or less are DTX silence; no need to send.
            let pkt = match encoder.encode(&frame) {
                Ok(p) if p.len() > 2 => Some(p),
                _ => None,
            };
            let speaking = voice >= VOICE_PROBABILITY;
            if speaking && hangover == 0 {
                for (s, p) in recent.drain(..) {
                    on_packet(s, p);
                }
            }
            if speaking {
                hangover = HANGOVER_FRAMES;
            } else if hangover > 0 {
                hangover -= 1;
            } else {
                if let Some(p) = pkt {
                    if recent.len() == PRE_ROLL {
                        recent.pop_front();
                    }
                    recent.push_back((seq, p));
                }
                continue;
            }
            if let Some(p) = pkt {
                on_packet(seq, p);
            }
        }
    }
}
