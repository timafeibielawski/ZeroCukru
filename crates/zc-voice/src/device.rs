//! Microphone and speakers through `cpal`, plus the encoder thread.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};

use crate::mixer::Mixer;
use crate::opus::{Encoder, FRAME, Mode, SAMPLE_RATE};
use crate::resample::Resampler;
use crate::{Error, Result};

/// The voice bitrate a call starts with, until `tune` knows who listens and
/// how their links do. Opus decoders take any bitrate, so older peers are
/// unaffected.
pub const VOICE_BITRATE: i32 = crate::tune::VOICE_USUAL;
/// Keep sending this many frames after speech stops, so word endings and
/// short pauses inside a sentence are not cut off.
const HANGOVER_FRAMES: u32 = 30;
/// The mic runs this many frames (80 ms) behind, so when speech is
/// detected the moments before it are still there to fade in from silence:
/// the first syllable isn't chopped and the gate doesn't pop open.
const LOOKAHEAD: usize = 5;
/// Talking must last this many frames (60 ms) in a row before the gate
/// opens: a mouse or key click is over in one or two, so it no longer
/// opens the mic and gets sent as a pop. The look-ahead still has the
/// start of the word, so nothing is cut.
const ONSET_FRAMES: u32 = 3;
/// Once the hangover runs out, the sound fades away over this many frames
/// (40 ms) instead of stopping dead.
const FADE_OUT: u32 = 8;
const VOICE_PROBABILITY: f32 = 0.5;

/// Decides, frame by frame, whether the microphone is sending. Only what
/// is sent is gated; the encoder always runs.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GateRule {
    /// RNNoise's voice probability that counts as talking on its own.
    pub voice: f32,
    /// Loudness left after noise suppression that counts as talking too
    /// (0: off). RNNoise removes noise, so what is left is mostly voice.
    pub level: f32,
    pub hangover: u32,
    pub lookahead: usize,
    pub fade_out: u32,
    /// Frames of talking in a row needed to open.
    pub onset: u32,
}

/// Tuned on speech (`gate_on_speech`): RNNoise's probability alone dropped
/// soft syllables mid-sentence; counting what survives suppression too,
/// with a longer tail, removed every mid-sentence cut.
pub(crate) const GATE: GateRule = GateRule {
    voice: VOICE_PROBABILITY,
    level: 0.002,
    hangover: HANGOVER_FRAMES,
    lookahead: LOOKAHEAD,
    fade_out: FADE_OUT,
    onset: ONSET_FRAMES,
};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Gated {
    /// Not talking: keep the frame for the pre-roll.
    Hold,
    /// Talking started: send the held frames, then this one.
    Start,
    Send,
}

pub(crate) struct Gate {
    rule: GateRule,
    hangover: u32,
    /// Talking frames in a row while closed.
    streak: u32,
}

impl Gate {
    pub fn new(rule: GateRule) -> Self {
        Self {
            rule,
            hangover: 0,
            streak: 0,
        }
    }

    /// `voice`: RNNoise's probability; `level`: loudness after suppression.
    pub fn step(&mut self, voice: f32, level: f32) -> Gated {
        let r = self.rule;
        let speaking = voice >= r.voice || (r.level > 0.0 && level >= r.level);
        let was_on = self.hangover > 0;
        if speaking {
            if was_on {
                self.hangover = r.hangover;
                return Gated::Send;
            }
            self.streak += 1;
            if self.streak < r.onset.max(1) {
                return Gated::Hold;
            }
            self.streak = 0;
            self.hangover = r.hangover;
            Gated::Start
        } else if self.hangover > 0 {
            self.hangover -= 1;
            Gated::Send
        } else {
            self.streak = 0;
            Gated::Hold
        }
    }

    pub fn reset(&mut self) {
        self.hangover = 0;
        self.streak = 0;
    }
}

/// A gate that fades instead of switching: the mic runs `lookahead`
/// frames behind; when speech starts, the held frames ramp up from
/// silence, and when it ends the sound ramps down over `fade_out` frames.
/// Frames come out with the gain already applied; silent ones are zero.
pub(crate) struct SoftGate {
    gate: Gate,
    /// Delayed frames with the gain at their start and end.
    held: std::collections::VecDeque<(Vec<f32>, f32, f32)>,
    fading: u32,
    open: bool,
}

impl SoftGate {
    pub fn new(rule: GateRule) -> Self {
        Self {
            gate: Gate::new(rule),
            held: std::collections::VecDeque::with_capacity(rule.lookahead + 1),
            fading: 0,
            open: false,
        }
    }

    /// Feeds the newest frame; returns the frame `lookahead` behind it,
    /// with its gain applied, and whether any of it is audible.
    pub fn push(&mut self, frame: Vec<f32>, voice: f32, level: f32) -> Option<(Vec<f32>, bool)> {
        let rule = self.gate.rule;
        let (g0, g1) = match self.gate.step(voice, level) {
            Gated::Start => {
                // Ramp the frames before talking began up from silence;
                // the talking ones held while the onset was confirmed play
                // at full level. If talking fills the whole queue (just
                // unmuted mid-word), the oldest frame does the fade-in.
                // (A fade-out still running keeps the louder of the two.)
                let talking = rule.onset.max(1) as usize - 1;
                let pre = self.held.len().saturating_sub(talking).max(1) as f32;
                for (i, h) in self.held.iter_mut().enumerate() {
                    let i = i as f32;
                    h.1 = h.1.max((i / pre).min(1.0));
                    h.2 = h.2.max(((i + 1.0) / pre).min(1.0));
                }
                self.open = true;
                self.fading = 0;
                // Nothing held (just unmuted mid-word): this frame fades
                // in itself, so sending never starts at full level.
                if self.held.is_empty() {
                    (0.0, 1.0)
                } else {
                    (1.0, 1.0)
                }
            }
            Gated::Send => {
                self.open = true;
                (1.0, 1.0)
            }
            Gated::Hold => {
                if self.open {
                    self.open = false;
                    self.fading = rule.fade_out;
                }
                if self.fading > 0 {
                    let f = rule.fade_out as f32;
                    let a = self.fading as f32 / f;
                    self.fading -= 1;
                    (a, self.fading as f32 / f)
                } else {
                    (0.0, 0.0)
                }
            }
        };
        self.held.push_back((frame, g0, g1));
        if self.held.len() <= rule.lookahead {
            return None;
        }
        let (mut f, a, b) = self.held.pop_front()?;
        let audible = a > 0.0 || b > 0.0;
        if a == 1.0 && b == 1.0 {
            return Some((f, true));
        }
        let n = f.len().max(1) as f32;
        for (i, s) in f.iter_mut().enumerate() {
            // Squared ramps sound smoother than straight ones.
            let t = i as f32 / n;
            let g = a + (b - a) * t;
            *s *= g * g;
        }
        Some((f, audible))
    }

    pub fn reset(&mut self) {
        self.gate.reset();
        self.held.clear();
        self.fading = 0;
        self.open = false;
    }
}

/// Switches the UI can flip while a call runs.
#[derive(Default)]
pub struct AudioSettings {
    pub muted: AtomicBool,
    /// Noise suppression on (the default) or off.
    pub raw_mic: AtomicBool,
    /// Echo cancellation off (on by default).
    pub echo_off: AtomicBool,
    /// Automatic mic volume off (on by default).
    pub auto_volume_off: AtomicBool,
    /// Voice focus (presence lift and compressor) off (on by default).
    pub focus_off: AtomicBool,
    /// What the speakers play, for the echo canceller.
    pub(crate) reference: crate::aec::Reference,
    /// How much quieter the echo is made, in tenths of a dB, and its delay
    /// in ms, for the details panel.
    pub echo_cut: AtomicU32,
    pub echo_delay_ms: AtomicU32,
    /// The automatic volume's gain, in tenths of a dB plus 1000.
    auto_gain: AtomicU32,
    mic_level: AtomicU32,
    /// Speaker callbacks that ran out of sound.
    pub underruns: AtomicU64,
    /// Microphone blocks dropped because the encoder fell behind.
    pub overruns: AtomicU64,
    /// Slowest 20 ms of microphone processing lately, in microseconds.
    pub encode_us: AtomicU64,
    /// The worst link among the listeners (loss per thousand, round trip in
    /// ms), set by the app; the encoder follows it (see `tune`).
    pub net_loss: AtomicU32,
    pub net_rtt_ms: AtomicU32,
    /// How many people get our voice, set by the app too.
    pub listeners: AtomicU32,
    /// How loud we are as others hear us, 0 while we don't talk.
    talk_level: AtomicU32,
    /// What the encoder is set to now.
    pub tier: std::sync::atomic::AtomicU8,
    pub enc_bitrate: AtomicU32,
    pub enc_fec: AtomicBool,
    pub enc_dred: AtomicU32,
    /// How much of the time the gate has been open lately, in tenths of a
    /// percent (for the details panel).
    pub gate_open: AtomicU32,
}

