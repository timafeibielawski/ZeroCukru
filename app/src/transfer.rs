//! Shared files, fetched in pieces the way torrent clients do it.
//!
//! - Every member who has a file can send it, so a download pulls
//!   pieces from all of them at once instead of from the sharer alone.
//! - Each piece is checked against the file's piece list as it lands and
//!   kept on disk, so a dropped download picks up where it stopped (even
//!   after a restart) and a damaged piece is simply fetched again.
//! - The finished file is checked against the id in the group's message:
//!   a piece list from someone other than the sharer can't slip in a
//!   different file.
//! - Upload and download stay within the speed limits in Settings, with a
//!   lower limit while in a call or a stream so voice never stutters.
//!
//! Wire format, on file streams: a 4-byte length, a [`FileMsg`], and for
//! [`FileMsg::Piece`] the piece's bytes.

use std::collections::{HashMap, HashSet};
use std::sync::PoisonError;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use zc_core::{GroupId, PeerId};
use zc_files::{FileId, Manifest, PIECE, Vault};
use zc_net::{Node, RecvStream};

use crate::AppResult;
use crate::media::{Internal, MediaShared};

/// Pieces asked of one member at a time: enough to keep a fast link busy.
const PIECES_PER_SOURCE: usize = 4;
/// A piece asked for and not here after this goes to someone else.
const PIECE_TIMEOUT: Duration = Duration::from_secs(30);
/// How often everyone is asked again who has the file (newcomers, and
/// members who came online).
const ASK_AGAIN: Duration = Duration::from_secs(15);
/// With nobody who has it online for this long, the download pauses.
const GIVE_UP: Duration = Duration::from_secs(5 * 60);
/// Bad pieces a member may send before we stop asking them.
const MAX_STRIKES: u8 = 3;
/// Largest [`FileMsg`] (a piece list is 32 bytes a piece).
const MAX_MSG: usize = 4 << 20;
const PROGRESS_EVERY: Duration = Duration::from_millis(400);

#[derive(Serialize, Deserialize)]
pub enum FileMsg {
    /// "Send me the piece list (if `manifest`) and these pieces."
    Want {
        group: GroupId,
        id: [u8; 32],
        manifest: bool,
        pieces: Vec<u32>,
    },
    Manifest {
        id: [u8; 32],
        manifest: Manifest,
    },
    /// "I don't have it (or you may not have it)."
    NotHere {
        id: [u8; 32],
    },
    /// The piece's bytes follow.
    Piece {
        id: [u8; 32],
        index: u32,
    },
}

/// Speed limits, in KB/s (0: none).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpeedLimits {
    pub up: u32,
    pub down: u32,
    /// Hold files to `busy` while in a call or a stream.
    pub slow_when_busy: bool,
    pub busy: u32,
}

impl Default for SpeedLimits {
    fn default() -> Self {
        Self {
            up: 0,
            down: 0,
            slow_when_busy: true,
            busy: 1000,
        }
    }
}

impl SpeedLimits {
    /// Bytes a second for uploads (`up`) or downloads; `None`: no limit.
    fn rate(&self, up: bool, busy: bool) -> Option<f64> {
        let base = if up { self.up } else { self.down };
        let mut kbs = (base > 0).then_some(base);
        if busy && self.slow_when_busy && self.busy > 0 {
            kbs = Some(kbs.map_or(self.busy, |k| k.min(self.busy)));
        }
        kbs.map(|k| k as f64 * 1024.0)
    }
}

/// A token bucket: bytes trickle in at the limit, up to one second's
/// worth (and never less than a piece, so a piece can always go).
#[derive(Default)]
struct Bucket(Mutex<Option<(f64, Instant)>>);

impl Bucket {
    /// Takes `n` bytes if they are there.
    fn try_take(&self, n: usize, rate: Option<f64>) -> bool {
        let Some(rate) = rate else { return true };
        let cap = rate.max(PIECE as f64);
        let mut b = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        let (tokens, at) = b.get_or_insert((cap, now));
        *tokens = (*tokens + now.duration_since(*at).as_secs_f64() * rate).min(cap);
        *at = now;
        if *tokens >= n as f64 {
            *tokens -= n as f64;
            true
        } else {
            false
        }
    }

