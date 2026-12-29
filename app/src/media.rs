//! Real-time media: voice calls, screen sharing, the radio and file
//! transfers.
//!
//! Who is in voice, who shares a screen and the radio queue are signalled
//! through encrypted group messages (see `app.rs`). The media itself goes
//! straight between members over QUIC, whose keys are bound to their
//! identities (see zc-net), so it is end-to-end encrypted without relays or
//! servers in the middle.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::PoisonError;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use zc_core::{GroupId, PeerId};
use zc_files::{FileId, Vault};
use zc_net::{Bytes, Node, RecvStream};
use zc_video::Quality;
use zc_voice::spectrum;
use zc_voice::tune::{STEREO, STEREO_LEAST, sound_only};
use zc_voice::{Audio, AudioSettings, Mixer, TrackKey, TrackKind};

use crate::AppResult;
use crate::flight::{Flight, LATE_FRAMES, RateControl};

const KIND_VOICE: u8 = 1;
const KIND_RADIO: u8 = 2;
const KIND_KEYFRAME: u8 = 3;
/// Voice with copies of the previous frames in front, for links that lose
/// packets: `count`, then per copy a 2-byte length and the packet, oldest
/// first, then the current packet.
const KIND_VOICE_RED: u8 = 4;
/// A listener's report to a speaker: lost packets per thousand (2 bytes).
const KIND_REPORT: u8 = 5;
/// The sound of a screen share (Opus music), to its viewers.
const KIND_SCREEN_AUDIO: u8 = 6;
/// The same for someone's second and later streams: the payload starts with
/// the stream's number. Older versions ignore it.
const KIND_SLOT_AUDIO: u8 = 7;
/// LAN play: an IP packet, or nothing, meaning "I'm on the LAN". Older
/// versions ignore it.
const KIND_LAN: u8 = 8;
/// Copies of earlier frames carried at most.
const MAX_REDUNDANCY: usize = 2;
/// How often listeners report.
const REPORT_EVERY: Duration = Duration::from_secs(1);
/// A run of missing sequence numbers longer than this is a pause in speech
/// (the voice gate closing between words), not loss. The sender counts
/// every 20 ms frame, sent or not, so a pause shows as a gap; only short
/// holes (a few frames) are plausibly dropped packets.
const LOSS_RUN_MAX: u32 = 3;
/// No voice packet for this long ends a burst of speech: the loss window is
/// dropped rather than reported.
const SPEECH_SILENCE: Duration = Duration::from_millis(300);
/// A loss figure older than this is stale (nobody has been talking) and is
/// no longer shown or acted on.
const LOSS_STALE: Duration = Duration::from_secs(3);
/// kind (1) + group tag (4) + sequence number (4).
const AUDIO_HEADER: usize = 9;
/// group tag (4) + sequence number (4) + keyframe flag (1).
const FRAME_HEADER: usize = 9;
/// Frames queued per viewer before we skip to the next keyframe. Picture
/// quality comes before delay for screens: a second of slack rides out a
/// slow patch without dropping frames.
const VIEWER_QUEUE: usize = 30;
/// Over this many frames queued (0.2 s), a viewer's link is behind and the
/// bitrate steps down, keeping the frame rate instead of dropping frames.
const QUEUE_BACKOFF: usize = 6;
/// Loudest a volume slider goes: 200% (the slider's 4, where 2 is 100%).
/// Volumes are kept as slider positions (1.0 = 100%); [`loudness`] turns
/// one into the gain applied.
pub const MAX_GAIN: f32 = 2.0;
/// Hearing follows roughly amplitude^0.6, so a gain of position^2.85 makes
/// 150% sound about twice as loud (+10 dB), 200% about three times (+17 dB)
/// and 70% about half (-9 dB), with 100% unchanged: the slider moves evenly
/// by ear. The mixer's limiter keeps the loud end from clipping.
const LOUDNESS_CURVE: f32 = 2.85;

/// The gain for a volume slider position (1.0 = 100%).
pub fn loudness(position: f32) -> f32 {
    position.clamp(0.0, MAX_GAIN).powf(LOUDNESS_CURVE)
}

fn encode_peer(peer: &[u8; 32]) -> String {
    peer.iter().map(|b| format!("{b:02x}")).collect()
}

fn decode_peer(value: &str) -> Option<[u8; 32]> {
    if value.len() != 64 || !value.is_ascii() {
        return None;
    }
    let mut peer = [0; 32];
    for (i, byte) in peer.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(peer)
}
const KEYFRAME_INTERVAL: Duration = Duration::from_secs(1);

/// Four bytes of the group id, so packets for another group are dropped.
/// A screen frame as it goes on the wire (for tests).
#[cfg(test)]
pub(crate) fn frame_packet(g: GroupId, seq: u32, data: &[u8]) -> Vec<u8> {
    let mut b = gtag(g).to_vec();
    b.extend_from_slice(&seq.to_le_bytes());
    b.push(1);
    b.extend_from_slice(data);
    b
}

#[cfg(test)]
impl MediaShared {
    pub(crate) fn frames_received(&self) -> u64 {
        self.first_stream()
            .map_or(0, |s| s.stats.received.load(Ordering::Relaxed))
    }

    pub(crate) fn frames_received_of(&self, id: impl Into<StreamId>) -> u64 {
        self.stream(id.into())
            .map_or(0, |s| s.stats.received.load(Ordering::Relaxed))
    }
}

fn gtag(g: GroupId) -> [u8; 4] {
    [g.0[0], g.0[1], g.0[2], g.0[3]]
}

fn audio_packet(kind: u8, g: GroupId, seq: u32, payload: &[u8]) -> Bytes {
    let mut b = Vec::with_capacity(AUDIO_HEADER + payload.len());
    b.push(kind);
    b.extend_from_slice(&gtag(g));
    b.extend_from_slice(&seq.to_le_bytes());
    b.extend_from_slice(payload);
    Bytes::from(b)
}

pub(crate) fn lan_packet(g: GroupId, packet: &[u8]) -> Bytes {
    audio_packet(KIND_LAN, g, 0, packet)
}

/// Copies to send a listener, from the loss they report (per thousand).
/// Measured in the voice simulator: one copy roughly halves breaks on a
/// lossy link, two copies halve them again.
fn redundancy_for(loss_permille: u16) -> usize {
    match loss_permille {
        0..=7 => 0,
        8..=35 => 1,
        _ => 2,
    }
}

fn red_packet(g: GroupId, seq: u32, recent: &[Vec<u8>], current: &[u8]) -> Bytes {
    let mut payload =
        Vec::with_capacity(1 + current.len() + recent.iter().map(|p| p.len() + 2).sum::<usize>());
    payload.push(recent.len() as u8);
    for p in recent {
        payload.extend_from_slice(&(p.len() as u16).to_le_bytes());
        payload.extend_from_slice(p);
    }
    payload.extend_from_slice(current);
    audio_packet(KIND_VOICE_RED, g, seq, &payload)
}

/// Splits a redundant voice packet into (seq, packet) pairs, oldest first.
fn split_red(seq: u32, payload: &[u8]) -> Option<Vec<(u32, &[u8])>> {
    let (&count, mut rest) = payload.split_first()?;
    let count = count as usize;
    if count > MAX_REDUNDANCY {
        return None;
    }
    let mut out = Vec::with_capacity(count + 1);
    for k in (1..=count).rev() {
        if rest.len() < 2 {
            return None;
        }
        let len = u16::from_le_bytes([rest[0], rest[1]]) as usize;
        rest = &rest[2..];
        if rest.len() < len {
            return None;
        }
        out.push((seq.wrapping_sub(k as u32), &rest[..len]));
        rest = &rest[len..];
    }
    out.push((seq, rest));
    Some(out)
}

/// Counts what arrives from one speaker, to report loss back.
#[derive(Default)]
struct Reception {
    last_seq: Option<u32>,
    expected: u32,
    lost: u32,
    since: Option<Instant>,
    last_at: Option<Instant>,
}

impl Reception {
    /// Notes packet `seq` (its own, not a copy); returns loss per thousand
    /// when a report is due.
    fn note(&mut self, seq: u32) -> Option<u16> {
        let now = Instant::now();
        // After a silence the old window means nothing: start afresh.
        if self.last_at.is_some_and(|t| now - t > SPEECH_SILENCE) {
            self.expected = 0;
            self.lost = 0;
            self.since = None;
            self.last_seq = None;
        }
        self.last_at = Some(now);
        match self.last_seq {
            Some(last) if seq > last => {
                let gap = seq - last;
                if gap - 1 <= LOSS_RUN_MAX {
                    self.expected += gap;
                    self.lost += gap - 1;
                } else {
                    self.expected += 1;
                }
                self.last_seq = Some(seq);
            }
            Some(_) => {
                // Arrived after a later one: it was counted lost, it wasn't.
                self.lost = self.lost.saturating_sub(1);
            }
            None => {
                self.expected += 1;
                self.last_seq = Some(seq);
            }
        }
        let since = *self.since.get_or_insert_with(Instant::now);
        if since.elapsed() < REPORT_EVERY || self.expected < 10 {
            return None;
        }
        let permille = (self.lost as u64 * 1000 / self.expected.max(1) as u64).min(1000) as u16;
        self.expected = 0;
        self.lost = 0;
        self.since = Some(Instant::now());
        Some(permille)
    }
}

/// A member's connection as the voice list shows it.
#[derive(Clone, Copy, Debug)]
pub struct Link {
    pub rtt_ms: f32,
    /// Direct, or through a relay server.
    pub direct: bool,
    /// Percent of their voice packets lost on the way, once they've spoken.
    pub loss: Option<f32>,
}

impl Link {
    /// 0 (poor) to 3 (great), as signal bars.
    pub fn bars(&self) -> u8 {
        let loss = self.loss.unwrap_or(0.0);
        match (self.rtt_ms, loss) {
            (r, l) if r < 80.0 && l < 1.0 => 3,
            (r, l) if r < 160.0 && l < 4.0 => 2,
            (r, l) if r < 300.0 && l < 10.0 => 1,
            _ => 0,
        }
    }
}

/// Work that finishes in the background and needs the app's attention.
pub enum Internal {
    LocalPreviewEnded(Option<String>),
    RadioFetched {
        group: GroupId,
        url: String,
        result: Result<zc_radio::Fetched, String>,
    },
    RadioEnded {
        group: GroupId,
        error: Option<String>,
    },
    FileReceived {
        id: FileId,
        result: Result<(), String>,
    },
    FileProgress {
        id: FileId,
        done: u32,
        total: u32,
        sources: u32,
    },
    /// A member asks us for a file's pieces; the app checks they may.
    FileWant {
        from: PeerId,
        group: GroupId,
        id: FileId,
        manifest: bool,
        pieces: Vec<u32>,
    },
    /// Screen sharing stopped by itself (say, the window was closed).
    ShareEnded {
        id: u64,
        reason: String,
    },
}

/// What the window reads many times a second, without going through the
/// app: talk levels, the latest video frame, and the call controls.
pub struct MediaShared {
    node: Node,
    pub lan: Arc<crate::lan::Lan>,
    mixer: Mutex<Option<Arc<Mutex<Mixer>>>>,
    audio: Mutex<Option<Arc<AudioSettings>>>,
    call_group: Mutex<Option<GroupId>>,
    /// The watched streams, in the order started.
    streams: Mutex<Vec<Arc<Stream>>>,
    /// Numbers frames across all streams, so a change of stream shows too.
    video_gen: AtomicU64,
    /// Streams given a volume of their own.
    stream_volumes: Mutex<HashMap<StreamId, f32>>,
    muted: AtomicBool,
    deafened: AtomicBool,
    /// The watched stream's sound is off (deafen leaves it alone).
    stream_muted: AtomicBool,
    /// Loudness of the join, leave and message sounds (f32 bits, 1 = 100%).
    cue_volume: AtomicU32,
    /// For tests: the join (true) and leave cues asked for.
    #[cfg(test)]
    pub(crate) chimes: Mutex<Vec<bool>>,
    local_previewing: AtomicBool,
    /// Position and length (ms) of the file playing on this PC.
    preview_progress: Mutex<Option<(Arc<AtomicU64>, Arc<AtomicU64>)>>,
    /// The microphone and speakers picked in settings.
    devices: Mutex<zc_voice::DeviceChoice>,
    /// Where the audio choices are kept between runs.
    prefs: Mutex<Option<std::path::PathBuf>>,
    /// File transfer speed limits (saved with the audio choices).
    speed: Mutex<crate::transfer::SpeedLimits>,
    /// Microphone clean-up (saved with the audio choices).
    effects: Mutex<zc_voice::VoiceEffects>,
    voice_volume: AtomicU32,
    radio_volume: AtomicU32,
    screen_volume: AtomicU32,
    /// Per-person voice volume, saved by peer id.
    peer_voice_volumes: Mutex<HashMap<[u8; 32], f32>>,
    /// Where each voice sits in the stereo picture, per group.
    voice_pans: Mutex<HashMap<GroupId, HashMap<[u8; 32], f32>>>,
    repaint: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// Our own outgoing streams.
    outs: Mutex<Vec<Arc<OutInfo>>>,
    /// How much of each speaker's voice we lose, per thousand.
    loss: Mutex<HashMap<[u8; 32], (u16, Instant)>>,
    /// The counters a second ago, to turn them into rates.
    diag_prev: Mutex<Option<(Instant, Counters)>>,
    /// Graphs and byte totals for the stats panel, and its own rate base.
    stat_hist: Mutex<crate::stats::History>,
    stat_prev: Mutex<Option<(Instant, Counters)>>,
}

