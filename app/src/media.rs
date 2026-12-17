//! Real-time media: voice calls, screen sharing, the radio and file
//! transfers.
//!
//! Who is in voice, who shares a screen and the radio queue are signalled
//! through encrypted group messages (see `app.rs`). The media itself goes
//! straight between members over QUIC, whose keys are bound to their
//! identities (see zc-net), so it is end-to-end encrypted without relays or
//! servers in the middle.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use zc_core::{GroupId, PeerId};
use zc_files::{FileId, Vault};
use zc_net::{Bytes, Node, RecvStream};
use zc_video::Quality;
use zc_voice::{Audio, AudioSettings, Mixer, TrackKey, TrackKind};

use crate::AppResult;

const KIND_VOICE: u8 = 1;
const KIND_RADIO: u8 = 2;
const KIND_KEYFRAME: u8 = 3;
/// kind (1) + group tag (4) + sequence number (4).
const AUDIO_HEADER: usize = 9;
/// group tag (4) + sequence number (4) + keyframe flag (1).
const FRAME_HEADER: usize = 9;
/// Frames queued per viewer before we skip to the next keyframe.
const VIEWER_QUEUE: usize = 3;
const MAX_FILE_HEADER: usize = 1024;
const KEYFRAME_INTERVAL: Duration = Duration::from_secs(1);

/// Four bytes of the group id, so packets for another group are dropped.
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

/// Work that finishes in the background and needs the app's attention.
pub enum Internal {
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
    FileSent {
        name: String,
        to: PeerId,
        result: Result<(), String>,
    },
    /// Screen sharing stopped by itself (say, the window was closed).
    ShareEnded { id: u64, reason: String },
}

#[derive(Serialize, Deserialize)]
struct FileHeader {
    id: [u8; 32],
    size: u64,
}

struct Expected {
    from: PeerId,
    name: String,
    size: u64,
}

/// What the window reads many times a second, without going through the
/// app: talk levels, the latest video frame, and the call controls.
pub struct MediaShared {
    mixer: Mutex<Option<Arc<Mutex<Mixer>>>>,
    audio: Mutex<Option<Arc<AudioSettings>>>,
    call_group: Mutex<Option<GroupId>>,
    video: Mutex<Option<(u64, Arc<zc_video::Image>)>>,
    video_gen: AtomicU64,
    muted: AtomicBool,
    deafened: AtomicBool,
    vhs: AtomicBool,
    /// Where the tape-effect choice is kept between runs.
    prefs: Mutex<Option<std::path::PathBuf>>,
    voice_volume: AtomicU32,
    radio_volume: AtomicU32,
    repaint: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// Our own outgoing stream, while sharing.
    preview: Mutex<Option<Arc<zc_video::Preview>>>,
}