    /// Waits until `n` bytes are there and takes them.
    async fn take(&self, n: usize, rate: impl Fn() -> Option<f64>) {
        while !self.try_take(n, rate()) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// What a download is told about from the network.
enum DlEvent {
    Manifest {
        from: PeerId,
        manifest: Manifest,
    },
    NotHere {
        from: PeerId,
    },
    Piece {
        from: PeerId,
        index: usize,
        data: Vec<u8>,
    },
    /// More members to ask.
    Candidates(Vec<PeerId>),
}

pub struct Transfers {
    node: Node,
    vault: Arc<Vault>,
    internal: mpsc::UnboundedSender<Internal>,
    downloads: Arc<Mutex<HashMap<FileId, mpsc::UnboundedSender<DlEvent>>>>,
    /// Where the speed limits live (Settings changes them there).
    shared: Arc<MediaShared>,
    /// In a call, sharing or watching.
    busy: AtomicBool,
    up: Bucket,
    down: Bucket,
}

/// A download that is going.
pub struct Download {
    pub group: GroupId,
    pub id: FileId,
    pub size: u64,
    /// Who shared it: their piece list wins over anyone else's.
    pub author: PeerId,
    /// Everyone to ask (members of the group but us).
    pub candidates: Vec<PeerId>,
}

impl Transfers {
    pub fn new(
        node: Node,
        vault: Arc<Vault>,
        internal: mpsc::UnboundedSender<Internal>,
        shared: Arc<MediaShared>,
    ) -> Arc<Self> {
        Arc::new(Self {
            node,
            vault,
            internal,
            downloads: Arc::default(),
            shared,
            busy: AtomicBool::new(false),
            up: Bucket::default(),
            down: Bucket::default(),
        })
    }

    pub fn set_busy(&self, busy: bool) {
        self.busy.store(busy, Ordering::Relaxed);
    }

    fn rate(&self, up: bool) -> Option<f64> {
        self.shared
            .speed()
            .rate(up, self.busy.load(Ordering::Relaxed))
    }

    pub fn downloading(&self, id: FileId) -> bool {
        self.downloads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&id)
    }

    /// Starts (or resumes) a download; a second call for one that is going
    /// just adds members to ask.
    pub fn download(self: &Arc<Self>, d: Download) {
        let mut map = self
            .downloads
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(tx) = map.get(&d.id) {
            let _ = tx.send(DlEvent::Candidates(d.candidates));
            return;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        map.insert(d.id, tx);
        drop(map);
        let me = self.clone();
        tokio::spawn(async move {
            let id = d.id;
            let result = me.run(d, rx).await;
            me.downloads
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&id);
            let _ = me.internal.send(Internal::FileReceived {
                id,
                result: result.map_err(|e| e.to_string()),
            });
        });
    }

    /// Answers a member's request; the app has checked they may have it.
    pub fn serve(self: &Arc<Self>, to: PeerId, id: FileId, manifest: bool, pieces: Vec<u32>) {
        let me = self.clone();
        tokio::spawn(async move {
            if manifest {
                let vault = me.vault.clone();
                match tokio::task::spawn_blocking(move || vault.manifest(id)).await {
                    Ok(Ok(m)) => {
                        let msg = FileMsg::Manifest {
                            id: id.0,
                            manifest: m,
                        };
                        let _ = me.send(to, &msg, &[]).await;
                    }
                    _ => {
                        me.refuse(to, id);
                        return;
                    }
                }
            }
            for index in pieces.into_iter().take(PIECES_PER_SOURCE * 2) {
                let vault = me.vault.clone();
                let piece = tokio::task::spawn_blocking(move || vault.piece(id, index as usize));
                let Ok(Ok(data)) = piece.await else {
                    me.refuse(to, id);
                    return;
                };
                me.up.take(data.len(), || me.rate(true)).await;
                let msg = FileMsg::Piece { id: id.0, index };
                if me.send(to, &msg, &data).await.is_err() {
                    return;
                }
            }
        });
    }

    pub fn refuse(self: &Arc<Self>, to: PeerId, id: FileId) {
        let me = self.clone();
        tokio::spawn(async move {
            let _ = me.send(to, &FileMsg::NotHere { id: id.0 }, &[]).await;
        });
    }

    async fn send(&self, to: PeerId, msg: &FileMsg, body: &[u8]) -> AppResult<()> {
        let head = postcard::to_allocvec(msg)?;
        let mut s = self.node.open_file(to).await?;
        s.write_all(&(head.len() as u32).to_le_bytes()).await?;
        s.write_all(&head).await?;
        s.write_all(body).await?;
        s.finish()?;
        Ok(())
    }

    fn ask(
        self: &Arc<Self>,
        to: PeerId,
        group: GroupId,
        id: FileId,
        manifest: bool,
        pieces: Vec<u32>,
    ) {
        let me = self.clone();
        tokio::spawn(async move {
            let msg = FileMsg::Want {
                group,
                id: id.0,
                manifest,
                pieces,
            };
            let _ = me.send(to, &msg, &[]).await;
        });
    }

    /// A file stream came in. Requests go to the app (`Internal::FileWant`)
    /// to be checked; answers go to the download they belong to.
    pub fn on_stream(self: &Arc<Self>, from: PeerId, mut stream: RecvStream) {
        let me = self.clone();
        tokio::spawn(async move {
            let mut len = [0u8; 4];
            if stream.read_exact(&mut len).await.is_err() {
                return;
            }
            let len = u32::from_le_bytes(len) as usize;
            if len > MAX_MSG {
                return;
            }
            let mut head = vec![0u8; len];
            if stream.read_exact(&mut head).await.is_err() {
                return;
            }
            let Ok(msg) = postcard::from_bytes::<FileMsg>(&head) else {
                return;
            };
            let route = |id: [u8; 32], ev: DlEvent| {
                if let Some(tx) = me
                    .downloads
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(&FileId(id))
                {
                    let _ = tx.send(ev);
                }
            };
            match msg {
                FileMsg::Want {
                    group,
                    id,
                    manifest,
                    pieces,
                } => {
                    let _ = me.internal.send(Internal::FileWant {
                        from,
                        group,
                        id: FileId(id),
                        manifest,
                        pieces,
                    });
                }
                FileMsg::Manifest { id, manifest } => {
                    route(id, DlEvent::Manifest { from, manifest });
                }
                FileMsg::NotHere { id } => route(id, DlEvent::NotHere { from }),
                FileMsg::Piece { id, index } => {
                    if !me.downloading(FileId(id)) {
                        return;
                    }
                    let Ok(data) = stream.read_to_end(PIECE).await else {
                        return;
                    };
                    route(
                        id,
                        DlEvent::Piece {
                            from,
                            index: index as usize,
                            data,
                        },
                    );
                }
            }
        });
    }

    async fn run(
        self: &Arc<Self>,
        d: Download,
        mut rx: mpsc::UnboundedReceiver<DlEvent>,
    ) -> AppResult<()> {
        let id = d.id;
        let vault = self.vault.clone();
        // A download that was under way picks up its pieces.
        let mut manifest = vault.partial_manifest(id).filter(|m| m.fits(d.size));
        let mut from_author = false;
        let mut have = manifest
            .as_ref()
            .map(|m| vault.have(id, m))
            .unwrap_or_default();
        let mut candidates: HashSet<PeerId> = d.candidates.iter().copied().collect();
        candidates.insert(d.author);
        let mut sources: HashMap<PeerId, Source> = HashMap::new();
        let mut bad: HashSet<PeerId> = HashSet::new();
        let mut asked = Instant::now() - ASK_AGAIN;
        let mut last_progress = Instant::now();
        let mut reported = Instant::now() - PROGRESS_EVERY;
        let mut tick = tokio::time::interval(Duration::from_millis(200));
        loop {
            if let Some(m) = &manifest
                && have.iter().all(|h| *h)
            {
                let total = m.count() as u32;
                self.progress(id, total, total, sources.len());
                let v = vault.clone();
                tokio::task::spawn_blocking(move || v.finish_partial(id))
                    .await?
                    .map_err(|_| "the file did not match what was shared; download it again")?;
                return Ok(());
            }
            if asked.elapsed() >= ASK_AGAIN {
                asked = Instant::now();
                for p in candidates.difference(&bad) {
                    self.ask(*p, d.group, id, true, vec![]);
                }
            }
            if sources.is_empty() && last_progress.elapsed() >= GIVE_UP {
                return Err("nobody who has it is online. Download it again later: \
                     it picks up where it stopped"
                    .into());
            }
            tokio::select! {
                ev = rx.recv() => {
                    let Some(ev) = ev else { return Err("stopped".into()) };
                    match ev {
                        DlEvent::Candidates(more) => {
                            candidates.extend(more);
                            asked = Instant::now() - ASK_AGAIN;
                        }
                        DlEvent::Manifest { from, manifest: m } => {
                            if bad.contains(&from) || !m.fits(d.size) {
                                continue;
                            }
                            let author = from == d.author;
                            match &manifest {
                                Some(cur) if *cur == m => {}
                                // The sharer's own list replaces anyone else's.
                                Some(_) if author && !from_author => {
                                    vault.discard_partial(id)?;
                                    manifest = None;
                                    sources.clear();
                                }
                                Some(_) => {
                                    bad.insert(from);
                                    continue;
                                }
                                None => {}
                            }
                            if manifest.is_none() {
                                vault.start_partial(id, &m)?;
                                have = vault.have(id, &m);
                                manifest = Some(m);
                            }
                            from_author |= author;
                            sources.entry(from).or_default();
                            last_progress = Instant::now();
                        }
                        DlEvent::NotHere { from } => {
                            sources.remove(&from);
                        }
                        DlEvent::Piece { from, index, data } => {
                            let Some(m) = &manifest else { continue };
                            if let Some(s) = sources.get_mut(&from) {
                                s.asked.remove(&index);
                            }
                            if have.get(index).copied() != Some(false) {
                                continue;
                            }
                            if !m.check(index, &data) {
                                let s = sources.entry(from).or_default();
                                s.strikes += 1;
                                if s.strikes >= MAX_STRIKES {
                                    sources.remove(&from);
                                    bad.insert(from);
                                }
                                continue;
                            }
                            let v = vault.clone();
                            tokio::task::spawn_blocking(move || v.put_piece(id, index, &data))
                                .await??;
                            have[index] = true;
                            last_progress = Instant::now();
                        }
                    }
                }
                _ = tick.tick() => {}
            }
            let Some(m) = &manifest else { continue };
            // Pieces nobody answered for go to someone else.
            for s in sources.values_mut() {
                let before = s.asked.len();
                s.asked.retain(|_, at| at.elapsed() < PIECE_TIMEOUT);
                s.strikes = s.strikes.saturating_add((before - s.asked.len()) as u8);
            }
            sources.retain(|p, s| {
                let keep = s.strikes < MAX_STRIKES;
                if !keep {
                    bad.insert(*p);
                }
                keep
            });
            // Hand out missing pieces, a few to each member that has the
            // file, within the download limit.
            let busy: HashSet<usize> = sources
                .values()
                .flat_map(|s| s.asked.keys().copied())
                .collect();
            let mut missing = (0..m.count()).filter(|i| !have[*i] && !busy.contains(i));
            let mut peers: Vec<_> = sources.keys().copied().collect();
            peers.sort_by_key(|p| sources[p].asked.len());
            'hand_out: for p in peers {
                let s = sources.get_mut(&p).expect("listed above");
                let mut batch = vec![];
                while s.asked.len() < PIECES_PER_SOURCE {
                    let Some(i) = missing.next() else { break };
                    if !self.down.try_take(m.piece_len(i), self.rate(false)) {
                        if !batch.is_empty() {
                            self.ask(p, d.group, id, false, batch);
                        }
                        break 'hand_out;
                    }
                    s.asked.insert(i, Instant::now());
                    batch.push(i as u32);
                }
                if !batch.is_empty() {
                    self.ask(p, d.group, id, false, batch);
                }
            }
            if reported.elapsed() >= PROGRESS_EVERY {
                reported = Instant::now();
                let done = have.iter().filter(|h| **h).count() as u32;
                self.progress(id, done, m.count() as u32, sources.len());
            }
        }
    }

    fn progress(&self, id: FileId, done: u32, total: u32, sources: usize) {
        let _ = self.internal.send(Internal::FileProgress {
            id,
            done,
            total,
            sources: sources as u32,
        });
    }
}

/// A member who has the file.
#[derive(Default)]
struct Source {
    /// Pieces asked of them, and when.
    asked: HashMap<usize, Instant>,
    strikes: u8,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_combine() {
        let l = SpeedLimits {
            up: 500,
            down: 0,
            slow_when_busy: true,
            busy: 200,
        };
        assert_eq!(l.rate(true, false), Some(500.0 * 1024.0));
        assert_eq!(l.rate(false, false), None);
        assert_eq!(l.rate(true, true), Some(200.0 * 1024.0));
        assert_eq!(l.rate(false, true), Some(200.0 * 1024.0));
        let off = SpeedLimits {
            slow_when_busy: false,
            ..l
        };
        assert_eq!(off.rate(false, true), None);
    }

    #[test]
    fn bucket_holds_to_the_rate() {
        let b = Bucket::default();
        let rate = Some(PIECE as f64); // one piece a second
        assert!(b.try_take(PIECE, rate));
        assert!(!b.try_take(PIECE, rate));
        assert!(b.try_take(PIECE, None));
    }
}