/// How the slowest viewer's link stands, for the diagnostics.
#[derive(Default)]
struct SendLink {
    /// The quality's own bitrate, in bits a second.
    nominal: AtomicU32,
    /// Bitrate now, in thousandths of that.
    rate: AtomicU32,
    /// What the link was seen to carry, in the same unit (0: not known).
    limit: AtomicU32,
    /// Frames sent and not acknowledged yet, and the overdue ones.
    in_flight: AtomicU32,
    late: AtomicU32,
    /// The quickest acknowledgement lately, in milliseconds.
    ack_ms: AtomicU32,
    /// How long the oldest frame still on its way has been out.
    oldest_ms: AtomicU32,
    /// Viewers' queues that overflowed (the picture jumped to a keyframe).
    resets: AtomicU64,
}

/// One watched share: its newest picture and what happens to it.
struct Stream {
    id: StreamId,
    video: Mutex<Option<(u64, Arc<zc_video::Image>)>>,
    /// When the last second's frames arrived.
    frame_times: Mutex<std::collections::VecDeque<Instant>>,
    stats: VideoStats,
}

impl Stream {
    fn new(id: StreamId) -> Self {
        Self {
            id,
            video: Mutex::new(None),
            frame_times: Mutex::default(),
            stats: VideoStats::default(),
        }
    }

    fn fps(&self) -> usize {
        let mut t = self
            .frame_times
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while t
            .front()
            .is_some_and(|f| f.elapsed() > Duration::from_secs(1))
        {
            t.pop_front();
        }
        t.len()
    }
}

/// Counters for a screen we watch.
#[derive(Default)]
pub struct VideoStats {
    received: AtomicU64,
    bytes: AtomicU64,
    /// Frames that arrived while the decoder was still full.
    dropped: AtomicU64,
    decoded: AtomicU64,
    decode_us: AtomicU64,
    shown: AtomicU64,
}

impl VideoStats {
    fn received(&self, len: usize) {
        self.received.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(len as u64, Ordering::Relaxed);
    }
}

/// Every counter the diagnostics panel turns into a per-second rate.
#[derive(Clone, Copy, Default)]
struct Counters {
    received: u64,
    bytes: u64,
    dropped: u64,
    decoded: u64,
    shown: u64,
    /// Our own streams, by number.
    out: [OutCounters; MAX_SHARES],
    voice: zc_voice::JitterStats,
    underruns: u64,
    overruns: u64,
}

#[derive(Clone, Copy, Default)]
struct OutCounters {
    captured: u64,
    unchanged: u64,
    skipped: u64,
    encoded: u64,
}

impl MediaShared {
    fn new(node: Node) -> Arc<Self> {
        Arc::new(Self {
            lan: crate::lan::Lan::new(node.clone()),
            node,
            mixer: Mutex::new(None),
            audio: Mutex::new(None),
            call_group: Mutex::new(None),
            streams: Mutex::default(),
            video_gen: AtomicU64::new(0),
            stream_volumes: Mutex::default(),
            muted: AtomicBool::new(false),
            deafened: AtomicBool::new(false),
            stream_muted: AtomicBool::new(false),
            // Tests join calls: not a sound from them.
            #[cfg(test)]
            chimes: Mutex::default(),
            cue_volume: AtomicU32::new(if cfg!(test) { 0f32 } else { 1.0 }.to_bits()),
            local_previewing: AtomicBool::new(false),
            preview_progress: Mutex::new(None),
            devices: Mutex::new(Default::default()),
            prefs: Mutex::new(None),
            speed: Mutex::new(Default::default()),
            effects: Mutex::new(Default::default()),
            voice_volume: AtomicU32::new(1.0f32.to_bits()),
            radio_volume: AtomicU32::new(0.6f32.to_bits()),
            screen_volume: AtomicU32::new(1.0f32.to_bits()),
            peer_voice_volumes: Mutex::new(HashMap::new()),
            voice_pans: Mutex::new(HashMap::new()),
            repaint: Mutex::new(None),
            outs: Mutex::default(),
            loss: Mutex::new(HashMap::new()),
            diag_prev: Mutex::new(None),
            stat_hist: Mutex::default(),
            stat_prev: Mutex::new(None),
        })
    }