impl MediaShared {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            mixer: Mutex::new(None),
            audio: Mutex::new(None),
            call_group: Mutex::new(None),
            video: Mutex::new(None),
            video_gen: AtomicU64::new(0),
            muted: AtomicBool::new(false),
            deafened: AtomicBool::new(false),
            vhs: AtomicBool::new(true),
            prefs: Mutex::new(None),
            voice_volume: AtomicU32::new(1.0f32.to_bits()),
            radio_volume: AtomicU32::new(0.6f32.to_bits()),
            repaint: Mutex::new(None),
            preview: Mutex::new(None),
        })
    }

    /// The window registers how to wake itself when a video frame arrives.
    pub fn set_repaint(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.repaint.lock().unwrap() = Some(Box::new(f));
    }

    fn repaint(&self) {
        if let Some(f) = &*self.repaint.lock().unwrap() {
            f();
        }
    }

    /// Voice loudness per member (by public key), for talk indicators.
    pub fn levels(&self) -> HashMap<[u8; 32], f32> {
        let Some(mixer) = self.mixer.lock().unwrap().clone() else {
            return HashMap::new();
        };
        let levels = mixer.lock().unwrap().levels();
        levels
            .into_iter()
            .filter(|(k, _)| k.kind == TrackKind::Voice)
            .map(|(k, l)| (k.peer, l))
            .collect()
    }

    pub fn mic_level(&self) -> f32 {
        self.audio
            .lock()
            .unwrap()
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

    /// The faint worn-tape colour on voices we hear; on by default.
    pub fn vhs(&self) -> bool {
        self.vhs.load(Ordering::Relaxed)
    }

    pub fn set_vhs(&self, v: bool) {
        self.vhs.store(v, Ordering::Relaxed);
        self.with_mixer(|m| m.vhs = v);
        if let Some(path) = &*self.prefs.lock().unwrap() {
            let _ = std::fs::write(path, if v { "vhs=on\n" } else { "vhs=off\n" });
        }
    }

    /// Reads the saved audio choices from `dir` and saves changes there.
    pub fn load_prefs(&self, dir: &std::path::Path) {
        let path = dir.join("audio.prefs");
        if let Ok(text) = std::fs::read_to_string(&path) {
            self.vhs.store(!text.contains("vhs=off"), Ordering::Relaxed);
        }
        *self.prefs.lock().unwrap() = Some(path);
    }

    pub fn voice_volume(&self) -> f32 {
        f32::from_bits(self.voice_volume.load(Ordering::Relaxed))
    }

    pub fn radio_volume(&self) -> f32 {
        f32::from_bits(self.radio_volume.load(Ordering::Relaxed))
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
        if let Some(a) = &*self.audio.lock().unwrap() {
            a.muted.store(self.muted(), Ordering::Relaxed);
        }
    }

    pub fn set_voice_volume(&self, v: f32) {
        self.voice_volume.store(v.to_bits(), Ordering::Relaxed);
        self.with_mixer(|m| m.voice_volume = v);
    }

    pub fn set_radio_volume(&self, v: f32) {
        self.radio_volume.store(v.to_bits(), Ordering::Relaxed);
        self.with_mixer(|m| m.radio_volume = v);
    }

    fn with_mixer(&self, f: impl FnOnce(&mut Mixer)) {
        if let Some(m) = &*self.mixer.lock().unwrap() {
            f(&mut m.lock().unwrap());
        }
    }

    /// What we are sharing, as we see it; ask it for frames only while it
    /// is on screen.
    pub fn preview(&self) -> Option<Arc<zc_video::Preview>> {
        self.preview.lock().unwrap().clone()
    }

    /// The newest decoded frame of the screen we watch, with a counter that
    /// changes on every new frame.
    pub fn video(&self) -> Option<(u64, Arc<zc_video::Image>)> {
        self.video.lock().unwrap().clone()
    }

    fn set_video(&self, image: zc_video::Image) {
        let n = self.video_gen.fetch_add(1, Ordering::Relaxed) + 1;
        *self.video.lock().unwrap() = Some((n, Arc::new(image)));
        self.repaint();
    }

    fn clear_video(&self) {
        *self.video.lock().unwrap() = None;
        self.repaint();
    }

    fn attach(&self, g: GroupId, audio: &Audio) {
        audio.settings.muted.store(self.muted(), Ordering::Relaxed);
        {
            let mut m = audio.mixer.lock().unwrap();
            m.deafened = self.deafened();
            m.vhs = self.vhs();
            m.voice_volume = self.voice_volume();
            m.radio_volume = self.radio_volume();
        }
        *self.mixer.lock().unwrap() = Some(audio.mixer.clone());
        *self.audio.lock().unwrap() = Some(audio.settings.clone());
        *self.call_group.lock().unwrap() = Some(g);
    }

    fn detach(&self) {
        *self.mixer.lock().unwrap() = None;
        *self.audio.lock().unwrap() = None;
        *self.call_group.lock().unwrap() = None;
    }

    /// Plays a packet if we are in a call in group `g`.
    fn push_audio(&self, g: GroupId, key: TrackKey, seq: u32, payload: &[u8]) {
        if *self.call_group.lock().unwrap() != Some(g) {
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
    quality: Quality,
    share: zc_video::Share,
    viewers: Arc<Mutex<HashMap<PeerId, Viewer>>>,
}

struct Watching {
    group: GroupId,
    peer: PeerId,
    tx: std::sync::mpsc::SyncSender<Vec<u8>>,
}

struct RadioPlayer {
    group: GroupId,
    _player: zc_radio::Player,
}

pub struct Media {
    node: Node,
    me: PeerId,
    pub shared: Arc<MediaShared>,
    vault: Arc<Vault>,
    internal: mpsc::UnboundedSender<Internal>,
    /// Members in voice per group, minus us: who gets our audio, and
    /// whose voice we play.
    targets: HashMap<GroupId, Arc<Mutex<Vec<PeerId>>>>,
    /// Whose radio we play, per group.
    djs: HashMap<GroupId, PeerId>,
    call: Option<Call>,
    share: Option<Outgoing>,
    watch: Option<Watching>,
    radio: Option<RadioPlayer>,
    radio_seq: Arc<AtomicU32>,
    shares: u64,
    expected: Arc<Mutex<HashMap<FileId, Expected>>>,
}

impl Media {
    pub fn new(
        node: Node,
        me: PeerId,
        vault: Arc<Vault>,
        internal: mpsc::UnboundedSender<Internal>,
    ) -> Self {
        Self {
            node,
            me,
            shared: MediaShared::new(),
            vault,
            internal,
            targets: HashMap::new(),
            djs: HashMap::new(),
            call: None,
            share: None,
            watch: None,
            radio: None,
            radio_seq: Arc::new(AtomicU32::new(0)),
            shares: 0,
            expected: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn targets(&mut self, g: GroupId) -> Arc<Mutex<Vec<PeerId>>> {
        self.targets.entry(g).or_default().clone()
    }

    /// Who receives our voice and radio in group `g`.
    pub fn set_voice_peers(&mut self, g: GroupId, peers: Vec<PeerId>) {
        let in_call = self.call_group() == Some(g);
        for p in &peers {
            if in_call {
                self.node.warm_up(*p);
            }
        }
        *self.targets(g).lock().unwrap() = peers;
    }

    pub fn set_dj(&mut self, g: GroupId, dj: Option<PeerId>) {
        match dj {
            Some(p) => self.djs.insert(g, p),
            None => self.djs.remove(&g),
        };
    }

    // ---- voice ------------------------------------------------------------

    pub fn call_group(&self) -> Option<GroupId> {
        self.call.as_ref().map(|c| c.group)
    }

    pub fn join_call(&mut self, g: GroupId) -> AppResult<()> {
        self.leave_call();
        let targets = self.targets(g);
        let node = self.node.clone();
        let audio = Audio::start(move |seq, pkt| {
            let b = audio_packet(KIND_VOICE, g, seq, &pkt);
            for p in targets.lock().unwrap().iter() {
                node.send_datagram(*p, b.clone());
            }
        })?;
        self.shared.attach(g, &audio);
        for p in self.targets(g).lock().unwrap().iter() {
            self.node.warm_up(*p);
        }
        self.call = Some(Call {
            group: g,
            _audio: audio,
        });
        Ok(())
    }

    pub fn leave_call(&mut self) {
        if self.call.take().is_some() {
            self.shared.detach();
        }
    }

    pub fn on_datagram(&mut self, from: PeerId, data: &[u8]) {
        if data.len() < AUDIO_HEADER {
            return;
        }
        let tag: [u8; 4] = data[1..5].try_into().expect("4 bytes");
        let seq = u32::from_le_bytes(data[5..9].try_into().expect("4 bytes"));
        let payload = &data[AUDIO_HEADER..];
        match data[0] {
            KIND_VOICE | KIND_RADIO => {
                let Some(g) = self.call_group().filter(|g| gtag(*g) == tag) else {
                    return;
                };
                // Only members in this call speak, and only the DJ plays music.
                let kind = if data[0] == KIND_VOICE {
                    if !self.targets(g).lock().unwrap().contains(&from) {
                        return;
                    }
                    TrackKind::Voice
                } else {
                    if self.djs.get(&g) != Some(&from) {
                        return;
                    }
                    TrackKind::Radio
                };
                let key = TrackKey { peer: from.0, kind };
                self.shared.push_audio(g, key, seq, payload);
            }
            KIND_KEYFRAME => {
                if let Some(s) = &self.share
                    && gtag(s.group) == tag
                    && s.viewers.lock().unwrap().contains_key(&from)
                {
                    s.share.request_keyframe();
                }
            }
            _ => {}
        }
    }

    // ---- screen sharing ---------------------------------------------------

    pub fn sharing(&self) -> Option<(GroupId, Quality, usize)> {
        self.share
            .as_ref()
            .map(|s| (s.group, s.quality, s.viewers.lock().unwrap().len()))
    }

    /// Which share is running, to match [`Internal::ShareEnded`].
    pub fn share_id(&self) -> Option<u64> {
        self.share.as_ref().map(|s| s.id)
    }

    pub fn start_share(
        &mut self,
        g: GroupId,
        source: zc_video::Source,
        quality: Quality,
    ) -> AppResult<()> {
        self.stop_share();
        self.shares += 1;
        let id = self.shares;
        let internal = self.internal.clone();
        let viewers: Arc<Mutex<HashMap<PeerId, Viewer>>> = Arc::default();
        let v = viewers.clone();
        let tag = gtag(g);
        let mut seq: u32 = 0;
        let mut last_key = Instant::now() - KEYFRAME_INTERVAL;
        let on_frame = move |f: zc_video::EncodedFrame| {
            seq = seq.wrapping_add(1);
            let mut b = Vec::with_capacity(FRAME_HEADER + f.data.len());
            b.extend_from_slice(&tag);
            b.extend_from_slice(&seq.to_le_bytes());
            b.push(f.keyframe as u8);
            b.extend_from_slice(&f.data);
            let b = Bytes::from(b);
            let mut want_key = false;
            for viewer in v.lock().unwrap().values_mut() {
                if viewer.need_key && !f.keyframe {
                    want_key = true;
                    continue;
                }
                match viewer.tx.try_send(b.clone()) {
                    Ok(()) => viewer.need_key = false,
                    // The viewer's link is behind: skip to the next keyframe.
                    Err(_) => {
                        viewer.need_key = true;
                        want_key = true;
                    }
                }
            }
            // Keyframes are big; asking too often would make a slow link worse.
            if want_key && last_key.elapsed() >= KEYFRAME_INTERVAL {
                last_key = Instant::now();
                return true;
            }
            false
        };
        let on_end = move |reason| {
            let _ = internal.send(Internal::ShareEnded { id, reason });
        };
        let share = zc_video::Share::start(source, quality, on_frame, on_end)?;
        *self.shared.preview.lock().unwrap() = Some(share.preview());
        self.share = Some(Outgoing {
            id,
            group: g,
            quality,
            share,
            viewers,
        });
        Ok(())
    }

    pub fn stop_share(&mut self) {
        self.share = None;
        *self.shared.preview.lock().unwrap() = None;
    }

    pub fn add_viewer(&mut self, g: GroupId, peer: PeerId) {
        let Some(s) = &self.share else { return };
        if s.group != g {
            return;
        }
        let (tx, mut rx) = mpsc::channel::<Bytes>(VIEWER_QUEUE);
        let node = self.node.clone();
        let task = tokio::spawn(async move {
            while let Some(frame) = rx.recv().await {
                let _ = node.send_frame(peer, &frame).await;
            }
        });
        s.viewers.lock().unwrap().insert(
            peer,
            Viewer {
                tx,
                need_key: true,
                task,
            },
        );
        s.share.request_keyframe();
    }

    pub fn remove_viewer(&mut self, peer: PeerId) {
        if let Some(s) = &self.share {
            s.viewers.lock().unwrap().remove(&peer);
        }
    }

    pub fn watching(&self) -> Option<(GroupId, PeerId)> {
        self.watch.as_ref().map(|w| (w.group, w.peer))
    }

    pub fn watch(&mut self, g: GroupId, peer: PeerId) {
        self.stop_watch();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(8);
        let shared = self.shared.clone();
        let node = self.node.clone();
        let tag = gtag(g);
        let _ = std::thread::Builder::new()
            .name("zc-video-decoder".into())
            .spawn(move || decode_loop(rx, shared, node, peer, tag));
        self.watch = Some(Watching { group: g, peer, tx });
    }

    pub fn stop_watch(&mut self) {
        if self.watch.take().is_some() {
            self.shared.clear_video();
        }
    }

    pub fn on_frame(&mut self, from: PeerId, data: Vec<u8>) {
        if let Some(w) = &self.watch
            && w.peer == from
        {
            let _ = w.tx.try_send(data);
        }
    }

    // ---- radio ------------------------------------------------------------

    pub fn radio_play(&mut self, g: GroupId, track: zc_radio::Fetched) {
        self.radio = None;
        let targets = self.targets(g);
        let node = self.node.clone();
        let shared = self.shared.clone();
        let internal = self.internal.clone();
        let me = self.me;
        let player = zc_radio::Player::start(
            track,
            self.radio_seq.clone(),
            move |seq, pkt| {
                let b = audio_packet(KIND_RADIO, g, seq, &pkt);
                for p in targets.lock().unwrap().iter() {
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
        );
        self.radio = Some(RadioPlayer {
            group: g,
            _player: player,
        });
    }

    pub fn radio_stop(&mut self) {
        self.radio = None;
    }

    pub fn radio_group(&self) -> Option<GroupId> {
        self.radio.as_ref().map(|r| r.group)
    }

    // ---- files ------------------------------------------------------------

    /// Accept this file from `from` when it arrives.
    pub fn expect_file(&self, id: FileId, from: PeerId, name: String, size: u64) {
        self.expected
            .lock()
            .unwrap()
            .insert(id, Expected { from, name, size });
    }

    pub fn send_file(&self, to: PeerId, id: FileId) {
        let node = self.node.clone();
        let vault = self.vault.clone();
        let internal = self.internal.clone();
        tokio::spawn(async move {
            let mut sent_name = String::new();
            let result: AppResult<()> = async {
                let (name, data) = tokio::task::spawn_blocking(move || vault.get(id)).await??;
                sent_name = name;
                let header = postcard::to_allocvec(&FileHeader {
                    id: id.0,
                    size: data.len() as u64,
                })?;
                let mut s = node.open_file(to).await?;
                s.write_all(&(header.len() as u32).to_le_bytes()).await?;
                s.write_all(&header).await?;
                s.write_all(&data).await?;
                s.finish()?;
                // Wait until the receiver has read it all before reporting.
                let _ = s.stopped().await;
                Ok(())
            }
            .await;
            let _ = internal.send(Internal::FileSent {
                name: sent_name,
                to,
                result: result.map_err(|e| e.to_string()),
            });
        });
    }

    pub fn on_file(&self, from: PeerId, mut stream: RecvStream) {
        let expected = self.expected.clone();
        let vault = self.vault.clone();
        let internal = self.internal.clone();
        tokio::spawn(async move {
            let mut len = [0u8; 4];
            if stream.read_exact(&mut len).await.is_err() {
                return;
            }
            let len = u32::from_le_bytes(len) as usize;
            if len > MAX_FILE_HEADER {
                return;
            }
            let mut h = vec![0u8; len];
            if stream.read_exact(&mut h).await.is_err() {
                return;
            }
            let Ok(header) = postcard::from_bytes::<FileHeader>(&h) else {
                return;
            };
            let id = FileId(header.id);
            // Only files we asked this member for, at the size they announced.
            let exp = {
                let mut map = expected.lock().unwrap();
                match map.get(&id) {
                    Some(e) if e.from == from && e.size == header.size => map.remove(&id),
                    _ => None,
                }
            };
            let Some(exp) = exp else { return };
            let result: AppResult<()> = async {
                let data = stream.read_to_end(exp.size as usize).await?;
                if data.len() as u64 != exp.size || FileId::of(&data) != id {
                    return Err("the file did not match what was shared".into());
                }
                tokio::task::spawn_blocking(move || vault.put(&exp.name, &data)).await??;
                Ok(())
            }
            .await;
            let _ = internal.send(Internal::FileReceived {
                id,
                result: result.map_err(|e| e.to_string()),
            });
        });
    }
}

fn keyframe_request(tag: [u8; 4]) -> Bytes {
    let mut b = vec![KIND_KEYFRAME];
    b.extend_from_slice(&tag);
    b.extend_from_slice(&0u32.to_le_bytes());
    Bytes::from(b)
}

/// Puts frames back in order and decodes them. After a gap it waits for
/// the next keyframe (asking the streamer for one) instead of showing a
/// broken picture.
fn decode_loop(
    rx: std::sync::mpsc::Receiver<Vec<u8>>,
    shared: Arc<MediaShared>,
    node: Node,
    peer: PeerId,
    tag: [u8; 4],
) {
    let Ok(mut decoder) = zc_video::VideoDecoder::new() else {
        return;
    };
    let mut pending: BTreeMap<u32, (bool, Vec<u8>)> = BTreeMap::new();
    let mut expected: Option<u32> = None;
    let mut last_request: Option<Instant> = None;
    let ask_keyframe = |last: &mut Option<Instant>| {
        if last.is_none_or(|t| t.elapsed() >= KEYFRAME_INTERVAL) {
            node.send_datagram(peer, keyframe_request(tag));
            *last = Some(Instant::now());
        }
    };
    ask_keyframe(&mut last_request);
    while let Ok(data) = rx.recv() {
        if data.len() <= FRAME_HEADER || data[..4] != tag {
            continue;
        }
        let seq = u32::from_le_bytes(data[4..8].try_into().expect("4 bytes"));
        if expected.is_some_and(|e| seq < e) {
            continue;
        }
        pending.insert(seq, (data[8] == 1, data[FRAME_HEADER..].to_vec()));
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
                match decoder.decode(&frame) {
                    Ok(Some(img)) => shared.set_video(img),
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