impl AudioSettings {
    pub fn talk_level(&self) -> f32 {
        f32::from_bits(self.talk_level.load(Ordering::Relaxed))
    }

    pub fn mic_level(&self) -> f32 {
        f32::from_bits(self.mic_level.load(Ordering::Relaxed))
    }

    /// The automatic volume's gain in dB (0 when off).
    pub fn auto_gain_db(&self) -> f32 {
        (self.auto_gain.load(Ordering::Relaxed) as f32 - 1000.0) / 10.0
    }

    pub fn apply(&self, e: VoiceEffects) {
        self.raw_mic.store(!e.noise, Ordering::Relaxed);
        self.echo_off.store(!e.echo, Ordering::Relaxed);
        self.auto_volume_off
            .store(!e.auto_volume, Ordering::Relaxed);
        self.focus_off.store(!e.focus, Ordering::Relaxed);
    }
}

/// The microphone clean-up a call runs, as the settings show it. All on
/// by default, as in Discord and Teams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceEffects {
    pub noise: bool,
    pub echo: bool,
    pub auto_volume: bool,
    pub focus: bool,
}

impl Default for VoiceEffects {
    fn default() -> Self {
        Self {
            noise: true,
            echo: true,
            auto_volume: true,
            focus: true,
        }
    }
}

/// Microphone blocks queued for the encoder before new ones are dropped
/// (about a second at 10 ms each): a stalled encoder can't pile up delay.
const PCM_QUEUE: usize = 100;