    fn counters(&self) -> Counters {
        let mut c = Counters::default();
        if let Some(s) = self.first_stream() {
            let v = &s.stats;
            c.received = v.received.load(Ordering::Relaxed);
            c.bytes = v.bytes.load(Ordering::Relaxed);
            c.dropped = v.dropped.load(Ordering::Relaxed);
            c.decoded = v.decoded.load(Ordering::Relaxed);
            c.shown = v.shown.load(Ordering::Relaxed);
        }
        for o in self
            .outs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            let s = &o.stats;
            c.out[o.slot as usize] = OutCounters {
                captured: s.captured.load(Ordering::Relaxed),
                unchanged: s.unchanged.load(Ordering::Relaxed),
                skipped: s.dropped.load(Ordering::Relaxed),
                encoded: s.encoded.load(Ordering::Relaxed),
            };
        }
        if let Some(m) = self
            .mixer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            c.voice = m.lock().unwrap_or_else(PoisonError::into_inner).stats();
        }
        if let Some(a) = &*self.audio.lock().unwrap_or_else(PoisonError::into_inner) {
            c.underruns = a.underruns.load(Ordering::Relaxed);
            c.overruns = a.overruns.load(Ordering::Relaxed);
        }
        c
    }

    /// Live numbers for the diagnostics panel: (section, line) pairs.
    /// Rates are over the last second or so.
    pub fn diagnostics(&self) -> Vec<(&'static str, String)> {
        let now = Instant::now();
        let cur = self.counters();
        let (dt, prev) = {
            let mut p = self
                .diag_prev
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let (at, prev) = p.get_or_insert((now, cur));
            let dt = now.duration_since(*at).as_secs_f64();
            let out = (dt, *prev);
            if dt >= 1.0 {
                *p = Some((now, cur));
            }
            out
        };
        let rate = |a: u64, b: u64| {
            if dt < 0.05 {
                0.0
            } else {
                a.saturating_sub(b) as f64 / dt
            }
        };
        let mut out = vec![];
        for o in self
            .outs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            let s = &o.stats;
            let (cur, prev) = (cur.out[o.slot as usize], prev.out[o.slot as usize]);
            let us = |c: &AtomicU64| c.load(Ordering::Relaxed) as f64 / 1000.0;
            out.push((
                "Your stream",
                format!(
                    "{}: {:.0} captured, {:.0} sent a second ({:.0} unchanged, {:.0} too late)",
                    o.name,
                    rate(cur.captured, prev.captured),
                    rate(cur.encoded, prev.encoded),
                    rate(cur.unchanged, prev.unchanged),
                    rate(cur.skipped, prev.skipped),
                ),
            ));
            out.push((
                "Your stream",
                format!(
                    "{}p, scaling {:.1} ms, encoding {:.1} ms a frame",
                    s.height.load(Ordering::Relaxed),
                    us(&s.convert_us),
                    us(&s.encode_us),
                ),
            ));
            out.push((
                "Your stream",
                format!(
                    "Encoder: {}",
                    s.encoder.lock().unwrap_or_else(PoisonError::into_inner)
                ),
            ));
            let l = &o.link;
            let nominal = l.nominal.load(Ordering::Relaxed) as f64;
            let rate = l.rate.load(Ordering::Relaxed);
            let limit = l.limit.load(Ordering::Relaxed);
            out.push((
                "Your stream",
                format!(
                    "sending {:.1} Mbit/s{}, {} on their way ({} late, oldest {} ms), quickest answer {} ms, {} restarts from a keyframe",
                    nominal * rate as f64 / 1000.0 / 1e6,
                    if limit > 0 {
                        format!(" (the link carried about {:.1})", nominal * limit as f64 / 1000.0 / 1e6)
                    } else {
                        String::new()
                    },
                    l.in_flight.load(Ordering::Relaxed),
                    l.late.load(Ordering::Relaxed),
                    l.oldest_ms.load(Ordering::Relaxed),
                    l.ack_ms.load(Ordering::Relaxed),
                    l.resets.load(Ordering::Relaxed),
                ),
            ));
        }
        if let Some(s) = self.first_stream()
            && s.video
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some()
        {
            out.push((
                "Watching",
                format!(
                    "{:.0} received, {:.0} decoded, {:.0} shown a second, {:.1} Mbit/s",
                    rate(cur.received, prev.received),
                    rate(cur.decoded, prev.decoded),
                    rate(cur.shown, prev.shown),
                    rate(cur.bytes, prev.bytes) * 8.0 / 1e6,
                ),
            ));
            out.push((
                "Watching",
                format!(
                    "decoding {:.1} ms a frame, {:.0} dropped a second",
                    s.stats.decode_us.load(Ordering::Relaxed) as f64 / 1000.0,
                    rate(cur.dropped, prev.dropped),
                ),
            ));
        }
        if self
            .mixer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
        {
            let (v, p) = (cur.voice, prev.voice);
            out.push((
                "Voice",
                format!(
                    "a second: {:.0} played, {:.0} rebuilt, {:.0} guessed, {:.0} late, {:.0} trimmed",
                    rate(v.played, p.played),
                    rate(v.fec, p.fec),
                    rate(v.concealed, p.concealed),
                    rate(v.late, p.late),
                    rate(v.skipped, p.skipped),
                ),
            ));
            let delay = self
                .mixer
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
                .map(|m| m.lock().unwrap_or_else(PoisonError::into_inner).delay_ms())
                .unwrap_or(0);
            let audio = self
                .audio
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let enc = audio
                .as_ref()
                .map(|a| a.encode_us.load(Ordering::Relaxed))
                .unwrap_or(0);
            if let Some(a) = &audio {
                let e = self.effects();
                let echo = if e.echo {
                    format!(
                        "echo {:.0} dB quieter ({} ms back)",
                        a.echo_cut.load(Ordering::Relaxed) as f32 / 10.0,
                        a.echo_delay_ms.load(Ordering::Relaxed)
                    )
                } else {
                    "echo removal off".into()
                };
                let gain = if e.auto_volume {
                    format!("mic turned {:+.1} dB", a.auto_gain_db())
                } else {
                    "automatic volume off".into()
                };
                out.push(("Voice", format!("{echo}, {gain}")));
            }
            out.push((
                "Voice",
                format!(
                    "buffer {delay} ms, mic processing {:.1} ms at worst, speaker gaps {}, mic overflows {}",
                    enc as f64 / 1000.0,
                    cur.underruns,
                    cur.overruns,
                ),
            ));
        }
        out
    }

    /// The numbers for the stats panel; call about twice a second.
    /// `names` are the group's members.
    pub fn stats(&self, names: &[([u8; 32], String)]) -> crate::stats::Stats {
        use crate::stats::*;
        let now = Instant::now();
        let cur = self.counters();
        let (dt, prev) = {
            let mut p = self
                .stat_prev
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let (at, prev) = p.get_or_insert((now, cur));
            let out = (now.duration_since(*at).as_secs_f64(), *prev);
            if out.0 >= 0.4 {
                *p = Some((now, cur));
            }
            out
        };
        let rate = |a: u64, b: u64| {
            if dt < 0.05 {
                0.0
            } else {
                a.saturating_sub(b) as f64 / dt
            }
        };
        let name_of = |k: &[u8; 32]| {
            names
                .iter()
                .find(|(n, _)| n == k)
                .map_or_else(|| "someone".to_string(), |(_, n)| n.clone())
        };
        let mut out = Stats::default();
        {
            let mut h = self
                .stat_hist
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for (key, name) in names {
                let Some(info) = self.node.link(&PeerId(*key)) else {
                    continue;
                };
                let rtt = info.rtt.as_secs_f32() * 1000.0;
                let (rtt_history, path_changes) = h.note_peer(now, *key, rtt, info.direct);
                out.peers.push(PeerStat {
                    name: name.clone(),
                    key: *key,
                    direct: info.direct,
                    relay: info.relay,
                    rtt_ms: rtt,
                    rtt_history,
                    path_changes,
                });
            }
            let conns: Vec<([u8; 32], u64, u64)> = self
                .node
                .traffic()
                .into_iter()
                .map(|(p, tx, rx)| (p.0, tx, rx))
                .collect();
            out.totals = h.note_traffic(now, &conns);
            out.around_vpn = self.node.around().is_some();
        }
        if let Some(m) = self
            .mixer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            for (k, j, delay) in m
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .track_stats()
            {
                out.speakers.push(SpeakerStat {
                    name: name_of(&k.peer),
                    loss: self.link(&k.peer).and_then(|l| l.loss),
                    delay_ms: delay,
                    played: j.played,
                    fec: j.fec,
                    dred: j.dred,
                    concealed: j.concealed,
                });
            }
        }
        if let Some(a) = &*self.audio.lock().unwrap_or_else(PoisonError::into_inner) {
            out.voice = MyVoice {
                in_call: self
                    .call_group
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .is_some(),
                level: a.mic_level(),
                gate_open_pct: a.gate_open.load(Ordering::Relaxed) as f32 / 10.0,
                tier: zc_voice::tune::Tier::from_index(a.tier.load(Ordering::Relaxed)).name(),
                bitrate: a.enc_bitrate.load(Ordering::Relaxed),
                fec: a.enc_fec.load(Ordering::Relaxed),
                dred_ms: a.enc_dred.load(Ordering::Relaxed),
                worst_loss_pct: a.net_loss.load(Ordering::Relaxed) as f32 / 10.0,
                worst_rtt_ms: a.net_rtt_ms.load(Ordering::Relaxed),
            };
        }
        for o in self
            .outs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            let s = &o.stats;
            let (cur, prev) = (cur.out[o.slot as usize], prev.out[o.slot as usize]);
            let l = &o.link;
            let nominal = l.nominal.load(Ordering::Relaxed) as f64;
            let limit = l.limit.load(Ordering::Relaxed);
            out.streams_out.push(StreamOut {
                name: o.name.clone(),
                sound_only: o.quality.is_none(),
                sound_kbps: o.sound_bitrate.load(Ordering::Relaxed) / 1000,
                height: s.height.load(Ordering::Relaxed),
                fps: rate(cur.encoded, prev.encoded),
                bitrate_mbit: nominal * l.rate.load(Ordering::Relaxed) as f64 / 1000.0 / 1e6,
                encoder: s
                    .encoder
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone(),
                dropped_per_s: rate(cur.skipped, prev.skipped),
                late_frames: l.late.load(Ordering::Relaxed),
                limit_mbit: (limit > 0).then(|| nominal * limit as f64 / 1000.0 / 1e6),
                draining: l.late.load(Ordering::Relaxed) > 0,
                viewers: o
                    .viewers
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .len(),
            });
        }
        if let Some(s) = self.first_stream()
            && let Some((_, img)) = &*s.video.lock().unwrap_or_else(PoisonError::into_inner)
        {
            out.stream_in = Some(StreamIn {
                width: img.width,
                height: img.height,
                fps: rate(cur.received, prev.received),
                shown_fps: rate(cur.shown, prev.shown),
                mbit: rate(cur.bytes, prev.bytes) * 8.0 / 1e6,
                dropped_per_s: rate(cur.dropped, prev.dropped),
                decode_ms: s.stats.decode_us.load(Ordering::Relaxed) as f64 / 1000.0,
            });
        }
        out
    }

    fn set_loss(&self, peer: PeerId, permille: u16) {
        self.loss
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(peer.0, (permille, Instant::now()));
    }

    /// How a member is reached and how their voice arrives.
    pub fn link(&self, key: &[u8; 32]) -> Option<Link> {
        let peer = PeerId(*key);
        let info = self.node.link(&peer)?;
        Some(Link {
            rtt_ms: info.rtt.as_secs_f32() * 1000.0,
            direct: info.direct,
            loss: self
                .loss
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(key)
                .filter(|(_, at)| at.elapsed() < LOSS_STALE)
                .map(|(v, _)| *v as f32 / 10.0),
        })
    }

    /// The window registers how to wake itself when a video frame arrives.
    pub fn set_repaint(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.repaint.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(f));
    }

    fn repaint(&self) {
        if let Some(f) = &*self.repaint.lock().unwrap_or_else(PoisonError::into_inner) {
            f();
        }
    }

    /// Voice loudness per member (by public key), for talk indicators.
    pub fn levels(&self) -> HashMap<[u8; 32], f32> {
        let Some(mixer) = self
            .mixer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        else {
            return HashMap::new();
        };
        let levels = mixer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .levels();
        levels
            .into_iter()
            .filter(|(k, _)| k.kind == TrackKind::Voice)
            .map(|(k, l)| (k.peer, l))
            .collect()
    }

    /// Loudness of the first watched share's sound (0 when silent or none).
    pub fn screen_level(&self) -> f32 {
        self.first_stream().map_or(0.0, |s| self.stream_level(s.id))
    }

    /// Loudness of a stream's sound (0 when silent or not watched).
    pub fn stream_level(&self, id: StreamId) -> f32 {
        let Some(mixer) = self
            .mixer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        else {
            return 0.0;
        };
        let levels = mixer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .levels();
        levels
            .into_iter()
            .filter(|(k, _)| *k == id.track())
            .map(|(_, l)| l)
            .fold(0.0, f32::max)
    }

    /// How loud we are as the others hear us, 0 while we don't talk.
    pub fn talk_level(&self) -> f32 {
        self.audio
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|a| a.talk_level())
            .unwrap_or(0.0)
    }

    pub fn mic_level(&self) -> f32 {
        self.audio
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|a| a.mic_level())
            .unwrap_or(0.0)
    }

    /// Whether the microphone is off: muted, or deafened (which mutes too).
    pub fn muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed) || self.deafened()
    }

    pub fn deafened(&self) -> bool {
        self.deafened.load(Ordering::Relaxed)
    }

    /// The microphone and speakers to use (`None`: Windows' default).
    pub fn devices(&self) -> zc_voice::DeviceChoice {
        self.devices
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Takes effect when audio next opens; the app reopens it right away
    /// (`/voice restart`).
    pub fn set_devices(&self, choice: zc_voice::DeviceChoice) {
        *self.devices.lock().unwrap_or_else(PoisonError::into_inner) = choice;
        self.save_prefs();
    }

    fn save_prefs(&self) {
        let Some(path) = self
            .prefs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        else {
            return;
        };
        let d = self.devices();
        let mut text = format!(
            "voice={}\nstream={}\n",
            self.voice_volume(),
            self.screen_volume()
        );
        if let Some(i) = d.input {
            text += &format!("input={i}\n");
        }
        if let Some(o) = d.output {
            text += &format!("output={o}\n");
        }
        let s = self.speed();
        text += &format!(
            "files_up={}\nfiles_down={}\nfiles_slow={}\nfiles_busy={}\n",
            s.up, s.down, s.slow_when_busy, s.busy
        );
        let e = self.effects();
        text += &format!(
            "noise={}\necho={}\nauto_volume={}\nfocus={}\n",
            e.noise, e.echo, e.auto_volume, e.focus
        );
        for (peer, volume) in self
            .peer_voice_volumes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            text += &format!("peer_{}={volume}\n", encode_peer(peer));
        }
        let _ = std::fs::write(path, text);
    }

    /// Reads the saved audio choices from `dir` and saves changes there.
    pub fn load_prefs(&self, dir: &std::path::Path) {
        let path = dir.join("audio.prefs");
        if let Ok(text) = std::fs::read_to_string(&path) {
            let mut d = zc_voice::DeviceChoice::default();
            for line in text.lines() {
                match line.split_once('=') {
                    Some(("voice", v)) => {
                        if let Ok(v) = v.parse::<f32>() {
                            self.voice_volume
                                .store(v.clamp(0.0, MAX_GAIN).to_bits(), Ordering::Relaxed);
                        }
                    }
                    Some(("stream", v)) => {
                        if let Ok(v) = v.parse::<f32>() {
                            self.screen_volume
                                .store(v.clamp(0.0, MAX_GAIN).to_bits(), Ordering::Relaxed);
                        }
                    }
                    Some(("input", v)) if !v.is_empty() => d.input = Some(v.to_string()),
                    Some((k @ ("files_up" | "files_down" | "files_busy"), v)) => {
                        if let Ok(v) = v.parse::<u32>() {
                            let mut s = self.speed.lock().unwrap_or_else(PoisonError::into_inner);
                            match k {
                                "files_up" => s.up = v,
                                "files_down" => s.down = v,
                                _ => s.busy = v,
                            }
                        }
                    }
                    Some((k @ ("noise" | "echo" | "auto_volume" | "focus"), v)) => {
                        let on = v != "false";
                        let mut e = self.effects.lock().unwrap_or_else(PoisonError::into_inner);
                        match k {
                            "noise" => e.noise = on,
                            "echo" => e.echo = on,
                            "auto_volume" => e.auto_volume = on,
                            _ => e.focus = on,
                        }
                    }
                    Some(("files_slow", v)) => {
                        self.speed
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .slow_when_busy = v == "true";
                    }
                    Some(("output", v)) if !v.is_empty() => d.output = Some(v.to_string()),
                    Some((k, v)) if k.starts_with("peer_") => {
                        if let (Some(peer), Ok(volume)) = (decode_peer(&k[5..]), v.parse::<f32>()) {
                            self.peer_voice_volumes
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .insert(peer, volume.clamp(0.0, MAX_GAIN));
                        }
                    }
                    _ => {}
                }
            }
            *self.devices.lock().unwrap_or_else(PoisonError::into_inner) = d;
        }
        *self.prefs.lock().unwrap_or_else(PoisonError::into_inner) = Some(path);
    }

    /// Microphone clean-up: noise and echo removal, automatic volume,
    /// voice focus.
    pub fn effects(&self) -> zc_voice::VoiceEffects {
        *self.effects.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Applies at once to a call in progress.
    pub fn set_effects(&self, e: zc_voice::VoiceEffects) {
        *self.effects.lock().unwrap_or_else(PoisonError::into_inner) = e;
        if let Some(a) = &*self.audio.lock().unwrap_or_else(PoisonError::into_inner) {
            a.apply(e);
        }
        self.save_prefs();
    }

    /// File transfer speed limits.
    pub fn speed(&self) -> crate::transfer::SpeedLimits {
        *self.speed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set_speed(&self, s: crate::transfer::SpeedLimits) {
        *self.speed.lock().unwrap_or_else(PoisonError::into_inner) = s;
        self.save_prefs();
    }

    pub fn voice_volume(&self) -> f32 {
        f32::from_bits(self.voice_volume.load(Ordering::Relaxed))
    }

    pub fn radio_volume(&self) -> f32 {
        f32::from_bits(self.radio_volume.load(Ordering::Relaxed))
    }

    /// The watched screen share's sound (1.0 = as sent).
    pub fn screen_volume(&self) -> f32 {
        f32::from_bits(self.screen_volume.load(Ordering::Relaxed))
    }

    pub fn set_screen_volume(&self, v: f32) {
        let v = v.clamp(0.0, MAX_GAIN);
        self.screen_volume.store(v.to_bits(), Ordering::Relaxed);
        self.with_mixer(|m| m.screen_volume = loudness(v));
        self.save_prefs();
    }

    /// One share's volume: its own if set, else [`Self::screen_volume`].
    pub fn stream_volume(&self, id: StreamId) -> f32 {
        let own = self
            .stream_volumes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id)
            .copied();
        own.unwrap_or_else(|| self.screen_volume())
    }

    /// Kept until that share is no longer watched.
    pub fn set_stream_volume(&self, id: StreamId, v: f32) {
        let v = v.clamp(0.0, MAX_GAIN);
        self.stream_volumes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, v);
        self.with_mixer(|m| {
            m.peer_screen_volume
                .insert((id.peer.0, id.slot), loudness(v));
        });
    }

    pub fn stream_muted(&self) -> bool {
        self.stream_muted.load(Ordering::Relaxed)
    }

    /// How far the file playing on this PC has got, and its length (ms; 0 if unknown).
    pub fn local_preview_progress(&self) -> (u64, u64) {
        self.preview_progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map_or((0, 0), |(p, l)| {
                (p.load(Ordering::Relaxed), l.load(Ordering::Relaxed))
            })
    }

    pub fn local_previewing(&self) -> bool {
        self.local_previewing.load(Ordering::Relaxed)
    }

    pub fn set_stream_muted(&self, v: bool) {
        self.stream_muted.store(v, Ordering::Relaxed);
        self.with_mixer(|m| m.screen_muted = v);
    }

    /// Unmuting while deafened undeafens too, as in other voice apps.
    pub fn set_muted(&self, v: bool) {
        self.muted.store(v, Ordering::Relaxed);
        if !v && self.deafened() {
            self.set_deafened(false);
        }
        self.apply_mic();
    }

    /// Deafening also mutes the microphone; undeafening gives back whatever
    /// mute was set before.
    pub fn set_deafened(&self, v: bool) {
        self.deafened.store(v, Ordering::Relaxed);
        self.with_mixer(|m| m.deafened = v);
        self.apply_mic();
    }

    fn apply_mic(&self) {
        if let Some(a) = &*self.audio.lock().unwrap_or_else(PoisonError::into_inner) {
            a.muted.store(self.muted(), Ordering::Relaxed);
        }
    }

    pub fn set_voice_volume(&self, v: f32) {
        let v = v.clamp(0.0, MAX_GAIN);
        self.voice_volume.store(v.to_bits(), Ordering::Relaxed);
        self.with_mixer(|m| m.voice_volume = loudness(v));
        self.save_prefs();
    }

    /// Individual incoming voice volume (0 = mute, 1 = normal, 2 = 200%).
    pub fn peer_voice_volume(&self, peer: &[u8; 32]) -> f32 {
        self.peer_voice_volumes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(peer)
            .copied()
            .unwrap_or(1.0)
    }

    pub fn set_peer_voice_volume(&self, peer: [u8; 32], v: f32) {
        let v = v.clamp(0.0, MAX_GAIN);
        self.peer_voice_volumes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(peer, v);
        self.with_mixer(|m| {
            m.peer_voice_volume.insert(peer, loudness(v));
        });
        self.save_prefs();
    }

    pub fn set_radio_volume(&self, v: f32) {
        self.radio_volume.store(v.to_bits(), Ordering::Relaxed);
        self.with_mixer(|m| m.radio_volume = v);
    }

    pub fn set_cue_volume(&self, v: f32) {
        self.cue_volume.store(v.to_bits(), Ordering::Relaxed);
    }

    /// A cue at the volume chosen in Settings; none at 0.
    fn cue(&self, n: usize) -> Option<Arc<Vec<f32>>> {
        at_volume(
            cues()[n].as_ref()?,
            f32::from_bits(self.cue_volume.load(Ordering::Relaxed)),
        )
    }

    /// The short cue for someone joining (or leaving) the call.
    pub fn chime(&self, join: bool) {
        #[cfg(test)]
        self.chimes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(join);
        if let Some(cue) = self.cue(usize::from(!join)) {
            self.with_mixer(|m| m.chime(cue));
        }
    }

    /// The leave cue for ourselves, after the call's speaker is closed.
    pub fn leave_chime(&self) {
        if let Some(cue) = self.cue(1) {
            self.play_cue(cue);
        }
    }

    /// The cue for a message from someone else. Out of a call there is no
    /// open speaker, so one is opened just for the cue.
    pub fn message_chime(&self) {
        if let Some(cue) = self.cue(2) {
            self.play_cue(cue);
        }
    }

    /// Plays a cue unless deafened or one is still playing.
    fn play_cue(&self, cue: Arc<Vec<f32>>) {
        static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        // Tests make no sound.
        if self.deafened() || cfg!(test) {
            return;
        }
        if self
            .mixer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
        {
            self.with_mixer(|m| m.chime(cue));
            return;
        }
        if BUSY.swap(true, Ordering::SeqCst) {
            return;
        }
        let devices = self.devices();
        let _ = std::thread::Builder::new()
            .name("zc-message-sound".into())
            .spawn(move || {
                if let Ok(audio) = Audio::playback(&devices) {
                    audio
                        .mixer
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .chime(cue.clone());
                    // Long enough to play out, plus the device's own buffer.
                    std::thread::sleep(Duration::from_millis(
                        (cue.len() / 2 * 1000 / 48_000) as u64 + 400,
                    ));
                }
                BUSY.store(false, Ordering::SeqCst);
            });
    }

    #[cfg(test)]
    pub(crate) fn test_seat(&self, g: GroupId, who: PeerId) -> Option<f32> {
        let pans = self
            .voice_pans
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        pans.get(&g)?.get(&who.0).copied()
    }

    fn with_mixer(&self, f: impl FnOnce(&mut Mixer)) {
        if let Some(m) = &*self.mixer.lock().unwrap_or_else(PoisonError::into_inner) {
            f(&mut m.lock().unwrap_or_else(PoisonError::into_inner));
        }
    }

    /// The sound one of our streams sends, for the visualiser.
    pub fn sent_bands(&self, slot: u8) -> spectrum::Stereo {
        let outs = self.outs.lock().unwrap_or_else(PoisonError::into_inner);
        let wave = outs.iter().find(|o| o.slot == slot).and_then(|o| {
            o.sound_wave
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        });
        wave.filter(|(_, at)| at.elapsed() < Duration::from_millis(100))
            .map_or_else(Default::default, |(wave, _)| wave.bands())
    }

    /// The sound of a stream we get, for the visualiser.
    pub fn stream_bands(&self, id: StreamId) -> spectrum::Stereo {
        let mut wave = spectrum::Recent::default();
        self.with_mixer(|m| wave = m.wave(&id.track()));
        wave.bands()
    }

    /// A stream of ours, as we see it; ask it for frames only while it is on
    /// screen.
    pub fn preview(&self, slot: u8) -> Option<Arc<zc_video::Preview>> {
        let outs = self.outs.lock().unwrap_or_else(PoisonError::into_inner);
        outs.iter()
            .find(|o| o.slot == slot)
            .map(|o| o.preview.clone())
    }

    fn stream(&self, id: StreamId) -> Option<Arc<Stream>> {
        let streams = self.streams.lock().unwrap_or_else(PoisonError::into_inner);
        streams.iter().find(|s| s.id == id).cloned()
    }

    fn first_stream(&self) -> Option<Arc<Stream>> {
        self.streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .first()
            .cloned()
    }

    /// The newest decoded frame of the first screen we watch, with a counter
    /// that changes on every new frame.
    pub fn video(&self) -> Option<(u64, Arc<zc_video::Image>)> {
        self.first_stream()?
            .video
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The same for one stream.
    pub fn video_of(&self, id: StreamId) -> Option<(u64, Arc<zc_video::Image>)> {
        self.stream(id)?
            .video
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Frames of the first watched screen shown in the last second.
    pub fn fps(&self) -> usize {
        self.first_stream().map_or(0, |s| s.fps())
    }

    /// Frames of one stream shown in the last second.
    pub fn fps_of(&self, id: StreamId) -> usize {
        self.stream(id).map_or(0, |s| s.fps())
    }

    fn set_video(&self, stream: &Stream, image: zc_video::Image) {
        {
            let mut t = stream
                .frame_times
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            t.push_back(Instant::now());
            while t
                .front()
                .is_some_and(|f| f.elapsed() > Duration::from_secs(1))
            {
                t.pop_front();
            }
        }
        stream.stats.shown.fetch_add(1, Ordering::Relaxed);
        let n = self.video_gen.fetch_add(1, Ordering::Relaxed) + 1;
        *stream.video.lock().unwrap_or_else(PoisonError::into_inner) = Some((n, Arc::new(image)));
        self.repaint();
    }

    /// Forgets a stream no longer watched: picture, volume and sound.
    fn drop_stream(&self, id: StreamId) {
        self.streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|s| s.id != id);
        self.stream_volumes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
        self.with_mixer(|m| {
            m.peer_screen_volume.remove(&(id.peer.0, id.slot));
            m.remove(&id.track());
        });
        self.repaint();
    }

    fn attach(&self, g: GroupId, audio: &Audio) {
        audio.settings.muted.store(self.muted(), Ordering::Relaxed);
        audio.settings.apply(self.effects());
        {
            let mut m = audio.mixer.lock().unwrap_or_else(PoisonError::into_inner);
            m.deafened = self.deafened();
            m.voice_volume = loudness(self.voice_volume());
            m.radio_volume = self.radio_volume();
            m.screen_volume = loudness(self.screen_volume());
            m.screen_muted = self.stream_muted();
            m.peer_screen_volume = self
                .stream_volumes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .map(|(id, volume)| ((id.peer.0, id.slot), loudness(*volume)))
                .collect();
            m.peer_voice_volume = self
                .peer_voice_volumes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .map(|(peer, volume)| (*peer, loudness(*volume)))
                .collect();
            m.voice_pan = self
                .voice_pans
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&g)
                .cloned()
                .unwrap_or_default();
        }
        *self.mixer.lock().unwrap_or_else(PoisonError::into_inner) = Some(audio.mixer.clone());
        *self.audio.lock().unwrap_or_else(PoisonError::into_inner) = Some(audio.settings.clone());
        *self
            .call_group
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(g);
    }

    fn detach(&self) {
        *self.mixer.lock().unwrap_or_else(PoisonError::into_inner) = None;
        *self.audio.lock().unwrap_or_else(PoisonError::into_inner) = None;
        *self
            .call_group
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Plays a packet if we are in a call in group `g`.
    fn push_audio(&self, g: GroupId, key: TrackKey, seq: u32, payload: &[u8]) {
        if *self
            .call_group
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            != Some(g)
        {
            return;
        }
        self.with_mixer(|m| m.push(key, seq, payload));
    }
}

struct Call {
    group: GroupId,
    _audio: Audio,
}

struct Viewer {
    tx: mpsc::Sender<Bytes>,
    need_key: bool,
    /// Frames on their way to this viewer, and how fast they get there.
    flight: Arc<Flight>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Outgoing {
    id: u64,
    group: GroupId,
    slot: u8,
    source: zc_video::Source,
    /// The app behind a shared window.
    app: Option<u32>,
    /// Stopped before the picture (declared first, dropped first).
    sound: Option<(SoundFrom, SystemSound)>,
    /// The next number for a sound packet; carries on when the sound is
    /// stopped and started again.
    sound_seq: Arc<AtomicU32>,
    since: Instant,
    /// `None`: only the sound goes out.
    share: Option<zc_video::Share>,
    info: Arc<OutInfo>,
    /// Watches the links to the viewers and sets the bitrate; for a stream
    /// of only sound, watches for its app to close.
    pacing: tokio::task::JoinHandle<()>,
}

impl Drop for Outgoing {
    fn drop(&mut self) {
        self.pacing.abort();
    }
}

/// Sets the bitrate of a share from how its viewers' links are doing, and
/// leaves pictures out while they clear a backlog, until the share ends.
async fn pace_share(viewers: Viewers, link: Arc<SendLink>, hold: Arc<AtomicBool>, nominal: u32) {
    let mut ctl = RateControl::new(Instant::now(), zc_video::MIN_RATE);
    let mut holding = false;
    let mut tick = tokio::time::interval(Duration::from_millis(40));
    loop {
        tick.tick().await;
        let now = Instant::now();
        // The viewer furthest behind sets the pace for all.
        let mut worst: Option<(crate::flight::Standing, Arc<Flight>)> = None;
        let mut backed_up = false;
        for viewer in viewers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
        {
            backed_up |= VIEWER_QUEUE - viewer.tx.capacity() > QUEUE_BACKOFF;
            let standing = viewer.flight.standing(now);
            if worst
                .as_ref()
                .is_none_or(|(w, _)| standing.oldest > w.oldest)
            {
                worst = Some((standing, viewer.flight.clone()));
            }
        }
        let Some((w, flight)) = worst else {
            holding = false;
            hold.store(false, Ordering::Relaxed);
            continue;
        };
        // Frames the viewer hasn't acknowledged long after they should have
        // been (or a queue filling up) mean the link can't carry this
        // bitrate: smaller frames keep the picture moving instead of
        // freezing it. Step down at once to what the link carried, climb
        // back slowly.
        let behind = backed_up || w.late >= LATE_FRAMES;
        let carried = |span| flight.carried(now, span);
        let rate = ctl.update(now, nominal, behind, &carried);
        holding = crate::flight::hold(holding, w.oldest, w.base);
        hold.store(holding, Ordering::Relaxed);
        link.rate.store(rate, Ordering::Relaxed);
        link.limit
            .store(ctl.limit(now).unwrap_or(0), Ordering::Relaxed);
        link.in_flight.store(w.in_flight as u32, Ordering::Relaxed);
        link.late.store(w.late as u32, Ordering::Relaxed);
        link.ack_ms
            .store(w.base.as_millis() as u32, Ordering::Relaxed);
        link.oldest_ms
            .store(w.oldest.as_millis() as u32, Ordering::Relaxed);
    }
}

#[cfg(windows)]
type SystemSound = zc_voice::loopback::SystemAudio;
#[cfg(not(windows))]
type SystemSound = ();

/// How many streams can be watched at once.
pub const MAX_WATCHES: usize = 4;
/// How many streams one person can send at once.
pub const MAX_SHARES: usize = 3;

/// One stream: who sends it, and which of theirs. Number 0 is the only one
/// versions before 1.2.6 know, so the first stream always gets it. Written
/// as the member id, with "/1" and so on after it for the others.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StreamId {
    pub peer: PeerId,
    pub slot: u8,
}

impl From<PeerId> for StreamId {
    fn from(peer: PeerId) -> Self {
        Self { peer, slot: 0 }
    }
}

impl std::fmt::Display for StreamId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.slot {
            0 => write!(f, "{}", self.peer),
            n => write!(f, "{}/{n}", self.peer),
        }
    }
}