/// Runs the calling thread ahead of ordinary work, so screen sharing or
/// a busy PC can't make the microphone late.
pub(crate) fn raise_priority() {
    #[cfg(windows)]
    // SAFETY: changes only the calling thread's own scheduling priority.
    unsafe {
        use windows::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
        };
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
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
        Some(on_packet) => Some(open_input(&host, choice, settings.clone(), on_packet)?),
        None => None,
    };
    let out_cfg = output.default_output_config().map_err(dev)?;
    let out_ch = out_cfg.channels() as usize;
    let out_rate = out_cfg.sample_rate();
    let st = settings.clone();
    let out_stream = match out_cfg.sample_format() {
        SampleFormat::F32 => {
            build_output::<f32>(&output, out_cfg.config(), out_ch, out_rate, mixer, st)
        }
        SampleFormat::I16 => {
            build_output::<i16>(&output, out_cfg.config(), out_ch, out_rate, mixer, st)
        }
        SampleFormat::U16 => {
            build_output::<u16>(&output, out_cfg.config(), out_ch, out_rate, mixer, st)
        }
        SampleFormat::I32 => {
            build_output::<i32>(&output, out_cfg.config(), out_ch, out_rate, mixer, st)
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
    let (pcm_tx, pcm_rx) = mpsc::sync_channel::<MicChunk>(PCM_QUEUE);
    let s = settings.clone();
    let in_stream = match in_cfg.sample_format() {
        SampleFormat::F32 => build_input::<f32>(&input, in_cfg.config(), in_ch, pcm_tx, s),
        SampleFormat::I16 => build_input::<i16>(&input, in_cfg.config(), in_ch, pcm_tx, s),
        SampleFormat::U16 => build_input::<u16>(&input, in_cfg.config(), in_ch, pcm_tx, s),
        SampleFormat::I32 => build_input::<i32>(&input, in_cfg.config(), in_ch, pcm_tx, s),
        f => Err(dev(format!("unsupported microphone format {f:?}"))),
    }?;
    std::thread::Builder::new()
        .name("zc-voice-encoder".into())
        .spawn(move || encoder_loop(pcm_rx, in_rate, settings, on_packet))
        .map_err(dev)?;

    Ok(in_stream)
}

/// What the microphone heard, and where the speakers were just then (a
/// position in the echo canceller's reference).
struct MicChunk {
    pcm: Vec<f32>,
    speaker: Option<f64>,
}

fn build_input<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    channels: usize,
    tx: SyncSender<MicChunk>,
    settings: Arc<AudioSettings>,
) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    device
        .build_input_stream::<T, _, _>(
            config,
            move |data: &[T], _| {
                let speaker = settings.reference.position(crate::aec::now());
                let pcm = data
                    .chunks(channels)
                    .map(|f| f.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / channels as f32)
                    .collect();
                // Never block the device's thread; count what is lost.
                if let Err(mpsc::TrySendError::Full(_)) = tx.try_send(MicChunk { pcm, speaker }) {
                    settings.overruns.fetch_add(1, Ordering::Relaxed);
                }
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
    settings: Arc<AudioSettings>,
) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let mut resampler = Resampler::new(SAMPLE_RATE, rate, 2);
    let mut buf = std::collections::VecDeque::<f32>::new();
    let mut playback_gain = 1.0f32;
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
                    settings.reference.push_stereo(&mixed);
                    buf.extend(resampler.process(&mixed));
                }
                // This callback takes `frames` of what is waiting.
                let left = (buf.len() / 2).saturating_sub(frames) as f64;
                settings
                    .reference
                    .played(left * SAMPLE_RATE as f64 / rate as f64, crate::aec::now());
                if buf.len() < frames * 2 {
                    settings.underruns.fetch_add(1, Ordering::Relaxed);
                }
                // Device callbacks can run short even when the network
                // buffer is healthy. Ramp around underruns instead of
                // jumping directly between audio and digital zero.
                let ramp = (rate as f32 * 0.005).max(1.0);
                for f in out.chunks_mut(channels) {
                    let target = if buf.len() >= 2 { 1.0 } else { 0.0 };
                    playback_gain += (target - playback_gain).clamp(-1.0 / ramp, 1.0 / ramp);
                    let l = buf.pop_front().unwrap_or(0.0) * playback_gain;
                    let r = buf.pop_front().unwrap_or(0.0) * playback_gain;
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
    rx: Receiver<MicChunk>,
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
    let mut gate = SoftGate::new(GATE);
    let half = nnnoiseless::FRAME_SIZE;
    let mut scratch_in = vec![0f32; half];
    let mut scratch_out = vec![0f32; half];
    let mut rumble = crate::dsp::Biquad::high_pass(90.0);
    let mut echo = crate::aec::EchoCanceller::new();
    let mut agc = crate::dsp::AutoGain::default();
    let mut pause = crate::dsp::PauseDuck::default();
    let mut near = crate::dsp::NearVoice::default();
    let mut focus = crate::dsp::VoiceFocus::default();
    let mut floor = crate::dsp::NoiseFloor::default();
    let mut align = crate::aec::Aligner::default();
    let mut tuner = crate::tune::Tuner::new(std::time::Instant::now());
    let mut applied = None;
    let mut tune_frames = 0u32;
    let mut gate_ema = 0f32;
    let mut speaking = false;
    raise_priority();
    let mut worst = 0u64;
    let mut worst_since = std::time::Instant::now();
    while let Ok(chunk) = rx.recv() {
        let pcm = resampler.process(&chunk.pcm);
        align.heard(pcm.len(), chunk.speaker);
        pending.extend(pcm);
        while pending.len() >= FRAME {
            let started = std::time::Instant::now();
            let mut frame: Vec<f32> = pending.drain(..FRAME).collect();
            seq = seq.wrapping_add(1);
            tune_frames += 1;
            if tune_frames >= 25 {
                tune_frames = 0;
                let loss = settings.net_loss.load(Ordering::Relaxed).min(1000) as u16;
                let rtt = settings.net_rtt_ms.load(Ordering::Relaxed) as f32;
                let now = std::time::Instant::now();
                let tier = tuner.update(now, loss, rtt);
                // Re-applied when the tier, or the loss it plans for, moves.
                let listeners = settings.listeners.load(Ordering::Relaxed) as usize;
                let plan = crate::tune::settings(tier, loss, tuner.best(now, listeners));
                if applied != Some(plan) {
                    applied = Some(plan);
                    encoder.apply(&plan);
                    settings.tier.store(tier.index(), Ordering::Relaxed);
                    settings
                        .enc_bitrate
                        .store(plan.bitrate as u32, Ordering::Relaxed);
                    settings.enc_fec.store(plan.fec, Ordering::Relaxed);
                    settings
                        .enc_dred
                        .store(plan.dred as u32 * 10, Ordering::Relaxed);
                }
            }
            rumble.process(&mut frame);
            // Always pulled, so the reference keeps pace with the mic even
            // while cancelling is off.
            let far = align.pull(&settings.reference, FRAME);
            let mut echo_only = false;
            if !settings.echo_off.load(Ordering::Relaxed) {
                echo_only = true;
                for (m, f) in frame
                    .chunks_mut(crate::aec::BLOCK)
                    .zip(far.chunks(crate::aec::BLOCK))
                {
                    echo.process(m, f);
                    echo_only &= echo.echo_only;
                }
                settings
                    .echo_cut
                    .store((echo.erle_db.max(0.0) * 10.0) as u32, Ordering::Relaxed);
                settings
                    .echo_delay_ms
                    .store(echo.delay_ms() as u32, Ordering::Relaxed);
            }
            let mut voice = 1.0f32;
            let denoising = !settings.raw_mic.load(Ordering::Relaxed);
            if denoising {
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
                settings.talk_level.store(0, Ordering::Relaxed);
                gate.reset();
                continue;
            }
            // Loud enough to count only well above the room's own noise,
            // and leftovers of the other side's voice are not us talking.
            let stands_out = floor.push(level);
            let (voice, level) = if echo_only {
                (0.0, 0.0)
            } else {
                (voice, if stands_out { level } else { 0.0 })
            };
            let raw = crate::rms(&frame);
            let talking = voice >= VOICE_PROBABILITY && stands_out;
            if denoising {
                pause.process(&mut frame, talking);
            }
            if !settings.focus_off.load(Ordering::Relaxed) {
                near.process(&mut frame, raw, talking);
            }
            if !settings.auto_volume_off.load(Ordering::Relaxed) {
                agc.process_in_noise(&mut frame, voice >= 0.6 && stands_out, floor.floor());
                settings.auto_gain.store(
                    (agc.gain_db() * 10.0 + 1000.0).max(0.0) as u32,
                    Ordering::Relaxed,
                );
            } else {
                settings.auto_gain.store(1000, Ordering::Relaxed);
            }
            if !settings.focus_off.load(Ordering::Relaxed) {
                focus.process(&mut frame);
            }
            crate::dsp::soft_limit(&mut frame);
            // Taken before the gate, which holds the sound back a little.
            // One frame alone may be a key press.
            let was_speaking = speaking;
            speaking = voice >= GATE.voice || level >= GATE.level;
            let heard = if speaking && was_speaking {
                crate::rms(&frame)
            } else {
                0.0
            };
            settings
                .talk_level
                .store(heard.to_bits(), Ordering::Relaxed);
            let Some((out, audible)) = gate.push(frame, voice, level) else {
                continue;
            };
            gate_ema += ((audible as u8 as f32) - gate_ema) * 0.01;
            settings
                .gate_open
                .store((gate_ema * 1000.0) as u32, Ordering::Relaxed);
            // The encoder sees every frame, silent ones as zeros, so it
            // stays warm and fades are encoded smoothly. Packets of 2 bytes
            // or less are DTX silence; no need to send.
            match encoder.encode(&out) {
                Ok(p) if audible && p.len() > 2 => on_packet(seq, p),
                _ => {}
            }
            worst = worst.max(started.elapsed().as_micros() as u64);
            if worst_since.elapsed().as_secs() >= 2 {
                settings.encode_us.store(worst, Ordering::Relaxed);
                worst = 0;
                worst_since = std::time::Instant::now();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 16-bit mono PCM WAV at 48 kHz, as Windows text-to-speech writes it.
    fn read_wav(path: &str) -> Vec<f32> {
        let b = std::fs::read(path).unwrap();
        let data = b.windows(4).position(|w| w == b"data").unwrap() + 8;
        b[data..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c) as f32 / 32768.0)
            .collect()
    }

    /// What the sender transmits for `speech` (mono 48 kHz) with a fan of
    /// `fan` behind it, through the real microphone path.
    fn send_speech(speech: &[f32], fx: VoiceEffects, fan: f32, gain: f32) -> Vec<(u32, Vec<u8>)> {
        let settings = Arc::new(AudioSettings::default());
        settings.apply(fx);
        let (tx, rx) = mpsc::sync_channel(speech.len() / 480 + 1);
        let mut rng = 7u32;
        for c in speech.chunks(480) {
            let c: Vec<f32> = c
                .iter()
                .map(|s| {
                    rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    s * gain + fan * ((rng >> 8) as f32 / (1 << 24) as f32 - 0.5)
                })
                .collect();
            tx.send(MicChunk {
                pcm: c,
                speaker: None,
            })
            .unwrap();
        }
        drop(tx);
        let mut sent = vec![];
        encoder_loop(rx, SAMPLE_RATE, settings, |seq, p| sent.push((seq, p)));
        sent
    }

    /// How close `out` comes to `clean`, in dB, by ear-like bands (the
    /// frequency-weighted segmental SNR of the literature: higher is clearer,
    /// 35 at most). `out` may be late and at another volume.
    fn clarity(clean: &[f32], out: &[f32]) -> f32 {
        use realfft::num_complex::Complex;
        // How late: the best match of a stretch of speech.
        let from = clean.len() / 3;
        let part = &clean[from..from + 24_000];
        let late = (0..9_000)
            .filter(|d| from + d + part.len() < out.len())
            .map(|d| {
                let o = &out[from + d..from + d + part.len()];
                (d, part.iter().zip(o).map(|(a, b)| a * b).sum::<f32>())
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap()
            .0;
        const N: usize = 1_440;
        let fft = realfft::RealFftPlanner::<f32>::new().plan_fft_forward(N);
        let mut edges = vec![100.0f32];
        while edges[edges.len() - 1] < 14_000.0 {
            let f = edges[edges.len() - 1];
            edges.push(f + 60.0 + f * 0.13);
        }
        let bands = |x: &[f32]| -> Vec<f32> {
            let mut t: Vec<f32> = (0..N)
                .map(|i| {
                    let w = (std::f32::consts::PI * i as f32 / N as f32).sin();
                    x[i] * w * w
                })
                .collect();
            let mut s = vec![Complex::default(); N / 2 + 1];
            fft.process(&mut t, &mut s).unwrap();
            edges
                .windows(2)
                .map(|e| {
                    let k = |f: f32| (f * N as f32 / 48_000.0) as usize;
                    let p: f32 = s[k(e[0])..k(e[1]).max(k(e[0]) + 1)]
                        .iter()
                        .map(|c| c.norm_sqr())
                        .sum();
                    p.sqrt()
                })
                .collect()
        };
        let peak = clean.chunks(FRAME).map(crate::rms).fold(0f32, f32::max);
        let (mut sum, mut count) = (0.0, 0);
        let mut at = 0;
        while at + N + late < out.len().min(clean.len()) {
            let c = &clean[at..at + N];
            if crate::rms(c) > peak * 0.05 {
                let (x, y) = (bands(c), bands(&out[at + late..at + late + N]));
                let xy: f32 = x.iter().zip(&y).map(|(a, b)| a * b).sum();
                let yy: f32 = y.iter().map(|b| b * b).sum::<f32>().max(1e-12);
                let g = xy / yy;
                let (mut s, mut w) = (0.0, 0.0);
                for (a, b) in x.iter().zip(&y) {
                    let k = a.powf(0.2);
                    let d = (a - g * b).powi(2).max(1e-12);
                    s += k * (10.0 * (a * a / d).max(1e-9).log10()).clamp(-10.0, 35.0);
                    w += k;
                }
                sum += s / w;
                count += 1;
            }
            at += N / 2;
        }
        sum / count as f32
    }

    /// What friends hear of us, against what we said.
    fn heard(sent: &[(u32, Vec<u8>)], len: usize) -> Vec<f32> {
        let mut out = vec![0f32; len + FRAME * 8];
        let mut dec = crate::opus::Decoder::new().unwrap();
        for (seq, p) in sent {
            let at = (*seq as usize - 1) * FRAME;
            if at + FRAME <= out.len() {
                let pcm = dec.decode(Some(p), false);
                for (o, v) in out[at..].iter_mut().zip(pcm.iter().step_by(2)) {
                    *o = *v;
                }
            }
        }
        out
    }

    /// The voice's clarity in rooms from silent to noisy:
    /// ZC_SPEECH_WAV=<wav>.
    #[test]
    #[ignore]
    fn how_clear_we_are() {
        let Ok(path) = std::env::var("ZC_SPEECH_WAV") else {
            return;
        };
        let speech = read_wav(&path);
        let speech = &speech[..speech.len().min(48_000 * 30)];
        let plain = VoiceEffects {
            noise: true,
            echo: true,
            auto_volume: false,
            focus: false,
        };
        let raw = VoiceEffects {
            noise: false,
            ..plain
        };
        // Voice focus changes the tone on purpose: that is no loss.
        let mut toned = speech.to_vec();
        crate::dsp::VoiceFocus::default().tone(&mut toned);
        let toned = &toned[..];
        std::thread::scope(|s| {
            for fan in [0.0003f32, 0.001, 0.004, 0.02, 0.06] {
                s.spawn(move || {
                    let of = |fx: VoiceEffects| {
                        let like = if fx.focus { toned } else { speech };
                        clarity(like, &heard(&send_speech(speech, fx, fan, 0.3), speech.len()))
                    };
                    println!(
                        "fan {fan:<6}: {:.1} dB, {:.1} without noise removal, {:.1} with every effect",
                        of(plain),
                        of(raw),
                        of(VoiceEffects::default())
                    );
                });
            }
        });
    }

    /// How the decoder conceals a talk spurt that ends in `floor` of noise
    /// (0 = digital silence): level of each concealed frame, then of the
    /// first frames of the next spurt. ZC_SPEECH_WAV=<wav>.
    #[test]
    #[ignore]
    fn plc_after_silence() {
        let Ok(path) = std::env::var("ZC_SPEECH_WAV") else {
            return;
        };
        let speech = read_wav(&path);
        for floor in [0.0f32, 1e-5, 1e-4, 1e-3] {
            let mut rng = 5u32;
            let mut noise = move || {
                rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                floor * ((rng >> 8) as f32 / (1 << 24) as f32 - 0.5)
            };
            let mut enc = Encoder::new(Mode::Voice, 1, VOICE_BITRATE).unwrap();
            let mut dec = crate::opus::Decoder::new().unwrap();
            let rms_of = |x: &[f32]| crate::rms(&x.iter().step_by(2).copied().collect::<Vec<_>>());
            // Speech up to the first long digital silence, then 40 silent frames.
            let frames: Vec<&[f32]> = speech
                .as_chunks::<FRAME>()
                .0
                .iter()
                .map(|f| &f[..])
                .collect();
            let first_quiet = frames.iter().position(|f| crate::rms(f) == 0.0).unwrap();
            let talk_end = frames[..first_quiet]
                .iter()
                .rposition(|f| crate::rms(f) > 0.01)
                .unwrap_or(0);
            let mut last_real = vec![];
            let mut level_in = 0.0;
            for (i, f) in frames[..talk_end + 25].iter().enumerate() {
                let scaled: Vec<f32> = f.iter().map(|s| s * 0.3 + noise()).collect();
                let p = enc.encode(&scaled).unwrap();
                if p.len() > 2 {
                    let out = dec.decode(Some(&p), false);
                    last_real = vec![i, p.len()];
                    level_in = rms_of(&out);
                }
            }
            let plc: Vec<String> = (0..7)
                .map(|_| format!("{:.3}", rms_of(&dec.decode(None, false))))
                .collect();
            println!(
                "noise floor {floor:e}: last packet at frame {} ({} bytes, out rms {level_in:.4}); concealed frames rms: {}",
                last_real[0],
                last_real[1],
                plc.join(" ")
            );
        }
    }

    /// Does the decoder's own concealment of a lost packet stay as quiet as
    /// the speech around it? Loses every 7th real packet of speech and
    /// compares the concealed frame to what the packet would have given.
    #[test]
    #[ignore]
    fn plc_level() {
        let Ok(path) = std::env::var("ZC_SPEECH_WAV") else {
            return;
        };
        let speech = read_wav(&path);
        let mut enc = Encoder::new(Mode::Voice, 1, VOICE_BITRATE).unwrap();
        let mut whole = crate::opus::Decoder::new().unwrap();
        let mut lossy = crate::opus::Decoder::new().unwrap();
        let left = |x: &[f32]| x.iter().step_by(2).copied().collect::<Vec<f32>>();
        let (mut n, mut loud, mut worst) = (0, 0, 0f32);
        let mut shown = 0;
        let mut k = 0;
        for f in speech.as_chunks::<FRAME>().0 {
            let scaled: Vec<f32> = f.iter().map(|s| s * 0.3).collect();
            let p = enc.encode(&scaled).unwrap();
            if p.len() <= 2 {
                continue;
            }
            k += 1;
            let good = left(&whole.decode(Some(&p), false));
            if k % 7 == 3 {
                let guess = left(&lossy.decode(None, false));
                let (g, c) = (crate::rms(&guess), crate::rms(&good));
                n += 1;
                let ratio = g / c.max(0.003);
                worst = worst.max(ratio);
                if ratio > 3.0 {
                    loud += 1;
                    if shown < 12 {
                        shown += 1;
                        println!("packet {k}: concealed rms {g:.3} vs real {c:.3} (x{ratio:.1})");
                    }
                }
            } else {
                lossy.decode(Some(&p), false);
            }
        }
        println!(
            "{n} packets concealed, {loud} came out more than 3x louder than the real thing, worst x{worst:.1}"
        );
    }

    /// Clicks and pops in what a listener hears, from real speech through
    /// the real microphone path, Opus, simulated links and the jitter
    /// buffer: ZC_SPEECH_WAV=<16-bit 48 kHz mono wav>.
    #[test]
    #[ignore]
    fn whole_chain_clicks() {
        use crate::sim::{self, Link};
        let Ok(path) = std::env::var("ZC_SPEECH_WAV") else {
            return;
        };
        let speech = read_wav(&path);
        // What Opus alone does to the same speech: the baseline.
        let mut enc = Encoder::new(Mode::Voice, 1, VOICE_BITRATE).unwrap();
        let mut dec = crate::opus::Decoder::new().unwrap();
        let mut plain: Vec<f32> = vec![];
        let mut trace = vec![];
        for (i, f) in speech.as_chunks::<FRAME>().0.iter().enumerate() {
            let scaled: Vec<f32> = f.iter().map(|s| s * 0.3).collect();
            let p = enc.encode(&scaled).unwrap();
            let out: Vec<f32> = dec
                .decode(Some(&p), false)
                .iter()
                .step_by(2)
                .copied()
                .collect();
            if (146..=158).contains(&i) || (168..=173).contains(&i) {
                trace.push(format!(
                    "frame {i}: in rms {:.4}, packet {} bytes (toc {:#04x}), out rms {:.4}",
                    crate::rms(&scaled),
                    p.len(),
                    p.first().copied().unwrap_or(0),
                    crate::rms(&out)
                ));
            }
            plain.extend(out);
        }
        for t in &trace {
            println!("{t}");
        }
        let bc = sim::clicks(&plain, 0.005);
        let base = bc.len();
        let big: Vec<String> = bc
            .iter()
            .filter(|c| c.size >= 0.02)
            .take(8)
            .map(|c| format!("{:.3}s:{:.3}", c.at as f64 / 48_000.0, c.size))
            .collect();
        println!("baseline clicks >= 0.02: {big:?}");
        if let Some(c) = bc.iter().find(|c| c.size >= 0.02) {
            let from = c.at.saturating_sub(16);
            let src: Vec<f32> = speech[from..from + 32].iter().map(|s| s * 0.3).collect();
            println!("source  around {}: {:.3?}", c.at, src);
            println!("decoded around {}: {:.3?}", c.at, &plain[from..from + 32]);
            let rms = |x: &[f32]| (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt();
            let w = c.at - c.at % FRAME;
            println!(
                "frame rms: source {:.3}, decoded {:.3}",
                rms(&speech[w..w + FRAME]) * 0.3,
                rms(&plain[w..w + FRAME])
            );
        }
        println!(
            "Opus alone, no gate, no network: {base} clicks over {:.0} s",
            plain.len() as f64 / 48_000.0
        );
        let links = Link::presets();
        let variants: [(&str, VoiceEffects); 5] = [
            (
                "noise only",
                VoiceEffects {
                    noise: true,
                    echo: false,
                    auto_volume: false,
                    focus: false,
                },
            ),
            (
                "+ echo",
                VoiceEffects {
                    noise: true,
                    echo: true,
                    auto_volume: false,
                    focus: false,
                },
            ),
            (
                "+ auto volume",
                VoiceEffects {
                    noise: true,
                    echo: false,
                    auto_volume: true,
                    focus: false,
                },
            ),
            (
                "+ focus",
                VoiceEffects {
                    noise: true,
                    echo: false,
                    auto_volume: false,
                    focus: true,
                },
            ),
            ("all on", VoiceEffects::default()),
        ];
        for (name, fx) in variants {
            let sent = send_speech(&speech, fx, 0.004, 0.3);
            for link in links
                .iter()
                .filter(|l| ["LAN", "good Wi-Fi", "busy Wi-Fi", "far relay"].contains(&l.name))
            {
                let (heard, ticks) =
                    sim::play_out_traced(&sent, link, crate::JitterConfig::default(), 1, 1);
                if std::env::var("ZC_DUMP").is_ok() && link.name == "LAN" {
                    for c in sim::clicks(&heard, 0.02).iter().take(3) {
                        let from = c.at.saturating_sub(10);
                        println!(
                            "[{name}] click at {} ({:.3}s) size {:.3}: {:.3?}",
                            c.at,
                            c.at as f64 / 48000.0,
                            c.size,
                            &heard[from..from + 20]
                        );
                        let f = c.at / FRAME;
                        println!(
                            "   ticks around frame {f}: {:?}",
                            &ticks[f.saturating_sub(6)..f + 3]
                        );
                    }
                }
                if false {
                    for c in sim::clicks(&heard, 0.02).iter().take(3) {
                        let f0 = (c.at / FRAME).saturating_sub(8);
                        let rmss: Vec<String> = (f0..f0 + 24)
                            .map(|f| {
                                format!("{:.3}", crate::rms(&heard[f * FRAME..(f + 1) * FRAME]))
                            })
                            .collect();
                        println!(
                            "click at frame {} ({:.2}s), frame rms from {f0}: {}",
                            c.at / FRAME,
                            c.at as f64 / 48000.0,
                            rmss.join(" ")
                        );
                    }
                }
                let c = sim::clicks(&heard, 0.005);
                let big = c.iter().filter(|c| c.size >= 0.02).count();
                let worst = c.iter().map(|c| c.size).fold(0f32, f32::max);
                let first: Vec<String> = c
                    .iter()
                    .filter(|c| c.size >= 0.02)
                    .take(6)
                    .map(|c| format!("{:.2}s:{:.3}", c.at as f64 / 48_000.0, c.size))
                    .collect();
                println!(
                    "{name:<14} {:<11} {:>4} packets, clicks >=0.005: {:>3}, >=0.02: {:>3}, worst {worst:.3} {first:?}",
                    link.name,
                    sent.len(),
                    c.len(),
                    big,
                );
            }
        }
    }

    /// The same measurement over a wider range of rooms and voices, with
    /// every effect on: clicks heard, per link, for each fan level and
    /// speaking volume. ZC_SPEECH_WAV=<wav>.
    #[test]
    #[ignore]
    fn whole_chain_clicks_matrix() {
        use crate::sim::{self, Link};
        let Ok(path) = std::env::var("ZC_SPEECH_WAV") else {
            return;
        };
        let speech = read_wav(&path);
        let links = Link::presets();
        let mut total = 0;
        let mut worst = 0f32;
        for fan in [0.0f32, 0.004, 0.02, 0.06] {
            for gain in [0.1f32, 0.3, 0.9] {
                let sent = send_speech(&speech, VoiceEffects::default(), fan, gain);
                let mut row = vec![];
                for link in &links {
                    let heard = sim::play_out(&sent, link, crate::JitterConfig::default(), 1, 2);
                    let c = sim::clicks(&heard, 0.005);
                    if std::env::var("ZC_DUMP").is_ok() && link.name == "LAN" {
                        let (heard, ticks) =
                            sim::play_out_traced(&sent, link, crate::JitterConfig::default(), 1, 2);
                        for k in c.iter().take(3) {
                            let f = k.at / FRAME;
                            let from = k.at.saturating_sub(8);
                            println!(
                                "   fan {fan} x{gain} click at {} ({:.3}s) size {:.4}: {:.4?}\n      ticks {:?}",
                                k.at,
                                k.at as f64 / 48000.0,
                                k.size,
                                &heard[from..from + 16],
                                &ticks[f.saturating_sub(5)..(f + 3).min(ticks.len())]
                            );
                        }
                    }
                    total += c.len();
                    worst = c.iter().map(|c| c.size).fold(worst, f32::max);
                    row.push(format!("{}:{}", link.name, c.len()));
                }
                println!(
                    "fan {fan:<5} voice x{gain:<3} {:>4} packets  clicks {}",
                    sent.len(),
                    row.join("  ")
                );
            }
        }
        println!("total clicks {total}, worst {worst:.3}");
    }

    /// A call on speakers, through the whole microphone path: `far` comes
    /// out of the speakers and back into the mic 70 ms later at `loud`,
    /// with `near` talking. The mic opens 60 ms before the speakers, as in
    /// the app. Returns what the friend gets, one value per input sample.
    fn on_speakers(far: &[f32], near: &[f32], loud: f32, fx: VoiceEffects) -> Vec<f32> {
        in_a_room(far, near, loud, 70, fx)
    }

    /// The same with another delay. Like a real mic, it clips.
    fn in_a_room(
        far: &[f32],
        near: &[f32],
        loud: f32,
        delay_ms: usize,
        fx: VoiceEffects,
    ) -> Vec<f32> {
        let settings = Arc::new(AudioSettings::default());
        settings.apply(fx);
        // Room for one block: the reference is fed in step with the mic.
        let (tx, rx) = mpsc::sync_channel(1);
        let enc = {
            let settings = settings.clone();
            std::thread::spawn(move || {
                let mut sent = vec![];
                encoder_loop(rx, SAMPLE_RATE, settings, |seq, p| sent.push((seq, p)));
                sent
            })
        };
        let lead = 6;
        for (i, n) in near.as_chunks::<480>().0.iter().enumerate() {
            let t = 1.0 + i as f64 * 0.01;
            if i >= lead {
                let from = (i - lead) * 480;
                let pcm: Vec<f32> = far[from..from + 480].iter().flat_map(|v| [*v; 2]).collect();
                settings.reference.push_stereo(&pcm);
                settings.reference.played(0.0, t);
            }
            let pcm = (0..480)
                .map(|k| {
                    // Reflections after the direct sound.
                    let echo: f32 = [(0, 1.0), (310, 0.5), (1_130, -0.3), (2_410, 0.15)]
                        .iter()
                        .map(|(d, g)| {
                            let at = (i * 480 + k).checked_sub(lead * 480 + 48 * delay_ms + d);
                            at.map_or(0.0, |a| far[a] * g)
                        })
                        .sum();
                    (n[k] + loud * echo).clamp(-1.0, 1.0)
                })
                .collect();
            let speaker = settings.reference.position(t);
            tx.send(MicChunk { pcm, speaker }).unwrap();
        }
        drop(tx);
        let mut out = vec![0f32; near.len() + FRAME];
        let mut dec = crate::opus::Decoder::new().unwrap();
        for (seq, p) in enc.join().unwrap() {
            let at = (seq as usize - 1) * FRAME;
            let pcm = dec.decode(Some(&p), false);
            for (o, v) in out[at..].iter_mut().zip(pcm.iter().step_by(2)) {
                *o = *v;
            }
        }
        out
    }

    /// What a friend hears of themselves when we are on speakers, on real
    /// speech with every effect on, next to our own voice:
    /// ZC_SPEECH_WAV=<16-bit 48 kHz wav>.
    #[test]
    #[ignore]
    fn friends_do_not_hear_themselves() {
        let Ok(path) = std::env::var("ZC_SPEECH_WAV") else {
            return;
        };
        let speech = read_wav(&path);
        let len = speech.len() / 960 * 960;
        let far: Vec<f32> = speech[..len].iter().map(|v| v * 0.5).collect();
        let quiet = vec![0.0; len];
        // Us: the same voice from elsewhere in the recording.
        let near: Vec<f32> = (0..len)
            .map(|i| speech[(i + len / 2) % len] * 0.3)
            .collect();
        let level = |x: &[f32]| 20.0 * crate::rms(x).max(1e-6).log10();
        let all = VoiceEffects::default();
        let off = VoiceEffects { echo: false, ..all };
        for loud in [0.1, 0.4, 1.0] {
            let was = level(&on_speakers(&far, &quiet, loud, off));
            let now = on_speakers(&far, &quiet, loud, all);
            let alone = on_speakers(&quiet, &near, loud, all);
            let both = on_speakers(&far, &near, loud, all);
            eprintln!(
                "speakers {loud}: echo sent {was:.0} dB without, {:.0} dB with ({:.0} in the first 3 s); our voice {:.0} dB alone, {:.0} dB over the friend",
                level(&now),
                level(&now[..48_000 * 3]),
                level(&alone),
                level(&both)
            );
            assert!(level(&now) < was - 30.0);
            assert!(level(&both) > level(&alone) - 6.0);
        }
    }

    /// Ten seconds of noise in words of uneven length.
    fn a_friend_talking() -> Vec<f32> {
        let mut rng = 3u32;
        let mut lp = 0f32;
        (0..48_000 * 10)
            .map(|i| {
                rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                lp = 0.85 * lp + 0.15 * ((rng >> 8) as f32 / (1 << 24) as f32 - 0.5);
                let t = i as f32 / 48_000.0;
                lp * (1.0 + (t * 11.0).sin() * (t * 4.7).sin() + (t * 2.3).sin()).max(0.0)
            })
            .collect()
    }

    /// Bluetooth speakers and screens play late, and some speakers are loud
    /// next to the mic: the echo goes there too.
    #[test]
    fn echo_is_gone_with_slow_and_with_loud_speakers() {
        let far = a_friend_talking();
        let quiet = vec![0.0; far.len()];
        let raw = VoiceEffects {
            noise: false,
            echo: false,
            auto_volume: true,
            focus: true,
        };
        let on = VoiceEffects { echo: true, ..raw };
        std::thread::scope(|s| {
            for (loud, delay) in [(0.5, 150), (0.5, 330), (4.0, 40), (4.0, 330)] {
                let (far, quiet) = (&far, &quiet);
                s.spawn(move || {
                    let was = crate::rms(&in_a_room(far, quiet, loud, delay, raw));
                    let now = crate::rms(&in_a_room(far, quiet, loud, delay, on));
                    let cut = 20.0 * (was / now.max(1e-6)).log10();
                    println!("x{loud}, {delay} ms: {cut:.0} dB quieter");
                    assert!(cut > 25.0, "x{loud}, {delay} ms: only {cut:.0} dB quieter");
                });
            }
        });
    }

    /// The talking ring goes by this: on soon after a word starts, off in
    /// the pause, and never for the other side's echo or while muted.
    #[test]
    fn talk_level_follows_the_words() {
        let settings = Arc::new(AudioSettings::default());
        settings.apply(VoiceEffects {
            noise: false,
            ..VoiceEffects::default()
        });
        let (tx, rx) = mpsc::sync_channel(1);
        let enc = {
            let settings = settings.clone();
            std::thread::spawn(move || encoder_loop(rx, SAMPLE_RATE, settings, |_, _| {}))
        };
        // Without noise removal everything counts as voice, so the levels
        // alone tell: 200 ms words with 300 ms between them.
        let mut seen = vec![];
        for i in 0..100 {
            let amp = if i % 25 < 10 { 0.1 } else { 0.0 };
            let pcm = (0..FRAME)
                .map(|k| amp * (k as f32 * 220.0 * std::f32::consts::TAU / 48_000.0).sin())
                .collect();
            tx.send(MicChunk { pcm, speaker: None }).unwrap();
            // The next send only fits once this one was taken, so what is
            // read here is at most a frame or two behind.
            std::thread::sleep(std::time::Duration::from_millis(3));
            seen.push((i % 25, settings.talk_level()));
        }
        settings.muted.store(true, Ordering::Relaxed);
        for _ in 0..3 {
            let pcm = vec![0.1; FRAME];
            tx.send(MicChunk { pcm, speaker: None }).unwrap();
        }
        drop(tx);
        enc.join().unwrap();
        assert_eq!(settings.talk_level(), 0.0, "muted");
        for (at, level) in seen.into_iter().skip(25) {
            if (4..9).contains(&at) {
                assert!(level > 0.03, "word, frame {at}: {level}");
            } else if (14..24).contains(&at) {
                assert!(level < 0.006, "pause, frame {at}: {level}");
            }
        }
    }

    /// The same without a recording, so it always runs.
    #[test]
    fn echo_is_gone_though_the_mic_opened_first() {
        let far = a_friend_talking();
        let len = far.len();
        let quiet = vec![0.0; len];
        let raw = VoiceEffects {
            noise: false,
            echo: false,
            auto_volume: true,
            focus: true,
        };
        let was = crate::rms(&on_speakers(&far, &quiet, 0.5, raw));
        let now = crate::rms(&on_speakers(
            &far,
            &quiet,
            0.5,
            VoiceEffects { echo: true, ..raw },
        ));
        let cut = 20.0 * (was / now.max(1e-6)).log10();
        assert!(cut > 30.0, "only {cut:.0} dB quieter");
    }

    /// The whole microphone path on real speech with a fan behind it,
    /// effects on and off: ZC_SPEECH_WAV=<16-bit 48 kHz wav>.
    #[test]
    #[ignore]
    fn whole_mic_path() {
        let Ok(path) = std::env::var("ZC_SPEECH_WAV") else {
            return;
        };
        let speech = read_wav(&path);
        for on in [true, false] {
            let settings = Arc::new(AudioSettings::default());
            settings.apply(VoiceEffects {
                noise: true,
                echo: on,
                auto_volume: on,
                focus: on,
            });
            let (tx, rx) = mpsc::sync_channel(speech.len() / 480 + 1);
            let mut rng = 7u32;
            for c in speech.chunks(480) {
                let c: Vec<f32> = c
                    .iter()
                    .map(|s| {
                        rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        s * 0.3 + 0.004 * ((rng >> 8) as f32 / (1 << 24) as f32 - 0.5)
                    })
                    .collect();
                tx.send(MicChunk {
                    pcm: c,
                    speaker: None,
                })
                .unwrap();
            }
            drop(tx);
            let mut packets = 0;
            let mut decoded: Vec<f32> = Vec::new();
            let mut dec = crate::opus::Decoder::new().unwrap();
            encoder_loop(rx, SAMPLE_RATE, settings.clone(), |_, p| {
                packets += 1;
                decoded.extend(dec.decode(Some(&p), false).iter().step_by(2).copied());
            });
            let peak = decoded.iter().fold(0f32, |m, v| m.max(v.abs()));
            eprintln!(
                "effects {on}: {packets} packets of {} frames, level {:.1} dBFS, peak {peak:.2}, mic gain {:+.1} dB, {} us worst",
                speech.len() / FRAME,
                20.0 * crate::rms(&decoded).max(1e-9).log10(),
                settings.auto_gain_db(),
                settings.encode_us.load(Ordering::Relaxed),
            );
        }
    }

    /// Runs speech through suppression and a gate; returns (speech frames,
    /// speech frames not sent, times sending stopped inside speech).
    fn run(speech: &[f32], gain: f32, noise: f32, rule: GateRule) -> (usize, usize, usize) {
        let mut denoise = nnnoiseless::DenoiseState::new();
        let half = nnnoiseless::FRAME_SIZE;
        let (mut sin, mut sout) = (vec![0f32; half], vec![0f32; half]);
        let peak = speech.chunks(FRAME).map(crate::rms).fold(0f32, f32::max);
        let mut gate = SoftGate::new(rule);
        let mut speechy = std::collections::VecDeque::new();
        let mut rng = 12345u32;
        let (mut total, mut missed, mut cuts) = (0, 0, 0);
        let mut sent_before = false;
        for clean in speech.as_chunks::<FRAME>().0 {
            let is_speech = crate::rms(clean) > peak * 0.05;
            let mut frame: Vec<f32> = clean
                .iter()
                .map(|s| {
                    rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    s * gain + noise * ((rng >> 8) as f32 / (1 << 24) as f32 - 0.5)
                })
                .collect();
            let mut voice = 0f32;
            for block in frame.chunks_mut(half) {
                for (d, s) in sin.iter_mut().zip(block.iter()) {
                    *d = s * 32767.0;
                }
                voice = voice.max(denoise.process_frame(&mut sout, &sin));
                for (d, s) in block.iter_mut().zip(sout.iter()) {
                    *d = s / 32767.0;
                }
            }
            speechy.push_back(is_speech);
            let Some((out, audible)) = gate.push(frame.clone(), voice, crate::rms(&frame)) else {
                continue;
            };
            let is_speech = speechy.pop_front().unwrap_or(false);
            let _ = out;
            let sent = audible;
            if is_speech {
                total += 1;
                if !sent {
                    missed += 1;
                    if sent_before {
                        cuts += 1;
                    }
                }
            }
            sent_before = sent;
        }
        (total, missed, cuts)
    }

    /// Speech-like bursts through the whole chain a call uses (soft gate,
    /// Opus with DTX, only audible packets sent, jitter buffer, decoder,
    /// volume at 200% and the limiter). The biggest step between two
    /// samples around each start and end of talking must not beat steady
    /// speech: a bigger one is a pop. (The old instant limiter scored 1.8x.)
    #[test]
    fn talk_spurt_edges_end_to_end() {
        use crate::jitter::JitterBuffer;
        use std::time::{Duration, Instant};
        let mut enc = Encoder::new(Mode::Voice, 1, VOICE_BITRATE).unwrap();
        let mut jb = JitterBuffer::new().unwrap();
        let mut gate = SoftGate::new(GATE);
        let mut mixer = crate::mixer::Mixer::default();
        // The top of the volume slider (200%).
        let gain = 7.2f32;
        let t0 = Instant::now();
        let mut out: Vec<f32> = vec![];
        let mut talking_at = vec![];
        let (burst, gap) = (30usize, 40usize); // 600 ms talk, 800 ms quiet
        let mut phase = 0f32;
        for i in 0..(burst + gap) * 5 {
            let talk = i % (burst + gap) < burst;
            if talk && i % (burst + gap) == 0 {
                talking_at.push(i);
            }
            let mut frame = vec![0f32; FRAME];
            for (j, s) in frame.iter_mut().enumerate() {
                // A voice: 140 Hz with harmonics, a little noise underneath.
                phase += 140.0 * std::f32::consts::TAU / 48_000.0;
                let noise = (((i * FRAME + j) as u32).wrapping_mul(2654435761) >> 16) as f32
                    / 65536.0
                    - 0.5;
                let v = (1..6)
                    .map(|h| (phase * h as f32).sin() / h as f32)
                    .sum::<f32>();
                // Words swell and fade over ~30 ms, as real speech does.
                let pos = (i % (burst + gap)) * FRAME + j;
                let edge = 1440.0;
                let env = if talk {
                    let from_end = (burst * FRAME - pos) as f32;
                    (pos as f32 / edge).min(from_end / edge).min(1.0)
                } else {
                    0.0
                };
                *s = 0.25 * v * env * env + 0.0005 * noise;
            }
            let level = crate::rms(&frame);
            let voice = if talk { 0.95 } else { 0.0 };
            let now = t0 + Duration::from_millis(i as u64 * 20);
            if let Some((f, audible)) = gate.push(frame, voice, level) {
                let p = enc.encode(&f).unwrap();
                if audible && p.len() > 2 {
                    jb.push_at(i as u32, p, now + Duration::from_millis(30));
                }
            }
            let mut pcm = jb
                .pull_at(now + Duration::from_millis(30))
                .unwrap_or_else(|| vec![0.0; FRAME * 2]);
            // Played at the top of the volume slider, through the limiter.
            for s in pcm.iter_mut() {
                *s *= gain;
            }
            mixer.limit_peaks(&mut pcm);
            out.extend(pcm.chunks(2).map(|c| c[0]));
        }
        let step = |a: usize, b: usize| {
            out[a.max(1)..b.min(out.len())]
                .windows(2)
                .map(|w| (w[1] - w[0]).abs())
                .fold(0f32, f32::max)
        };
        // The steadiest 100 ms: the middle of a talk spurt.
        let mid = (talking_at[1] + burst / 2 + 8) * FRAME;
        let steady = step(mid, mid + 5 * FRAME);
        // Where sound begins and ends in what was played.
        let loud: Vec<bool> = out
            .chunks(FRAME / 4)
            .map(|c| crate::rms(c) > 0.003)
            .collect();
        let mut worst = 0f32;
        for k in 1..loud.len() {
            if loud[k] != loud[k - 1] {
                let at = k * FRAME / 4;
                let s = step(at.saturating_sub(FRAME), at + FRAME);
                eprintln!(
                    "{} at {:.3}s: biggest step {:.4} (steady {:.4})",
                    if loud[k] { "start" } else { "stop " },
                    at as f32 / 48_000.0,
                    s,
                    steady
                );
                worst = worst.max(s / steady);
            }
        }
        eprintln!("worst edge vs steady: {worst:.2}x");
        assert!(
            worst < 1.2,
            "a talk-spurt edge jumps {worst:.2}x harder than speech"
        );
    }

    /// However talking starts and stops (single frames, rapid toggling,
    /// speech returning in the middle of a fade-out), the gate's gain never
    /// moves faster than a full swing in 2 ms: no edge is hard enough to
    /// click. Constant input makes the output the gain itself.
    #[test]
    fn gate_gain_never_moves_faster_than_two_ms() {
        let mut rng = 11u32;
        let mut rand = move || {
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (rng >> 8) as f32 / (1 << 24) as f32
        };
        for (hold, talk) in [
            (3.0, 3.0),
            (10.0, 6.0),
            (1.5, 1.5),
            (30.0, 15.0),
            (6.0, 40.0),
        ] {
            let mut g = SoftGate::new(GATE);
            let mut out: Vec<f32> = vec![];
            let (mut on, mut left) = (false, 5);
            for _ in 0..6_000 {
                if left == 0 {
                    on = !on;
                    let mean = if on { talk } else { hold };
                    left = 1 + (-(1.0 - rand()).ln() * mean) as usize;
                }
                left -= 1;
                let (v, l) = if on { (0.95, 0.2) } else { (0.0, 0.0) };
                if let Some((f, _)) = g.push(vec![1.0; FRAME], v, l) {
                    out.extend(f);
                }
            }
            let step = out
                .windows(2)
                .map(|w| (w[1] - w[0]).abs())
                .fold(0f32, f32::max);
            // A full-scale swing in 96 samples (2 ms) would be 1/96 a sample.
            assert!(
                step <= 1.0 / 96.0,
                "hold {hold} talk {talk}: gain moved {step} in one sample ({:.1} ms for a full swing)",
                1.0 / step / 48.0
            );
            assert!(out.iter().any(|s| *s > 0.99), "the gate never opened");
        }
    }

    #[test]
    fn unmuting_mid_word_fades_in() {
        let mut gate = SoftGate::new(GATE);
        let loud = vec![0.3f32; FRAME];
        let first = (0..10)
            .find_map(|_| gate.push(loud.clone(), 0.95, 0.3))
            .unwrap();
        assert!(first.1);
        assert!(first.0[0].abs() < 0.01, "starts at {}", first.0[0]);
        assert!(first.0[FRAME - 1] > 0.25);
    }

    #[test]
    fn a_click_does_not_open_the_gate_but_a_word_does() {
        let mut g = SoftGate::new(GATE);
        let mut sent = Vec::new();
        // Quiet, a click spread over two frames, quiet, then a word.
        for i in 0..60 {
            let loud = (10..12).contains(&i) || (30..45).contains(&i);
            let (v, level) = if loud { (0.1, 0.05) } else { (0.0, 0.0) };
            if let Some((_, audible)) = g.push(vec![0.2; 8], v, level) {
                sent.push(audible);
            }
        }
        // Output runs LOOKAHEAD frames behind its input.
        let first = sent.iter().position(|&a| a).unwrap();
        assert!(first > 12, "the click opened the gate at {first}");
        // The word's own first frame is at full level, with a fade before it.
        assert!((30 - LOOKAHEAD..30).contains(&first), "opened at {first}");
    }

    #[test]
    fn soft_gate_fades_in_before_speech_and_out_after() {
        let rule = GateRule {
            hangover: 2,
            lookahead: 4,
            fade_out: 4,
            onset: 1,
            ..GATE
        };
        let mut g = SoftGate::new(rule);
        // 10 quiet frames, 3 of speech, 12 quiet; all samples at 1.0.
        let talk = |i: usize| (10..13).contains(&i);
        let mut gains = Vec::new();
        for i in 0..25 {
            let v = if talk(i) { 1.0 } else { 0.0 };
            if let Some((f, audible)) = g.push(vec![1.0; 8], v, 0.0) {
                gains.push((f[0], f[7], audible));
            }
        }
        // Output runs 4 frames behind: output k is input k.
        assert!(gains[..6].iter().all(|g| !g.2), "{gains:?}");
        // Frames 6..10 ramp up from silence, strictly rising.
        let ramp: Vec<f32> = gains[6..10].iter().map(|g| g.0).collect();
        assert!(ramp.windows(2).all(|w| w[0] < w[1]), "{ramp:?}");
        assert!(gains[6].0 < 0.05 && gains[9].1 > 0.5, "{gains:?}");
        // Speech and the hangover at full level, then a fade to silence.
        assert!(gains[9].1 > 0.9, "{gains:?}");
        assert!(
            gains[10..15].iter().all(|g| g.0 == 1.0 && g.1 == 1.0),
            "{gains:?}"
        );
        assert!(gains[15].0 > gains[18].0 && gains[18].2, "{gains:?}");
        assert!(!gains[20].2, "{gains:?}");
    }

    /// What the mic path keeps of quiet word endings and how much room is
    /// left between words, on real speech with a fan behind it (no
    /// network). Per 20 ms frame, output level against the clean input's:
    /// "tails" is the quiet speech frames relative to loud ones (1.0 = kept
    /// as is), "pause" the level between words against loud speech.
    /// ZC_SPEECH_WAV=<wav>.
    #[test]
    #[ignore]
    fn quiet_tails_and_pauses() {
        let Ok(path) = std::env::var("ZC_SPEECH_WAV") else {
            return;
        };
        let speech = read_wav(&path);
        for (fan, gain) in [(0.004f32, 0.3f32), (0.02, 0.3), (0.06, 0.3), (0.02, 0.1)] {
            let sent = send_speech(&speech, VoiceEffects::default(), fan, gain);
            let mut dec = crate::opus::Decoder::new().unwrap();
            let frames = speech.len() / FRAME;
            let mut out = vec![0f32; frames * FRAME];
            // The mic path runs LOOKAHEAD frames behind.
            for (seq, p) in &sent {
                let i = (*seq as usize).saturating_sub(1 + LOOKAHEAD);
                if i < frames {
                    let pcm: Vec<f32> = dec
                        .decode(Some(p), false)
                        .iter()
                        .step_by(2)
                        .copied()
                        .collect();
                    out[i * FRAME..i * FRAME + FRAME.min(pcm.len())]
                        .copy_from_slice(&pcm[..FRAME.min(pcm.len())]);
                }
            }
            let (mut loud, mut tail, mut pause) = (vec![], vec![], vec![]);
            for i in 0..frames {
                let r = crate::rms(&speech[i * FRAME..(i + 1) * FRAME]) * gain;
                let o = crate::rms(&out[i * FRAME..(i + 1) * FRAME]);
                if r > 0.03 {
                    loud.push(o / r);
                } else if (0.002..0.01).contains(&r) {
                    tail.push(o / r);
                } else if r < 0.0005 {
                    pause.push(o);
                }
            }
            let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len().max(1) as f32;
            let l = mean(&loud);
            println!(
                "fan {fan:<5} voice x{gain}: tails {:.2} ({} frames), pause {:.1} dB re loud speech ({} frames)",
                mean(&tail) / l,
                tail.len(),
                20.0 * (mean(&pause) / (l * 0.03 * gain.max(0.01)).max(1e-9))
                    .max(1e-9)
                    .log10(),
                pause.len()
            );
        }
    }

    /// Compares gate rules on real speech: ZC_SPEECH_WAV=<16-bit 48 kHz wav>.
    #[test]
    #[ignore]
    fn gate_on_speech() {
        let Ok(path) = std::env::var("ZC_SPEECH_WAV") else {
            return;
        };
        let speech = read_wav(&path);
        let rules = [
            (
                "1.0.2",
                GateRule {
                    level: 0.0,
                    hangover: 20,
                    lookahead: 3,
                    fade_out: 1,
                    ..GATE
                },
            ),
            (
                "1.0.6",
                GateRule {
                    onset: 1,
                    lookahead: 4,
                    ..GATE
                },
            ),
            ("now", GATE),
        ];
        for (gain, noise) in [(1.0, 0.0), (0.3, 0.002), (0.1, 0.004), (0.05, 0.004)] {
            for (name, rule) in rules {
                let (total, missed, cuts) = run(&speech, gain, noise, rule);
                println!(
                    "gain {gain:<4} noise {noise:<5} {name:<15} missed {missed:>3}/{total} ({:.1}%) cuts {cuts}",
                    missed as f32 * 100.0 / total as f32
                );
            }
        }
    }
}