impl std::str::FromStr for StreamId {
    type Err = &'static str;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (peer, slot) = s.split_once('/').unwrap_or((s, "0"));
        Ok(Self {
            peer: peer.parse().map_err(|_| "not a member id")?,
            slot: slot.parse().map_err(|_| "not a stream number")?,
        })
    }
}

impl StreamId {
    fn track(self) -> TrackKey {
        TrackKey {
            peer: self.peer.0,
            kind: TrackKind::Screen(self.slot),
        }
    }
}

/// The loss each member last reported on our voice, per thousand.
type TheirLoss = Arc<Mutex<HashMap<PeerId, (u16, Instant)>>>;

type Viewers = Arc<Mutex<HashMap<PeerId, Viewer>>>;

/// A stream of ours, as the window and the stats panel see it.
struct OutInfo {
    slot: u8,
    name: String,
    preview: Arc<zc_video::Preview>,
    stats: Arc<zc_video::ShareStats>,
    /// How the links to the people watching it hold up.
    link: Arc<SendLink>,
    viewers: Viewers,
    /// `None`: only sound.
    quality: Option<Quality>,
    /// The sound's bitrate, 0 while none is sent.
    sound_bitrate: AtomicU32,
    /// The latest of it, and when that was (only sound).
    sound_wave: Mutex<Option<(spectrum::Recent, Instant)>>,
}

/// What a stream of only sound says for its quality.
pub const SOUND_ONLY: &str = "Sound only";

/// A stream of ours: its number, name, quality and how many watch it.
#[derive(Clone, Debug)]
pub struct ShareView {
    pub slot: u8,
    pub name: String,
    /// "1080p30", or [`SOUND_ONLY`].
    pub quality: String,
    pub viewers: usize,
    pub since: Instant,
}

/// Whose sound goes along with a stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SoundFrom {
    /// Everything playing on this PC but us.
    All,
    App(u32),
}

/// Which sound each stream carries, given its source, for a window the app
/// behind it, and whether it is only sound. Nothing is sent twice: a screen
/// already has every app's sound, and two windows of one app share theirs.
/// A stream of only sound comes first, and keeps its app's sound beside a
/// shared screen: it has nothing else to give.
fn sound_plan(shares: &[(zc_video::Source, Option<u32>, bool)]) -> Vec<Option<SoundFrom>> {
    use zc_video::Source::*;
    let mut plan = vec![None; shares.len()];
    let mut order: Vec<usize> = (0..shares.len()).collect();
    let screen = |i: usize| matches!(shares[i].0, MainScreen | Screen(_));
    // Only sound, then screens, then the rest, each in the order started.
    order.sort_by_key(|&i| (!shares[i].2, !screen(i)));
    for i in order {
        let (source, app, only_sound) = shares[i];
        let from = match source {
            // The mic is already in the call; the PC's sound has no place
            // beside a camera.
            Camera(_) => None,
            MainScreen | Screen(_) => Some(SoundFrom::All),
            Window(_) => app.map(SoundFrom::App),
        };
        let all_sent = plan.contains(&Some(SoundFrom::All));
        plan[i] = from.filter(|f| !plan.contains(&Some(*f)) && (only_sound || !all_sent));
    }
    plan
}

/// Whether a program still runs.
#[cfg(windows)]
fn runs(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, GetLastError, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    // SAFETY: plain Win32 calls; the handle is closed before returning.
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if h.is_null() {
            // One run as administrator is there, but not ours to open.
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let running = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
        CloseHandle(h);
        running
    }
}

#[cfg(not(windows))]
fn runs(_: u32) -> bool {
    true
}

/// A round trip beyond this makes a link very bad for shared music.
const SLOW_LINK: Duration = Duration::from_millis(300);

struct RadioPlayer {
    group: GroupId,
    _player: zc_radio::Player,
}

/// Where incoming voice and video go. The network tasks call this
/// directly, so a packet never waits behind chat, saving or the UI (a
/// stall there used to make voices drop out and come back).
pub struct Inbound {
    node: Node,
    shared: Arc<MediaShared>,
    their_loss: TheirLoss,
    routes: Mutex<Routes>,
}

#[derive(Default)]
struct Routes {
    /// The call we are in.
    call: Option<GroupId>,
    /// Members in voice per group, minus us: who gets our audio, and
    /// whose voice we play.
    targets: HashMap<GroupId, Arc<Mutex<Vec<PeerId>>>>,
    /// Whose radio we play, per group.
    djs: HashMap<GroupId, PeerId>,
    /// The streams we watch.
    watches: HashMap<StreamId, WatchRoute>,
    /// Our own streams, for viewers asking for a keyframe.
    shares: Vec<ShareRoute>,
    /// What we receive of each speaker.
    reception: HashMap<PeerId, Reception>,
}

struct WatchRoute {
    group: GroupId,
    /// The decoder's queue.
    tx: std::sync::mpsc::SyncSender<Vec<u8>>,
    stream: Arc<Stream>,
}

struct ShareRoute {
    group: GroupId,
    slot: u8,
    keyframe: Arc<std::sync::atomic::AtomicBool>,
    viewers: Viewers,
}

impl Inbound {
    fn targets(&self, g: GroupId) -> Arc<Mutex<Vec<PeerId>>> {
        self.routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .targets
            .entry(g)
            .or_default()
            .clone()
    }

    fn datagram(&self, from: PeerId, data: &[u8]) {
        if data.len() < AUDIO_HEADER {
            return;
        }
        let tag: [u8; 4] = data[1..5].try_into().expect("4 bytes");
        let seq = u32::from_le_bytes(data[5..9].try_into().expect("4 bytes"));
        let payload = &data[AUDIO_HEADER..];
        let mut r = self.routes.lock().unwrap_or_else(PoisonError::into_inner);
        let call = r.call.filter(|g| gtag(*g) == tag);
        let in_call = |r: &Routes, g: GroupId| {
            r.targets.get(&g).is_some_and(|t| {
                t.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .contains(&from)
            })
        };
        match data[0] {
            KIND_VOICE_RED => {
                let Some(g) = call.filter(|g| in_call(&r, *g)) else {
                    return;
                };
                let Some(parts) = split_red(seq, payload) else {
                    return;
                };
                self.note_reception(&mut r, g, from, seq);
                drop(r);
                let key = TrackKey {
                    peer: from.0,
                    kind: TrackKind::Voice,
                };
                for (s, p) in parts {
                    self.shared.push_audio(g, key, s, p);
                }
            }
            KIND_SCREEN_AUDIO | KIND_SLOT_AUDIO => {
                let (slot, payload) = if data[0] == KIND_SCREEN_AUDIO {
                    (0, payload)
                } else {
                    match payload.split_first() {
                        Some((n, rest)) => (*n, rest),
                        None => return,
                    }
                };
                let id = StreamId { peer: from, slot };
                let Some(w) = r.watches.get(&id) else {
                    return;
                };
                if gtag(w.group) != tag {
                    return;
                }
                let g = w.group;
                drop(r);
                self.shared.push_audio(g, id.track(), seq, payload);
            }
            KIND_REPORT => {
                if call.is_some() && payload.len() >= 2 {
                    let permille = u16::from_le_bytes([payload[0], payload[1]]);
                    self.their_loss
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(from, (permille, Instant::now()));
                }
            }
            KIND_VOICE | KIND_RADIO => {
                let Some(g) = call else { return };
                // Only members in this call speak, and only the DJ plays music.
                let kind = if data[0] == KIND_VOICE {
                    if !in_call(&r, g) {
                        return;
                    }
                    self.note_reception(&mut r, g, from, seq);
                    TrackKind::Voice
                } else {
                    if r.djs.get(&g) != Some(&from) {
                        return;
                    }
                    TrackKind::Radio
                };
                drop(r);
                let key = TrackKey { peer: from.0, kind };
                self.shared.push_audio(g, key, seq, payload);
            }
            KIND_LAN => {
                if call.is_some_and(|g| in_call(&r, g)) {
                    drop(r);
                    self.shared.lan.receive(from, payload);
                }
            }
            KIND_KEYFRAME => {
                // Older versions don't say which: they only know the first.
                let slot = payload.first().copied().unwrap_or(0);
                if let Some(s) = r.shares.iter().find(|s| s.slot == slot)
                    && gtag(s.group) == tag
                    && s.viewers
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .contains_key(&from)
                {
                    s.keyframe.store(true, Ordering::Relaxed);
                }
            }
            _ => {}
        }
    }

    /// Counts a speaker's packet and, once a second, tells them how much
    /// of their voice we lose, so they can add copies if needed.
    fn note_reception(&self, r: &mut Routes, g: GroupId, from: PeerId, seq: u32) {
        if let Some(permille) = r.reception.entry(from).or_default().note(seq) {
            let b = audio_packet(KIND_REPORT, g, 0, &permille.to_le_bytes());
            self.node.send_datagram(from, b);
            self.shared.set_loss(from, permille);
        }
    }

    fn frame(&self, from: PeerId, data: Vec<u8>) {
        let Some(kind) = data.get(FRAME_HEADER - 1) else {
            return;
        };
        let id = StreamId {
            peer: from,
            slot: kind >> 1,
        };
        if let Some(w) = self
            .routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .watches
            .get(&id)
        {
            w.stream.stats.received(data.len());
            if w.tx.try_send(data).is_err() {
                w.stream.stats.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

impl zc_net::MediaSink for Inbound {
    fn datagram(&self, from: PeerId, data: &[u8]) {
        Inbound::datagram(self, from, data);
    }
    fn frame(&self, from: PeerId, data: Vec<u8>) {
        Inbound::frame(self, from, data);
    }
}

pub struct Media {
    node: Node,
    me: PeerId,
    pub shared: Arc<MediaShared>,
    internal: mpsc::UnboundedSender<Internal>,
    /// Delivers incoming voice and video straight from the network.
    pub inbound: Arc<Inbound>,
    call: Option<Call>,
    /// Our own streams, all in the group whose call we are in.
    outgoing: Vec<Outgoing>,
    /// Watched streams, in the order started.
    watches: Vec<(GroupId, StreamId)>,
    /// Speakers for the shares' sound when we are not in the call.
    watch_speaker: Option<Audio>,
    radio: Option<RadioPlayer>,
    local_preview: Option<zc_radio::Player>,
    preview_audio: Option<Audio>,
    radio_seq: Arc<AtomicU32>,
    shares: u64,
    pub transfers: Arc<crate::transfer::Transfers>,
    /// What each listener says they lose of our voice, per thousand.
    their_loss: TheirLoss,
}

impl Media {
    pub fn new(
        node: Node,
        me: PeerId,
        vault: Arc<Vault>,
        internal: mpsc::UnboundedSender<Internal>,
    ) -> Self {
        let shared = MediaShared::new(node.clone());
        let transfers = crate::transfer::Transfers::new(
            node.clone(),
            vault.clone(),
            internal.clone(),
            shared.clone(),
        );
        let their_loss: TheirLoss = Arc::default();
        let inbound = Arc::new(Inbound {
            node: node.clone(),
            shared: shared.clone(),
            their_loss: their_loss.clone(),
            routes: Mutex::default(),
        });
        node.set_media_sink(inbound.clone());
        Self {
            shared,
            node,
            me,
            internal,
            inbound,
            call: None,
            outgoing: Vec::new(),
            watches: Vec::new(),
            watch_speaker: None,
            radio: None,
            local_preview: None,
            preview_audio: None,
            radio_seq: Arc::new(AtomicU32::new(0)),
            shares: 0,
            transfers,
            their_loss,
        }
    }

    fn targets(&mut self, g: GroupId) -> Arc<Mutex<Vec<PeerId>>> {
        self.inbound.targets(g)
    }

    /// In a call with `peers`, but without opening a microphone.
    #[cfg(test)]
    pub(crate) fn test_call(&mut self, g: GroupId, members: &[PeerId], peers: &[PeerId]) {
        self.inbound
            .routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .call = Some(g);
        *self
            .targets(g)
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = peers.to_vec();
        self.shared.lan.sync(g, self.me, members, peers);
    }

    /// Who receives our voice and radio in group `g`, those in the call
    /// longest first.
    pub fn set_voice_peers(&mut self, g: GroupId, peers: Vec<PeerId>) {
        let in_call = self.call_group() == Some(g);
        for p in &peers {
            if in_call {
                self.node.warm_up(*p);
            }
        }
        // Seat everyone around us, in the order they came.
        let pans: HashMap<[u8; 32], f32> = peers
            .iter()
            .zip(zc_voice::seats(peers.len()))
            .map(|(p, pan)| (p.0, pan))
            .collect();
        if in_call {
            self.shared.with_mixer(|m| m.voice_pan = pans.clone());
        }
        self.shared
            .voice_pans
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(g, pans);
        *self
            .targets(g)
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = peers;
    }

    pub fn set_dj(&mut self, g: GroupId, dj: Option<PeerId>) {
        let djs = &mut self
            .inbound
            .routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .djs;
        match dj {
            Some(p) => djs.insert(g, p),
            None => djs.remove(&g),
        };
    }

    // ---- voice ------------------------------------------------------------

    pub fn call_group(&self) -> Option<GroupId> {
        self.call.as_ref().map(|c| c.group)
    }

    pub fn join_call(&mut self, g: GroupId) -> AppResult<()> {
        self.stop_local_preview();
        self.leave_call();
        // The call's own speakers take over the shares' sound.
        if self.watch_speaker.take().is_some() {
            self.shared.detach();
        }
        let targets = self.targets(g);
        let node = self.node.clone();
        let their_loss = self.their_loss.clone();
        // The last frames sent, for listeners whose link loses packets.
        let mut recent: std::collections::VecDeque<(u32, Vec<u8>)> =
            std::collections::VecDeque::with_capacity(MAX_REDUNDANCY);
        let devices = self.shared.devices();
        let shared = self.shared.clone();
        let mut ticks = 0u32;
        let audio = Audio::start(&devices, move |seq, pkt| {
            // Twice a second: tell the encoder how the worst listener fares
            // (loss they report while we talk, and round trip).
            ticks += 1;
            if ticks >= 25 {
                ticks = 0;
                let loss = their_loss.lock().unwrap_or_else(PoisonError::into_inner);
                let (mut worst_loss, mut worst_rtt) = (0u16, 0f32);
                let mut listeners = 0;
                for p in targets
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .iter()
                {
                    if let Some((v, _)) = loss.get(p).filter(|(_, at)| at.elapsed() < LOSS_STALE) {
                        worst_loss = worst_loss.max(*v);
                    }
                    if let Some(info) = node.link(p) {
                        listeners += 1;
                        worst_rtt = worst_rtt.max(info.rtt.as_secs_f32() * 1000.0);
                    }
                }
                drop(loss);
                if let Some(a) = &*shared.audio.lock().unwrap_or_else(PoisonError::into_inner) {
                    a.net_loss.store(worst_loss as u32, Ordering::Relaxed);
                    a.net_rtt_ms.store(worst_rtt as u32, Ordering::Relaxed);
                    a.listeners.store(listeners, Ordering::Relaxed);
                }
            }
            // Only copies of the frames right before this one help; after a
            // pause they would be stale.
            recent.retain(|(s, _)| seq.wrapping_sub(*s) as usize <= MAX_REDUNDANCY);
            let mut built: [Option<Bytes>; MAX_REDUNDANCY + 1] = Default::default();
            let loss = their_loss
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            for p in targets
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
            {
                let want = redundancy_for(
                    loss.get(p)
                        .filter(|(_, at)| at.elapsed() < LOSS_STALE)
                        .map_or(0, |(v, _)| *v),
                )
                .min(recent.len());
                let b = built[want].get_or_insert_with(|| {
                    if want == 0 {
                        audio_packet(KIND_VOICE, g, seq, &pkt)
                    } else {
                        let copies: Vec<Vec<u8>> = recent
                            .iter()
                            .skip(recent.len() - want)
                            .map(|(_, p)| p.clone())
                            .collect();
                        red_packet(g, seq, &copies, &pkt)
                    }
                });
                node.send_datagram(*p, b.clone());
            }
            if recent.len() == MAX_REDUNDANCY {
                recent.pop_front();
            }
            recent.push_back((seq, pkt));
        })?;
        self.shared.attach(g, &audio);
        for p in self
            .targets(g)
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            self.node.warm_up(*p);
        }
        self.inbound
            .routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .call = Some(g);
        self.call = Some(Call {
            group: g,
            _audio: audio,
        });
        Ok(())
    }

    /// Reopens the microphone and speakers in use, after new ones were
    /// picked. Says whether anything was open.
    pub fn reopen_devices(&mut self) -> AppResult<bool> {
        if let Some(g) = self.call_group() {
            self.join_call(g)?;
            return Ok(true);
        }
        if self.watch_speaker.take().is_some() {
            self.shared.detach();
            self.ensure_watch_speaker();
            return Ok(true);
        }
        Ok(false)
    }

    pub fn leave_call(&mut self) {
        if self.call.take().is_some() {
            self.inbound
                .routes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .call = None;
            self.shared.detach();
            self.ensure_watch_speaker();
        }
    }

    pub fn on_datagram(&mut self, from: PeerId, data: &[u8]) {
        self.inbound.datagram(from, data);
    }

    // ---- screen sharing ---------------------------------------------------

    /// The group we share in, if we do.
    pub fn sharing(&self) -> Option<GroupId> {
        self.outgoing.first().map(|s| s.group)
    }

    /// Our streams, by number.
    pub fn shares(&self) -> Vec<ShareView> {
        let mut all: Vec<ShareView> = self
            .outgoing
            .iter()
            .map(|s| ShareView {
                slot: s.slot,
                name: s.info.name.clone(),
                quality: s.info.quality.map_or(SOUND_ONLY.into(), |q| q.label()),
                viewers: s
                    .info
                    .viewers
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .len(),
                since: s.since,
            })
            .collect();
        all.sort_by_key(|s| s.slot);
        all
    }

    /// The number of the stream [`Internal::ShareEnded`] is about, if it
    /// still runs.
    pub fn share_slot(&self, id: u64) -> Option<u8> {
        self.outgoing.iter().find(|s| s.id == id).map(|s| s.slot)
    }

    /// Starts one more stream, or only its sound. Returns its number and, if
    /// it has to go without sound, why.
    pub fn start_share(
        &mut self,
        g: GroupId,
        source: zc_video::Source,
        quality: Option<Quality>,
    ) -> AppResult<(u8, Option<String>)> {
        if self.sharing().is_some_and(|sg| sg != g) {
            self.stop_share(None);
        }
        if self.outgoing.iter().any(|s| s.source == source) {
            return Err("you are sharing that already".into());
        }
        let app = match source {
            zc_video::Source::Window(w) => zc_video::window_process(w),
            _ => None,
        };
        if quality.is_none() {
            let mut shares = self.sound_sources();
            shares.push((source, app, true));
            if sound_plan(&shares).last() == Some(&None) {
                return Err("that sound is shared already, or can't be found".into());
            }
        }
        let slot = (0..MAX_SHARES as u8)
            .find(|n| self.outgoing.iter().all(|s| s.slot != *n))
            .ok_or_else(|| format!("you are sharing {MAX_SHARES} things already"))?;
        let mut name = zc_video::source_name(source);
        let taken = |n: &str| self.outgoing.iter().any(|s| s.info.name == n);
        if taken(&name) {
            name = (2..)
                .map(|i| format!("{name} {i}"))
                .find(|n| !taken(n))
                .expect("a free number");
        }
        self.shares += 1;
        let id = self.shares;
        let internal = self.internal.clone();
        let viewers: Viewers = Arc::default();
        let v = viewers.clone();
        let tag = gtag(g);
        let mut seq: u32 = 0;
        let mut last_key = Instant::now() - KEYFRAME_INTERVAL;
        // Bitrate for the slowest viewer, in thousandths of the quality's;
        // [`pace_share`] keeps it up to date.
        let link = Arc::new(SendLink::default());
        let nominal = quality.map_or(0, |q| q.bitrate);
        link.nominal.store(nominal, Ordering::Relaxed);
        link.rate.store(1000, Ordering::Relaxed);
        let link_for_frames = link.clone();
        let on_frame = move |f: zc_video::EncodedFrame| {
            seq = seq.wrapping_add(1);
            let mut b = Vec::with_capacity(FRAME_HEADER + f.data.len());
            b.extend_from_slice(&tag);
            b.extend_from_slice(&seq.to_le_bytes());
            // The stream's number goes above the keyframe bit: for the first
            // stream the byte is what older versions expect.
            b.push(f.keyframe as u8 | slot << 1);
            b.extend_from_slice(&f.data);
            let b = Bytes::from(b);
            let mut want_key = false;
            for viewer in v
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .values_mut()
            {
                if viewer.need_key && !f.keyframe {
                    want_key = true;
                    continue;
                }
                match viewer.tx.try_send(b.clone()) {
                    Ok(()) => viewer.need_key = false,
                    // The viewer's link is far behind: skip to the next
                    // keyframe.
                    Err(_) => {
                        viewer.need_key = true;
                        want_key = true;
                        link_for_frames.resets.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            // Keyframes are big; asking too often would make a slow link worse.
            let keyframe = want_key && last_key.elapsed() >= KEYFRAME_INTERVAL;
            if keyframe {
                last_key = Instant::now();
            }
            zc_video::FrameReply {
                keyframe,
                rate: link_for_frames.rate.load(Ordering::Relaxed),
            }
        };
        let on_end = move |reason| {
            let _ = internal.send(Internal::ShareEnded { id, reason });
        };
        let (share, pacing) = match quality {
            Some(q) => {
                let share = zc_video::Share::start(source, q, on_frame, on_end)?;
                let hold = share.hold_handle();
                let pace = pace_share(viewers.clone(), link.clone(), hold, nominal);
                (Some(share), tokio::spawn(pace))
            }
            // Until its app closes, not just the window: players go on
            // playing from the tray.
            None => {
                let watch = async move {
                    let Some(app) = app else { return };
                    while runs(app) {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                    on_end("the app was closed".into());
                };
                (None, tokio::spawn(watch))
            }
        };
        let info = Arc::new(OutInfo {
            slot,
            name,
            preview: share.as_ref().map(|s| s.preview()).unwrap_or_default(),
            stats: share.as_ref().map(|s| s.stats()).unwrap_or_default(),
            link,
            viewers: viewers.clone(),
            quality,
            sound_bitrate: AtomicU32::new(0),
            sound_wave: Mutex::default(),
        });
        self.inbound
            .routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .shares
            .push(ShareRoute {
                group: g,
                slot,
                keyframe: share
                    .as_ref()
                    .map(|s| s.keyframe_handle())
                    .unwrap_or_default(),
                viewers,
            });
        self.shared
            .outs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(info.clone());
        self.outgoing.push(Outgoing {
            id,
            group: g,
            slot,
            source,
            app,
            sound: None,
            sound_seq: Arc::default(),
            since: Instant::now(),
            share,
            info,
            pacing,
        });
        let no_sound = self
            .match_sound()
            .into_iter()
            .find(|(s, _)| *s == slot)
            .map(|(_, e)| e);
        if let Some(e) = no_sound.as_ref().filter(|_| quality.is_none()) {
            let e = e.clone();
            self.stop_share(Some(slot));
            return Err(e.into());
        }
        Ok((slot, no_sound))
    }

    /// Our streams as [`sound_plan`] takes them.
    fn sound_sources(&self) -> Vec<(zc_video::Source, Option<u32>, bool)> {
        let one = |s: &Outgoing| (s.source, s.app, s.share.is_none());
        self.outgoing.iter().map(one).collect()
    }

    /// Starts and stops the streams' sound to match [`sound_plan`], after
    /// one started or ended. Sharing goes on silently where it can't start;
    /// returns those, with the reason.
    fn match_sound(&mut self) -> Vec<(u8, String)> {
        let plan = sound_plan(&self.sound_sources());
        // Stop first: an app's sound may move from one stream to another.
        for (s, want) in self.outgoing.iter_mut().zip(&plan) {
            if s.sound.as_ref().map(|(from, _)| *from) != *want {
                s.sound = None;
                s.info.sound_bitrate.store(0, Ordering::Relaxed);
            }
        }
        let node = self.node.clone();
        let mut silent = vec![];
        for (s, want) in self.outgoing.iter_mut().zip(plan) {
            let Some(from) = want.filter(|_| s.sound.is_none()) else {
                continue;
            };
            match start_sound(&node, s, from, &self.their_loss) {
                Ok(sound) => s.sound = Some((from, sound)),
                Err(e) => silent.push((s.slot, e)),
            }
        }
        silent
    }

    /// Stops one of our streams, or all of them.
    pub fn stop_share(&mut self, only: Option<u8>) {
        let gone = |slot: u8| only.is_none_or(|o| o == slot);
        self.outgoing.retain(|s| !gone(s.slot));
        self.inbound
            .routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .shares
            .retain(|s| !gone(s.slot));
        self.shared
            .outs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|o| !gone(o.slot));
        self.match_sound();
    }

    pub fn add_viewer(&mut self, g: GroupId, peer: PeerId, slot: u8) {
        let Some(s) = self
            .outgoing
            .iter()
            .find(|s| s.group == g && s.slot == slot)
        else {
            return;
        };
        let (tx, mut rx) = mpsc::channel::<Bytes>(VIEWER_QUEUE);
        let node = self.node.clone();
        let flight = Arc::new(Flight::default());
        let tracker = flight.clone();
        let task = tokio::spawn(async move {
            while let Some(frame) = rx.recv().await {
                let id = tracker.begin(Instant::now());
                let bytes = frame.len();
                match node.send_frame(peer, &frame).await {
                    // The connection took the frame; follow it until the
                    // viewer has it.
                    Ok(delivery) => {
                        let tracker = tracker.clone();
                        tokio::spawn(async move {
                            let took = delivery.await;
                            tracker.end(Instant::now(), id, bytes, took);
                        });
                    }
                    Err(_) => tracker.end(Instant::now(), id, bytes, None),
                }
            }
        });
        s.info
            .viewers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                peer,
                Viewer {
                    tx,
                    need_key: true,
                    flight,
                    task,
                },
            );
        if let Some(share) = &s.share {
            share.request_keyframe();
        }
    }

    /// Stops sending `peer` one of our streams, or all of them; whether they
    /// were watching.
    pub fn remove_viewer(&mut self, peer: PeerId, only: Option<u8>) -> bool {
        let mut any = false;
        for s in &self.outgoing {
            if only.is_none_or(|o| o == s.slot) {
                any |= s
                    .info
                    .viewers
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&peer)
                    .is_some();
            }
        }
        any
    }

    /// The first share watched.
    pub fn watching(&self) -> Option<(GroupId, StreamId)> {
        self.watches.first().copied()
    }

    /// Every share watched, in the order started.
    pub fn watching_all(&self) -> Vec<(GroupId, StreamId)> {
        self.watches.clone()
    }

    /// Adds a share to those watched. They are all in one group: watching
    /// elsewhere stops the others.
    pub fn watch(&mut self, g: GroupId, id: impl Into<StreamId>) -> AppResult<()> {
        let id = id.into();
        if self.watches.contains(&(g, id)) {
            return Ok(());
        }
        if self.watches.iter().any(|w| w.0 != g) {
            self.stop_watch();
        }
        if self.watches.len() >= MAX_WATCHES {
            return Err(format!("watching {MAX_WATCHES} streams already").into());
        }
        self.stop_local_preview();
        // Room for a burst: a frame dropped here costs a freeze until the
        // next keyframe.
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(VIEWER_QUEUE);
        let stream = Arc::new(Stream::new(id));
        self.shared
            .streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(stream.clone());
        let shared = self.shared.clone();
        let node = self.node.clone();
        let tag = gtag(g);
        let decoding = stream.clone();
        let _ = std::thread::Builder::new()
            .name("zc-video-decoder".into())
            .spawn(move || decode_loop(rx, shared, decoding, node, tag));
        self.inbound
            .routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .watches
            .insert(
                id,
                WatchRoute {
                    group: g,
                    tx,
                    stream,
                },
            );
        self.watches.push((g, id));
        self.ensure_watch_speaker();
        Ok(())
    }

    /// Outside a call there are no speakers open: open some for the shares'
    /// sound.
    fn ensure_watch_speaker(&mut self) {
        if self.call.is_some() || self.watch_speaker.is_some() {
            return;
        }
        let Some(&(g, _)) = self.watches.first() else {
            return;
        };
        // Without speakers the picture plays silently; nothing else to do.
        if let Ok(a) = Audio::playback(&self.shared.devices()) {
            self.shared.attach(g, &a);
            self.watch_speaker = Some(a);
        }
    }

    /// Stops watching one stream; whether we were.
    pub fn stop_watch_of(&mut self, id: StreamId) -> bool {
        let Some(at) = self.watches.iter().position(|w| w.1 == id) else {
            return false;
        };
        self.inbound
            .routes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .watches
            .remove(&id);
        self.watches.remove(at);
        self.shared.drop_stream(id);
        if self.watches.is_empty() && self.watch_speaker.take().is_some() {
            self.shared.detach();
        }
        true
    }

    /// Stops watching everything `peer` sends in `g`; whether we were.
    pub fn stop_watch_peer(&mut self, g: GroupId, peer: PeerId) -> bool {
        let mut any = false;
        for (wg, id) in self.watching_all() {
            if wg == g && id.peer == peer {
                any |= self.stop_watch_of(id);
            }
        }
        any
    }

    /// Stops watching every share.
    pub fn stop_watch(&mut self) {
        for (_, id) in self.watching_all() {
            self.stop_watch_of(id);
        }
    }

    pub fn on_frame(&mut self, from: PeerId, data: Vec<u8>) {
        self.inbound.frame(from, data);
    }

    // ---- radio ------------------------------------------------------------

    pub fn radio_play(&mut self, g: GroupId, track: zc_radio::Fetched) {
        self.radio = None;
        let targets = self.targets(g);
        let node = self.node.clone();
        let shared = self.shared.clone();
        let internal = self.internal.clone();
        let me = self.me;
        let (to, links) = (targets.clone(), node.clone());
        let bitrate = move || {
            let slow = to
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .filter_map(|p| links.link(p))
                .any(|l| l.rtt > SLOW_LINK);
            if slow { STEREO_LEAST } else { STEREO }
        };
        let player = zc_radio::Player::start_at(
            track,
            self.radio_seq.clone(),
            bitrate,
            move |seq, pkt| {
                let b = audio_packet(KIND_RADIO, g, seq, &pkt);
                for p in targets
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .iter()
                {
                    node.send_datagram(*p, b.clone());
                }
                let key = TrackKey {
                    peer: me.0,
                    kind: TrackKind::Radio,
                };
                shared.push_audio(g, key, seq, &pkt);
            },
            move |error| {
                let _ = internal.send(Internal::RadioEnded { group: g, error });
            },
            0,
        );
        self.radio = Some(RadioPlayer {
            group: g,
            _player: player,
        });
    }

    /// Plays an audio attachment on this PC only. The existing call/watch
    /// mixer is reused; otherwise a playback-only device is opened.
    pub fn play_local_preview(&mut self, track: zc_radio::Fetched, start_ms: u64) -> AppResult<()> {
        self.stop_local_preview();
        let mixer = if let Some(mixer) = self
            .shared
            .mixer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            mixer
        } else {
            let audio = Audio::playback(&self.shared.devices())?;
            let mixer = audio.mixer.clone();
            {
                let mut m = mixer.lock().unwrap_or_else(PoisonError::into_inner);
                m.radio_volume = self.shared.radio_volume();
                m.voice_volume = crate::media::loudness(self.shared.voice_volume());
                m.screen_volume = crate::media::loudness(self.shared.screen_volume());
                m.deafened = self.shared.deafened();
                m.screen_muted = self.shared.stream_muted();
            }
            *self
                .shared
                .mixer
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(mixer.clone());
            self.preview_audio = Some(audio);
            mixer
        };
        self.shared.local_previewing.store(true, Ordering::Relaxed);
        let key = TrackKey {
            peer: self.me.0,
            kind: TrackKind::Preview,
        };
        let for_packets = mixer.clone();
        let internal = self.internal.clone();
        let player = zc_radio::Player::start_at(
            track,
            self.radio_seq.clone(),
            || STEREO,
            move |seq, packet| {
                for_packets
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(key, seq, &packet)
            },
            move |error| {
                let _ = internal.send(Internal::LocalPreviewEnded(error));
            },
            start_ms,
        );
        *self
            .shared
            .preview_progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(player.progress_handle());
        self.local_preview = Some(player);
        Ok(())
    }

    pub fn stop_local_preview(&mut self) {
        self.local_preview.take();
        self.shared.local_previewing.store(false, Ordering::Relaxed);
        let key = TrackKey {
            peer: self.me.0,
            kind: TrackKind::Preview,
        };
        if let Some(mixer) = self
            .shared
            .mixer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            mixer
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&key);
        }
        if self.preview_audio.take().is_some() {
            self.shared.detach();
        }
    }

    pub fn set_local_preview_paused(&mut self, paused: bool) {
        if let Some(player) = &self.local_preview {
            player.set_paused(paused);
        }
    }

    pub fn radio_stop(&mut self) {
        self.radio = None;
    }

    pub fn radio_group(&self) -> Option<GroupId> {
        self.radio.as_ref().map(|r| r.group)
    }

    // ---- files ------------------------------------------------------------

    pub fn on_file(&self, from: PeerId, stream: RecvStream) {
        self.transfers.on_stream(from, stream);
    }

    /// Files slow down while we talk, share or watch (if the user wants).
    pub fn update_busy(&self) {
        let busy =
            self.call_group().is_some() || !self.outgoing.is_empty() || !self.watches.is_empty();
        self.transfers.set_busy(busy);
    }
}

fn keyframe_request(tag: [u8; 4], slot: u8) -> Bytes {
    let mut b = vec![KIND_KEYFRAME];
    b.extend_from_slice(&tag);
    b.extend_from_slice(&0u32.to_le_bytes());
    b.push(slot);
    Bytes::from(b)
}

/// A stream at under this share of its bitrate (per thousand) is on a very
/// bad link.
#[cfg(windows)]
const VERY_BAD_RATE: u32 = 450;

/// Captures the sound for one of our streams and sends it to its viewers.
#[cfg(windows)]
fn start_sound(
    node: &Node,
    s: &Outgoing,
    from: SoundFrom,
    their_loss: &TheirLoss,
) -> Result<SystemSound, String> {
    use zc_voice::loopback::{SystemAudio, Target};
    let target = match from {
        SoundFrom::All => Target::AllButUs,
        SoundFrom::App(pid) => Target::App(pid),
    };
    let (node, g, slot) = (node.clone(), s.group, s.slot);
    let (viewers, next) = (s.info.viewers.clone(), s.sound_seq.clone());
    let base = next.load(Ordering::Relaxed);
    let (info, links, their_loss) = (s.info.clone(), node.clone(), their_loss.clone());
    let bitrate = move || {
        let bps = if info.quality.is_some() {
            // The picture had to give up most of its own for the slowest
            // viewer.
            match info.link.rate.load(Ordering::Relaxed) {
                1..VERY_BAD_RATE => STEREO_LEAST,
                _ => STEREO,
            }
        } else {
            let listeners: Vec<PeerId> = info
                .viewers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .keys()
                .copied()
                .collect();
            let rtt = listeners
                .iter()
                .filter_map(|p| links.link(p))
                .map(|l| l.rtt.as_millis())
                .max();
            let losses = their_loss.lock().unwrap_or_else(PoisonError::into_inner);
            let loss = listeners
                .iter()
                .filter_map(|p| losses.get(p))
                .filter(|(_, at)| at.elapsed() < LOSS_STALE)
                .map(|(loss, _)| *loss)
                .max();
            sound_only(loss.unwrap_or(0), rtt.unwrap_or(0))
        };
        info.sound_bitrate.store(bps as u32, Ordering::Relaxed);
        bps
    };
    let info = s.info.clone();
    SystemAudio::start(target, bitrate, move |seq, pkt, pcm| {
        if info.quality.is_none() {
            let mut latest = info
                .sound_wave
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut wave = latest.take().map(|(w, _)| w).unwrap_or_default();
            wave.push(pcm);
            *latest = Some((wave, Instant::now()));
        }
        let seq = base.wrapping_add(seq);
        next.store(seq.wrapping_add(1), Ordering::Relaxed);
        let b = if slot == 0 {
            audio_packet(KIND_SCREEN_AUDIO, g, seq, &pkt)
        } else {
            let mut numbered = Vec::with_capacity(1 + pkt.len());
            numbered.push(slot);
            numbered.extend_from_slice(&pkt);
            audio_packet(KIND_SLOT_AUDIO, g, seq, &numbered)
        };
        for p in viewers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
        {
            node.send_datagram(*p, b.clone());
        }
    })
    .map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn start_sound(_: &Node, _: &Outgoing, _: SoundFrom, _: &TheirLoss) -> Result<SystemSound, String> {
    Err("streams have sound only on Windows".into())
}

/// Evens out when decoded frames are shown. Frames that arrive bunched
/// up (the network delivers in bursts) are spread out at the stream's own
/// pace instead of flashing past; one that arrives on time is shown at
/// once, so a steady link adds no delay.
struct Pacer {
    queue: VecDeque<zc_video::Image>,
    /// The stream's frame interval, learned from arrivals (seconds).
    interval: f64,
    last_arrival: Option<Instant>,
    next_due: Option<Instant>,
}

impl Default for Pacer {
    fn default() -> Self {
        Self {
            queue: VecDeque::new(),
            interval: 1.0 / 30.0,
            last_arrival: None,
            next_due: None,
        }
    }
}

/// More frames waiting than this: drop the oldest to catch up.
const PACER_MAX: usize = 4;

impl Pacer {
    fn push(&mut self, now: Instant, img: zc_video::Image) {
        if let Some(t) = self.last_arrival {
            let gap = now.duration_since(t).as_secs_f64();
            // Pauses (nothing changed on screen) say nothing of the pace.
            if gap > 0.004 && gap < 0.2 {
                self.interval = self.interval * 0.95 + gap * 0.05;
            }
        }
        self.last_arrival = Some(now);
        self.queue.push_back(img);
        while self.queue.len() > PACER_MAX {
            self.queue.pop_front();
        }
    }

    fn step(&self) -> Duration {
        // A backlog drains a little faster than the pace, so delay never
        // builds up.
        let speed = if self.queue.len() > 1 { 0.85 } else { 1.0 };
        Duration::from_secs_f64((self.interval * speed).clamp(1.0 / 240.0, 0.1))
    }

    /// The frame to show now, if one is due.
    fn due(&mut self, now: Instant) -> Option<zc_video::Image> {
        if self.queue.is_empty() || self.next_due.is_some_and(|d| now + self.slack() < d) {
            return None;
        }
        let img = self.queue.pop_front();
        let step = self.step();
        // Keep the beat; after a late frame, start it again from now
        // rather than rushing the next ones out to catch up.
        let base = self.next_due.map_or(now, |d| d.max(now));
        self.next_due = Some(base + step);
        img
    }

    /// A frame this early still counts as on time: arrivals wobble a
    /// little even on a steady link.
    fn slack(&self) -> Duration {
        Duration::from_secs_f64(self.interval / 4.0)
    }

    /// How long until a frame could be due.
    fn wait(&self, now: Instant) -> Duration {
        match (self.queue.is_empty(), self.next_due) {
            (false, Some(d)) => d.saturating_duration_since(now + self.slack()),
            (false, None) => Duration::ZERO,
            (true, _) => Duration::from_millis(100),
        }
    }
}

/// Puts frames back in order and decodes them. After a gap it waits for
/// the next keyframe (asking the streamer for one) instead of showing a
/// broken picture.
fn decode_loop(
    rx: std::sync::mpsc::Receiver<Vec<u8>>,
    shared: Arc<MediaShared>,
    stream: Arc<Stream>,
    node: Node,
    tag: [u8; 4],
) {
    let StreamId { peer, slot } = stream.id;
    let Ok(mut decoder) = zc_video::VideoDecoder::new() else {
        return;
    };
    let mut pending: BTreeMap<u32, (bool, Vec<u8>)> = BTreeMap::new();
    let mut expected: Option<u32> = None;
    let mut last_request: Option<Instant> = None;
    let ask_keyframe = |last: &mut Option<Instant>| {
        if last.is_none_or(|t| t.elapsed() >= KEYFRAME_INTERVAL) {
            node.send_datagram(peer, keyframe_request(tag, slot));
            *last = Some(Instant::now());
        }
    };
    ask_keyframe(&mut last_request);
    let mut pacer = Pacer::default();
    loop {
        if let Some(img) = pacer.due(Instant::now()) {
            shared.set_video(&stream, img);
        }
        let data = match rx.recv_timeout(pacer.wait(Instant::now())) {
            Ok(d) => d,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if data.len() <= FRAME_HEADER || data[..4] != tag {
            continue;
        }
        let seq = u32::from_le_bytes(data[4..8].try_into().expect("4 bytes"));
        if expected.is_some_and(|e| seq < e) {
            continue;
        }
        pending.insert(seq, (data[8] & 1 == 1, data[FRAME_HEADER..].to_vec()));
        loop {
            let Some(e) = expected else {
                // Start (or restart) at a keyframe.
                match pending.iter().find(|(_, (key, _))| *key).map(|(s, _)| *s) {
                    Some(k) => {
                        pending = pending.split_off(&k);
                        expected = Some(k);
                        continue;
                    }
                    None => {
                        if pending.len() > 30 {
                            pending.clear();
                        }
                        ask_keyframe(&mut last_request);
                        break;
                    }
                }
            };
            if let Some((_, frame)) = pending.remove(&e) {
                expected = Some(e.wrapping_add(1));
                let t = Instant::now();
                let decoded = decoder.decode(&frame);
                let us = t.elapsed().as_micros() as u64;
                let old = stream.stats.decode_us.load(Ordering::Relaxed);
                let avg = if old == 0 { us } else { (old * 7 + us) / 8 };
                stream.stats.decode_us.store(avg, Ordering::Relaxed);
                match decoded {
                    Ok(Some(img)) => {
                        stream.stats.decoded.fetch_add(1, Ordering::Relaxed);
                        pacer.push(Instant::now(), img)
                    }
                    Ok(None) => {}
                    Err(_) => {
                        expected = None;
                        ask_keyframe(&mut last_request);
                    }
                }
                continue;
            }
            // Frame `e` is missing. A later keyframe lets us skip ahead.
            if let Some(k) = pending
                .iter()
                .find(|(s, (key, _))| *key && **s > e)
                .map(|(s, _)| *s)
            {
                pending = pending.split_off(&k);
                expected = Some(k);
                continue;
            }
            if pending.len() > VIEWER_QUEUE + 1 {
                expected = None;
                pending.clear();
                ask_keyframe(&mut last_request);
            }
            break;
        }
    }
}

fn at_volume(cue: &Arc<Vec<f32>>, v: f32) -> Option<Arc<Vec<f32>>> {
    if v <= 0.0 {
        None
    } else if v == 1.0 {
        Some(cue.clone())
    } else {
        Some(Arc::new(cue.iter().map(|s| s * v).collect()))
    }
}

/// The sound cues, decoded once: join, leave, message.
fn cues() -> &'static [Option<Arc<Vec<f32>>>; 3] {
    static CUES: std::sync::OnceLock<[Option<Arc<Vec<f32>>>; 3]> = std::sync::OnceLock::new();
    CUES.get_or_init(|| {
        let load = |name: &str, bytes: &[u8]| match zc_voice::wav::decode_stereo_48k(bytes) {
            Ok(samples) => Some(Arc::new(samples)),
            Err(e) => {
                eprintln!("sound {name} can't be played: {e}");
                None
            }
        };
        [
            load("join.wav", include_bytes!("../assets/sounds/join.wav")),
            load("leave.wav", include_bytes!("../assets/sounds/leave.wav")),
            load(
                "message.wav",
                include_bytes!("../assets/sounds/message.wav"),
            ),
        ]
    })
}

#[cfg(test)]
mod voice_packet_tests {
    use super::*;

    #[test]
    fn stream_ids_read_back() {
        let peer = PeerId([7; 32]);
        for slot in [0, 2] {
            let id = StreamId { peer, slot };
            assert_eq!(id.to_string().parse(), Ok(id));
        }
        // The first stream is written as older versions write a member.
        assert_eq!(StreamId::from(peer).to_string(), peer.to_string());
        assert!("nobody/1".parse::<StreamId>().is_err());
    }

    #[test]
    fn cues_follow_their_volume() {
        let cue = Arc::new(vec![0.5, -0.25]);
        assert_eq!(at_volume(&cue, 0.0), None);
        assert_eq!(*at_volume(&cue, 1.0).unwrap(), [0.5, -0.25]);
        assert_eq!(*at_volume(&cue, 2.0).unwrap(), [1.0, -0.5]);
    }

    #[test]
    fn no_sound_goes_out_twice() {
        use zc_video::Source::*;
        let app = |n| Some(SoundFrom::App(n));
        // Two apps and a camera: each app its own sound.
        assert_eq!(
            sound_plan(&[
                (Window(1), Some(10), false),
                (Camera(0), None, false),
                (Window(2), Some(20), false)
            ]),
            [app(10), None, app(20)]
        );
        // Two windows of one app: once.
        assert_eq!(
            sound_plan(&[(Window(1), Some(10), false), (Window(2), Some(10), false)]),
            [app(10), None]
        );
        // A screen has everything, also when it comes last.
        assert_eq!(
            sound_plan(&[
                (Window(1), Some(10), false),
                (Screen(1), None, false),
                (Screen(2), None, false)
            ]),
            [None, Some(SoundFrom::All), None]
        );
        // Only a player's sound, beside a screen and a window of its own.
        assert_eq!(
            sound_plan(&[
                (Screen(1), None, false),
                (Window(1), Some(10), false),
                (Window(2), Some(10), true)
            ]),
            [Some(SoundFrom::All), None, app(10)]
        );
        // The same sound twice, and sound from nowhere.
        assert_eq!(
            sound_plan(&[
                (Screen(1), None, true),
                (Screen(2), None, true),
                (Window(1), None, true)
            ]),
            [Some(SoundFrom::All), None, None]
        );
    }

    #[test]
    #[cfg(windows)]
    fn a_closed_app_is_noticed() {
        assert!(runs(std::process::id()));
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "exit"])
            .spawn()
            .unwrap();
        child.wait().unwrap();
        assert!(!runs(child.id()));
    }

    fn img() -> zc_video::Image {
        zc_video::Image {
            width: 1,
            height: 1,
            rgba: vec![0; 4],
        }
    }

    #[test]
    fn bunched_frames_are_spread_out() {
        let mut p = Pacer::default();
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        // Steady 30 fps: each frame is shown the moment it arrives.
        let mut shown = vec![];
        for i in 0..20u64 {
            let t = ms(i * 33);
            p.push(t, img());
            assert!(p.due(t).is_some(), "frame {i} held back");
            shown.push(t);
        }
        // Then three arrive at once: shown one per ~frame, not together.
        let t = ms(20 * 33 + 60);
        for _ in 0..3 {
            p.push(t, img());
        }
        assert!(p.due(t).is_some());
        assert!(p.due(t).is_none(), "second of the burst shown at once");
        let mut times = vec![];
        let mut now = t;
        while times.len() < 2 {
            now += p.wait(now).max(Duration::from_millis(1));
            if p.due(now).is_some() {
                times.push(now.duration_since(t).as_millis());
            }
        }
        assert!((20..40).contains(&times[0]), "{times:?}");
        assert!((45..75).contains(&times[1]), "{times:?}");
    }

    #[test]
    fn volume_moves_evenly_by_ear() {
        let db = |p: f32| 20.0 * loudness(p).log10();
        assert_eq!(loudness(1.0), 1.0);
        // 150% is about twice as loud (+10 dB); 70% clearly quieter than
        // the old straight 0.7 (-3 dB).
        assert!((db(1.5) - 10.0).abs() < 0.3, "{}", db(1.5));
        assert!(db(0.7) < -8.0, "{}", db(0.7));
        // 200%, the top, about three times as loud.
        assert!((db(2.0) - 17.2).abs() < 0.3, "{}", db(2.0));
        assert_eq!(loudness(0.0), 0.0);
        assert_eq!(loudness(9.0), loudness(MAX_GAIN));
    }

    #[test]
    fn redundant_packets_round_trip() {
        let g = GroupId([7; 16]);
        let b = red_packet(g, 100, &[vec![1, 2], vec![3]], &[9, 9, 9]);
        assert_eq!(b[0], KIND_VOICE_RED);
        let parts = split_red(100, &b[AUDIO_HEADER..]).unwrap();
        assert_eq!(
            parts,
            vec![
                (98, &[1u8, 2][..]),
                (99, &[3u8][..]),
                (100, &[9u8, 9, 9][..])
            ]
        );
        assert!(split_red(1, &[5]).is_none(), "too many copies");
        assert!(split_red(1, &[1, 9, 0]).is_none(), "cut short");
    }

    /// Feeds sequence numbers and returns the loss reported at the end.
    fn loss_of(seqs: impl Iterator<Item = u32>) -> Option<u16> {
        let mut r = Reception::default();
        let mut report = None;
        let mut last = 0;
        for s in seqs {
            report = report.or(r.note(s));
            last = s;
        }
        r.since = Some(Instant::now() - REPORT_EVERY);
        r.note(last + 1).or(report)
    }

    #[test]
    fn loss_is_counted_but_pauses_are_not() {
        // 100 frames with every tenth lost, a long pause, then 20 more.
        let permille = loss_of((0..100u32).filter(|s| s % 10 != 5).chain(500..520)).unwrap();
        assert!((80..=100).contains(&permille), "{permille}");
        assert_eq!(redundancy_for(0), 0);
        assert_eq!(redundancy_for(20), 1);
        assert_eq!(redundancy_for(100), 2);
    }

    #[test]
    fn short_gate_pauses_between_words_are_not_loss() {
        // Words of 12 frames with 4 to 8 silent frames between them.
        let mut seqs = vec![];
        let mut s = 0u32;
        for pause in [4u32, 8, 5, 6, 7, 4, 8, 5] {
            seqs.extend(s..s + 12);
            s += 12 + pause;
        }
        seqs.extend(s..s + 12);
        assert_eq!(loss_of(seqs.into_iter()), Some(0));
    }

    #[test]
    fn single_dropped_frames_still_count() {
        let permille = loss_of((0..100u32).filter(|s| s % 5 == 1)).unwrap();
        // Every fifth frame kept means four missing between each: pauses.
        assert_eq!(permille, 0);
        let permille = loss_of((0..100u32).filter(|s| s % 5 != 1)).unwrap();
        assert!((190..=210).contains(&permille), "{permille}");
    }

    #[test]
    fn silence_ends_the_window() {
        let mut r = Reception::default();
        for s in (0..30u32).filter(|s| s % 3 != 1) {
            r.note(s);
        }
        r.last_at = Some(Instant::now() - SPEECH_SILENCE * 2);
        r.note(100);
        assert_eq!((r.expected, r.lost), (1, 0));
    }
}
