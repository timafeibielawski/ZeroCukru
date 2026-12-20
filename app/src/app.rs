//! Application logic, independent of the UI: groups, invites by vote,
//! encrypted chat with offline catch-up, the file vault, and signalling for
//! voice, screen sharing and the radio (the media itself is in `media.rs`).
//!
//! Front ends feed it commands and network events and show the lines it
//! returns; the window also draws from [`App::snapshot`].

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use zc_chat::{ChannelId, ChannelLog, Content, GroupPayload, Message};
use zc_core::crypto::SymmetricKey;
use zc_core::governance::{self, Action, Outcome, Proposal, Vote};
use zc_core::{GroupId, Identity, Incoming, MlsClient, PeerId, crypto, invite};
use zc_files::{FileId, Vault};
use zc_net::{Config, Event, Node};
use zc_video::{Quality, Source};

use crate::AppResult;
use crate::archive::{self, ARCHIVE_AFTER_SECS};
use crate::media::{Internal, Media, MediaShared};
use crate::store::{self, Unlocked};

const INVITE_VALID_SECS: u64 = 7 * 24 * 3600;
/// Where the network port is kept between runs (in the profile folder).
pub const PORT_FILE: &str = "net.port";
/// Files go in pieces from disk and from everyone who has them, so they
/// no longer need to fit in memory.
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024 * 1024;
/// Messages per sync response, to stay well under the network message limit.
const SYNC_CHUNK: usize = 100;
const MAX_PENDING: usize = 256;
const MAX_RETRIES: u8 = 5;
const MAX_NAME: usize = 32;
const MAX_RADIO_QUEUE: usize = 50;
/// Shared files expire after this: their copies are deleted and they can no
/// longer be downloaded, so old chats don't keep the vault growing.
pub const FILE_TTL_SECS: u64 = 30 * 24 * 3600;
/// Marks the state format with remembered gone groups.
const FORMAT: [u8; 4] = *b"ZC05";
/// Channels and admins, no gone groups (1.0.4 to 1.0.9).
const FORMAT_V4: [u8; 4] = *b"ZC04";
/// How long a group we deleted or left is remembered, to tell members who
/// were away (offline, or on another version) that it is gone.
const GONE_TTL_SECS: u64 = 180 * 24 * 3600;

/// Messages between peers on the main protocol.
#[derive(Serialize, Deserialize)]
enum Wire {
    Mls(Vec<u8>),
    /// Commits that must be applied in this order.
    MlsBatch(Vec<Vec<u8>>),
    /// "I'm at this epoch; send me the commits I missed."
    CatchUp {
        group: GroupId,
        epoch: u64,
    },
    /// "That group is gone for me": deleted by a vote (the signed
    /// proposal and votes, so it can be checked), or I left it.
    Gone {
        group: GroupId,
        deleted: Option<(Proposal, Vec<Vote>)>,
    },
}

/// A group we no longer have, remembered for members who were away.
#[derive(Serialize, Deserialize, Clone)]
struct GoneGroup {
    at: u64,
    /// The vote that deleted it; `None` when we left (or it went before
    /// 1.0.10, which didn't keep the vote).
    deleted: Option<(Proposal, Vec<Vote>)>,
    addrs: BTreeMap<PeerId, Vec<u8>>,
}

#[derive(Serialize, Deserialize)]
struct JoinRequest {
    ticket: String,
    key_package: Vec<u8>,
    addr: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
enum JoinResponse {
    Accepted {
        welcome: Vec<u8>,
        name: String,
        joined: BTreeMap<PeerId, u64>,
        addrs: BTreeMap<PeerId, Vec<u8>>,
        channels: BTreeMap<ChannelId, String>,
        admins: BTreeSet<PeerId>,
    },
    Refused(String),
}

#[derive(Serialize, Deserialize, Default)]
struct GroupState {
    name: String,
    /// When each member joined: they only see messages from then on.
    joined: BTreeMap<PeerId, u64>,
    last_seen: BTreeMap<PeerId, u64>,
    addrs: BTreeMap<PeerId, Vec<u8>>,
    proposals: Vec<Proposal>,
    votes: Vec<Vote>,
    decided: BTreeSet<[u8; 16]>,
    approved_tokens: BTreeSet<[u8; 16]>,
    used_tokens: BTreeSet<[u8; 16]>,
    /// Invites we proposed; we print the ticket once the vote passes.
    my_invites: BTreeSet<[u8; 16]>,
    /// Commits keyed by the epoch they apply to, for members who were offline.
    commits: Vec<(u64, Vec<u8>)>,
    messages: Vec<Message>,
    /// Text channels by id; the group's own id is the first ("general").
    channels: BTreeMap<ChannelId, String>,
    /// Members whose vote weighs [`governance::ADMIN_WEIGHT`].
    admins: BTreeSet<PeerId>,
}

/// Group state before channels and admins (1.0.3 and older).
#[derive(Serialize, Deserialize, Default)]
struct GroupStateV2 {
    name: String,
    joined: BTreeMap<PeerId, u64>,
    last_seen: BTreeMap<PeerId, u64>,
    addrs: BTreeMap<PeerId, Vec<u8>>,
    proposals: Vec<Proposal>,
    votes: Vec<Vote>,
    decided: BTreeSet<[u8; 16]>,
    approved_tokens: BTreeSet<[u8; 16]>,
    used_tokens: BTreeSet<[u8; 16]>,
    my_invites: BTreeSet<[u8; 16]>,
    commits: Vec<(u64, Vec<u8>)>,
    messages: Vec<Message>,
}

impl From<GroupStateV2> for GroupState {
    fn from(o: GroupStateV2) -> Self {
        GroupState {
            name: o.name,
            joined: o.joined,
            last_seen: o.last_seen,
            addrs: o.addrs,
            proposals: o.proposals,
            votes: o.votes,
            decided: o.decided,
            approved_tokens: o.approved_tokens,
            used_tokens: o.used_tokens,
            my_invites: o.my_invites,
            commits: o.commits,
            messages: o.messages,
            channels: BTreeMap::new(),
            admins: BTreeSet::new(),
        }
    }
}

/// The first state format, still read so older profiles open.
#[derive(Serialize, Deserialize)]
struct SavedV1 {
    mls: Vec<u8>,
    groups: BTreeMap<GroupId, GroupStateV2>,
}

/// 1.0.0 to 1.0.3.
#[derive(Serialize, Deserialize)]
struct SavedV2 {
    mls: Vec<u8>,
    groups: BTreeMap<GroupId, GroupStateV2>,
    names: BTreeMap<PeerId, String>,
    my_name: String,
}

/// 1.0.4 to 1.0.9.
#[derive(Serialize, Deserialize)]
struct SavedV4 {
    format: [u8; 4],
    mls: Vec<u8>,
    groups: BTreeMap<GroupId, GroupState>,
    names: BTreeMap<PeerId, String>,
    my_name: String,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    /// [`FORMAT`]: tells this format from the older ones.
    format: [u8; 4],
    mls: Vec<u8>,
    groups: BTreeMap<GroupId, GroupState>,
    /// Display names members chose for themselves.
    names: BTreeMap<PeerId, String>,
    my_name: String,
    gone: BTreeMap<GroupId, GoneGroup>,
}

/// Group messages that coordinate the front end. Sent inside MLS, so they
/// are encrypted and the sender is authenticated.
#[derive(Serialize, Deserialize)]
enum Signal {
    /// My display name. Members answer a non-reply with their own name and
    /// what they are doing (voice, screen, radio), so newcomers catch up.
    Profile {
        name: String,
        reply: bool,
    },
    Voice {
        on: bool,
    },
    /// `Some(quality)` while sharing my screen; `private`: only people in
    /// the call may watch.
    Screen {
        quality: Option<String>,
        private: bool,
    },
    /// To a streamer: start or stop sending me frames.
    Watch {
        on: bool,
    },
    /// From a streamer: this stream is only for people in the call.
    WatchRefused,
    /// To the DJ: add a link to the queue.
    RadioAdd {
        url: String,
    },
    /// From the DJ.
    RadioState {
        on: bool,
        now: Option<String>,
        loading: bool,
        queue: Vec<String>,
    },
    RadioSkip,
    RadioStop,
    /// To the member who shared a file: please send it to me.
    FileWant {
        id: [u8; 32],
    },
    /// I'm leaving this group. The member with the lowest id removes me.
    Leave,
    /// "Tell me your state again" (Refresh). Unlike a non-reply
    /// `Profile`, it does not mean I just came online, so nobody forgets
    /// what I am doing.
    StateQuery,
}

/// The radio as others see it.
#[derive(Clone)]
struct RadioInfo {
    dj: PeerId,
    now: Option<String>,
    loading: bool,
    queue: Vec<String>,
}

/// When we are the DJ.
struct RadioHost {
    group: GroupId,
    queue: VecDeque<String>,
    now: Option<String>,
    loading: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileState {
    /// Someone shared it; we can download it.
    Available,
    Downloading {
        done: u32,
        total: u32,
        /// Members sending pieces right now.
        sources: u32,
    },
    /// In our vault; can be saved.
    Ready,
    Saved(String),
    Failed(String),
    /// Older than [`FILE_TTL_SECS`]: gone.
    Expired,
}

/// What [`App::open`] hands back besides the app.
pub struct Streams {
    pub events: tokio::sync::mpsc::Receiver<Event>,
    pub media: tokio::sync::mpsc::Receiver<zc_net::Media>,
    pub internal: tokio::sync::mpsc::UnboundedReceiver<Internal>,
}

pub struct App {
    identity: Identity,
    key: SymmetricKey,
    dir: PathBuf,
    saver: store::Saver,
    mls: MlsClient,
    node: Node,
    vault: Arc<Vault>,
    groups: BTreeMap<GroupId, GroupState>,
    logs: HashMap<(GroupId, ChannelId), ChannelLog>,
    current: Option<GroupId>,
    /// The channel open in each group (not saved; "general" by default).
    channel: HashMap<GroupId, ChannelId>,
    /// Show the archived (older than three months) messages too.
    show_archive: bool,
    /// Members who said they left, until the commit removing them lands.
    leaving: BTreeSet<(GroupId, PeerId)>,
    /// Groups we deleted or left, for telling members who were away.
    gone: BTreeMap<GroupId, GoneGroup>,
    /// Messages that arrived before the commit they depend on.
    pending: Vec<(PeerId, Vec<u8>, u8)>,
    names: BTreeMap<PeerId, String>,
    my_name: String,
    media: Media,
    /// Who is in voice, per group (us included). Not saved.
    voice: HashMap<GroupId, BTreeSet<PeerId>>,
    /// Who shares a screen, per group: quality, and whether only people in
    /// the call may watch.
    screens: HashMap<GroupId, BTreeMap<PeerId, (String, bool)>>,
    /// Our own share is for people in the call only.
    share_private: bool,
    radio: HashMap<GroupId, RadioInfo>,
    radio_host: Option<RadioHost>,
    downloads: HashMap<FileId, FileState>,
    internal: tokio::sync::mpsc::UnboundedSender<Internal>,
}

/// Plain data for a front end to draw; no references into `App`.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// Our display name (or short id).
    pub me: String,
    pub my_id: String,
    pub groups: Vec<GroupView>,
    pub current: Option<usize>,
    pub messages: Vec<MessageView>,
    pub members: Vec<MemberView>,
    /// Open votes.
    pub proposals: Vec<ProposalView>,
    /// Decided votes, newest first.
    pub vote_history: Vec<ProposalView>,
    /// We are in voice in the current group.
    pub in_call: bool,
    /// We are in voice in another group (its name).
    pub call_elsewhere: Option<String>,
    /// We share our screen in the current group: quality and viewer count.
    pub sharing: Option<(String, usize)>,
    /// Our share is for people in the call only.
    pub sharing_private: bool,
    /// Whose screen we watch: name and full id.
    pub watching: Option<(String, String)>,
    pub radio: Option<RadioView>,
    /// The current group's text channels, in order.
    pub channels: Vec<ChannelView>,
    /// We are an admin of the current group.
    pub admin: bool,
    /// Archived messages are shown (older than three months).
    pub showing_archive: bool,
}

#[derive(Clone, Debug)]
pub struct ChannelView {
    pub name: String,
    /// 1-based, as `/channel <n>` takes it.
    pub number: usize,
    pub current: bool,
}

#[derive(Clone, Debug)]
pub struct MemberView {
    /// Full id, as `/watch` takes it.
    pub id: String,
    pub key: [u8; 32],
    pub name: String,
    pub me: bool,
    /// There is a live authenticated network connection to this peer.
    pub online: bool,
    pub in_voice: bool,
    /// Sharing their screen, at this quality.
    pub sharing: Option<String>,
    /// Their share is only for people in the call.
    pub sharing_private: bool,
    pub admin: bool,
}

#[derive(Clone, Debug)]
pub struct RadioView {
    pub dj: String,
    pub dj_is_me: bool,
    pub now: Option<String>,
    pub loading: bool,
    pub queue: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct FileView {
    /// Hex id, as `/download` and `/save` take it.
    pub id: String,
    /// Original filename, used to offer in-app previews before export.
    pub name: String,
    pub state: FileState,
}

#[derive(Clone, Debug)]
pub struct GroupView {
    pub name: String,
    pub members: usize,
}

#[derive(Clone, Debug)]
pub struct MessageView {
    pub author: String,
    pub mine: bool,
    pub text: String,
    pub file: Option<FileView>,
    /// From the archive (older than three months).
    pub archived: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VoteResult {
    #[default]
    Open,
    Passed,
    Rejected,
    Expired,
}

#[derive(Clone, Debug, Default)]
pub struct ProposalView {
    /// 1-based, as used by `/vote <n>`; 0 once decided.
    pub number: usize,
    pub author: String,
    pub action: String,
    pub status: String,
    pub yes: usize,
    pub no: usize,
    /// Yes votes it needs to pass.
    pub needed: usize,
    pub result: VoteResult,
    /// How we voted; whoever proposed counts as a yes.
    pub my_vote: Option<bool>,
    pub created_unix: u64,
}

/// Output lines that are chat messages (the window shows those from the
/// snapshot instead).
pub fn is_chat_line(line: &str) -> bool {
    line.starts_with('[') && line.contains("] <")
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Every group's first channel shares the group's id.
fn general(g: GroupId) -> ChannelId {
    g.0
}

/// Channel names as Discord writes them: lowercase, dashes for spaces.
fn channel_name(name: &str) -> AppResult<String> {
    let n: String = name
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_whitespace() { '-' } else { c })
        .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
        .take(MAX_NAME)
        .collect();
    if n.trim_matches('-').is_empty() {
        return Err("a channel needs a name with letters or numbers".into());
    }
    Ok(n)
}

fn short(p: &PeerId) -> String {
    p.short()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn parse_file_id(s: &str) -> AppResult<FileId> {
    let s = s.trim();
    if s.len() != 64 {
        return Err("bad file id".into());
    }
    let mut id = [0u8; 32];
    for (i, b) in id.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).map_err(|_| "bad file id")?;
    }
    Ok(FileId(id))
}

/// Trims a display name and drops control and direction-override
/// characters, so names cannot reorder the text around them.
fn clean_name(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_control() && !zc_files::is_bidi_control(*c))
        .take(MAX_NAME)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Where "Save" puts files: the user's Downloads folder.
fn downloads_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    let dir = home
        .map(|h| PathBuf::from(h).join("Downloads"))
        .unwrap_or_else(|| PathBuf::from("."));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Decided votes kept in a snapshot.
const VOTE_HISTORY: usize = 100;

fn describe(action: &Action) -> String {
    match action {
        Action::Invite { .. } => "invite a new member".into(),
        Action::Kick { peer } => format!("remove {}", short(peer)),
        Action::CreateChannel { name } => format!("create channel #{name}"),
        Action::DeleteChannel { .. } => "delete a channel".into(),
        Action::RenameChannel { name, .. } => format!("rename a channel to #{name}"),
        Action::SetAdmin { peer, admin: true } => format!("make {} an admin", short(peer)),
        Action::SetAdmin { peer, admin: false } => {
            format!("take admin from {}", short(peer))
        }
        Action::DeleteGroup => "delete this group for everyone".into(),
        Action::SetHistorySharing { enabled, .. } => format!(
            "set history sharing {}",
            if *enabled { "on" } else { "off" }
        ),
    }
}

impl App {
    pub async fn open(
        dir: &Path,
        unlocked: Unlocked,
        mut net: Config,
    ) -> AppResult<(App, Streams)> {
        let Unlocked {
            identity,
            storage_key: key,
        } = unlocked;
        let (mls, groups, names, my_name, gone) = match std::fs::read(dir.join(store::STATE_FILE)) {
            Ok(sealed) => {
                let plain = crypto::open(&key, b"zc-app-state", &sealed)?;
                let saved = decode_saved(&plain)?;
                let mls = MlsClient::load(&identity, &key, &saved.mls)?;
                let mut gone = saved.gone;
                // Groups deleted or left before 1.0.10 kept their keys but
                // nothing else: remember them as gone too.
                for g in mls.groups() {
                    if !saved.groups.contains_key(&g) {
                        gone.entry(g).or_insert(GoneGroup {
                            at: now(),
                            deleted: None,
                            addrs: BTreeMap::new(),
                        });
                    }
                }
                gone.retain(|_, x| now().saturating_sub(x.at) < GONE_TTL_SECS);
                (mls, saved.groups, saved.names, saved.my_name, gone)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (
                MlsClient::new(&identity)?,
                BTreeMap::new(),
                BTreeMap::new(),
                String::new(),
                BTreeMap::new(),
            ),
            Err(e) => return Err(e.into()),
        };
        let vault = Arc::new(Vault::open(dir.join("vault"), &key)?);
        let zc_net::Spawned {
            node,
            events,
            media: media_rx,
        } = {
            // The same port each run, so friends' saved addresses for us
            // keep working without relays or lookups.
            let port_file = dir.join(PORT_FILE);
            if net.port.is_none() {
                net.port = std::fs::read_to_string(&port_file)
                    .ok()
                    .and_then(|s| s.trim().parse().ok());
            }
            let spawned = Node::spawn(&identity.secret(), net).await?;
            if let Some(p) = spawned.node.port() {
                let _ = std::fs::write(&port_file, p.to_string());
            }
            spawned
        };
        let (internal, internal_rx) = tokio::sync::mpsc::unbounded_channel();
        let media = Media::new(
            node.clone(),
            identity.peer_id(),
            vault.clone(),
            internal.clone(),
        );
        media.shared.load_prefs(dir);
        let mut groups = groups;
        let mut logs: HashMap<(GroupId, ChannelId), ChannelLog> = HashMap::new();
        for (g, st) in groups.iter_mut() {
            st.channels
                .entry(general(*g))
                .or_insert_with(|| "general".into());
            for ch in st.channels.keys() {
                logs.insert((*g, *ch), ChannelLog::new(*ch));
            }
            for m in std::mem::take(&mut st.messages) {
                let ch = m.body.channel;
                let _ = logs
                    .entry((*g, ch))
                    .or_insert_with(|| ChannelLog::new(ch))
                    .insert(m, now());
            }
        }
        let mut app = App {
            identity,
            key,
            dir: dir.to_path_buf(),
            saver: store::Saver::new(),
            mls,
            node,
            vault,
            current: groups.keys().next().copied(),
            groups,
            logs,
            channel: HashMap::new(),
            show_archive: false,
            leaving: BTreeSet::new(),
            gone,
            pending: Vec::new(),
            names,
            my_name,
            media,
            voice: HashMap::new(),
            screens: HashMap::new(),
            share_private: false,
            radio: HashMap::new(),
            radio_host: None,
            downloads: HashMap::new(),
            internal,
        };
        app.refresh_allowlist();
        // Housekeeping on every start; trouble here mustn't stop the app.
        // (It is retried on the next start.)
        let _ = app.archive_old();
        app.expire_files();
        Ok((
            app,
            Streams {
                events,
                media: media_rx,
                internal: internal_rx,
            },
        ))
    }

    /// Talk levels, video frames and call controls for the window.
    pub fn media_shared(&self) -> Arc<MediaShared> {
        self.media.shared.clone()
    }

    fn name_of(&self, p: &PeerId) -> String {
        if *p == self.peer_id() && !self.my_name.is_empty() {
            return self.my_name.clone();
        }
        self.names.get(p).cloned().unwrap_or_else(|| short(p))
    }

    /// For tests: the open group, the network node and media.
    #[cfg(test)]
    pub(crate) fn test_parts(&mut self) -> (Option<GroupId>, Node, &mut Media) {
        (self.current, self.node.clone(), &mut self.media)
    }

    pub fn peer_id(&self) -> PeerId {
        self.identity.peer_id()
    }

    pub fn snapshot(&self) -> Snapshot {
        self.media.update_busy();
        let me = self.peer_id();
        let groups = self
            .groups
            .iter()
            .map(|(g, st)| GroupView {
                name: st.name.clone(),
                members: self.roster(*g).len(),
            })
            .collect();
        let current = self
            .current
            .and_then(|c| self.groups.keys().position(|g| *g == c));
        let call = self.media.call_group();
        let mut snap = Snapshot {
            me: self.name_of(&me),
            my_id: me.to_string(),
            groups,
            current,
            watching: self
                .media
                .watching()
                .map(|(_, p)| (self.name_of(&p), p.to_string())),
            ..Default::default()
        };
        let Some(g) = self.current else {
            return snap;
        };
        snap.in_call = call == Some(g);
        snap.call_elsewhere = call.filter(|c| *c != g).map(|c| self.group_label(c));
        snap.sharing = self
            .media
            .sharing()
            .filter(|(sg, _, _)| *sg == g)
            .map(|(_, q, n)| (q.label(), n));
        snap.sharing_private = snap.sharing.is_some() && self.share_private;
        let ch = self.chan(g);
        let view = |m: &Message, archived: bool| {
            let (text, file) = match &m.body.content {
                Content::Text(t) => (t.clone(), None),
                Content::File { id, name, size } => (
                    format!("{name} ({})", human_size(*size)),
                    Some(FileView {
                        id: hex(&id.0),
                        name: name.clone(),
                        state: if Self::file_expired(m.body.sent_unix) {
                            FileState::Expired
                        } else {
                            self.file_state(*id, m.author == me)
                        },
                    }),
                ),
            };
            MessageView {
                author: self.name_of(&m.author),
                mine: m.author == me,
                text,
                file,
                archived,
            }
        };
        if self.show_archive {
            snap.messages = archive::read(&self.dir, &self.key, g)
                .unwrap_or_default()
                .iter()
                .filter(|m| m.body.channel == ch)
                .map(|m| view(m, true))
                .collect();
        }
        snap.showing_archive = self.show_archive;
        if let Some(log) = self.logs.get(&(g, ch)) {
            snap.messages.extend(log.messages().map(|m| view(m, false)));
        }
        snap.channels = self
            .channel_order(g)
            .into_iter()
            .enumerate()
            .map(|(i, (c, name))| ChannelView {
                name,
                number: i + 1,
                current: c == ch,
            })
            .collect();
        let voice = self.voice.get(&g);
        let screens = self.screens.get(&g);
        let admins = &self.groups[&g].admins;
        snap.admin = admins.contains(&me);
        snap.members = self
            .roster(g)
            .iter()
            .map(|p| MemberView {
                id: p.to_string(),
                key: p.0,
                name: self.name_of(p),
                me: *p == me,
                online: *p == me || self.node.link(p).is_some(),
                in_voice: voice.is_some_and(|v| v.contains(p)),
                sharing: screens.and_then(|s| s.get(p)).map(|(q, _)| q.clone()),
                sharing_private: screens.and_then(|s| s.get(p)).is_some_and(|(_, pv)| *pv),
                admin: admins.contains(p),
            })
            .collect();
        let st = &self.groups[&g];
        let active = self.active_members(g);
        snap.proposals = self
            .open_proposals(g)
            .iter()
            .enumerate()
            .map(|(i, p)| self.proposal_view(g, p, i + 1, &active))
            .collect();
        let mut history: Vec<ProposalView> = st
            .proposals
            .iter()
            .filter(|p| st.decided.contains(&p.body.id))
            .map(|p| self.proposal_view(g, p, 0, &active))
            .collect();
        history.sort_by_key(|v| std::cmp::Reverse(v.created_unix));
        history.truncate(VOTE_HISTORY);
        snap.vote_history = history;
        snap.radio = match &self.radio_host {
            Some(h) if h.group == g => Some(RadioView {
                dj: self.name_of(&me),
                dj_is_me: true,
                now: h.now.clone(),
                loading: h.loading,
                queue: h
                    .queue
                    .iter()
                    .map(|u| zc_radio::title_from_url(u))
                    .collect(),
            }),
            _ => self.radio.get(&g).map(|r| RadioView {
                dj: self.name_of(&r.dj),
                dj_is_me: false,
                now: r.now.clone(),
                loading: r.loading,
                queue: r.queue.clone(),
            }),
        };
        snap
    }

    fn file_state(&self, id: FileId, mine: bool) -> FileState {
        match self.downloads.get(&id) {
            Some(
                s @ (FileState::Saved(_) | FileState::Downloading { .. } | FileState::Failed(_)),
            ) => s.clone(),
            _ if mine || self.vault.contains(id) => FileState::Ready,
            _ => FileState::Available,
        }
    }

    pub async fn shutdown(&mut self) {
        self.voice_off();
        self.media.stop_local_preview();
        self.share_off();
        self.media.stop_watch();
        self.media.radio_stop();
        self.node.shutdown().await;
        self.saver.flush();
    }

    /// Waits until the account state is on disk, before reading it back.
    pub fn flush_saves(&self) {
        self.saver.flush();
    }

    fn save(&mut self) -> AppResult<()> {
        for (g, st) in self.groups.iter_mut() {
            st.messages = self
                .logs
                .iter()
                .filter(|((lg, _), _)| lg == g)
                .flat_map(|(_, log)| log.messages().cloned())
                .collect();
        }
        let saved = Saved {
            format: FORMAT,
            mls: self.mls.save(&self.key)?,
            groups: std::mem::take(&mut self.groups),
            names: self.names.clone(),
            my_name: self.my_name.clone(),
            gone: self.gone.clone(),
        };
        let bytes = postcard::to_allocvec(&saved);
        self.groups = saved.groups;
        for st in self.groups.values_mut() {
            st.messages.clear();
        }
        let sealed = crypto::seal(&self.key, b"zc-app-state", &zeroize::Zeroizing::new(bytes?))?;
        self.saver.put(self.dir.join(store::STATE_FILE), sealed)?;
        Ok(())
    }

    /// Only members of our groups may connect (DESIGN §3).
    fn refresh_allowlist(&mut self) {
        let me = self.peer_id();
        let mut everyone = BTreeSet::new();
        // Members of gone groups too, so the ones who were away can still
        // ask, and hear that the group is gone.
        for g in self.groups.keys().chain(self.gone.keys()) {
            if let Ok(members) = self.mls.members(*g) {
                everyone.extend(members.into_iter().filter(|p| *p != me));
            }
        }
        for p in &everyone {
            self.node.allow(*p);
        }
        for st in self.groups.values() {
            for p in st.joined.keys() {
                if !everyone.contains(p) && *p != me {
                    self.node.disallow(*p);
                }
            }
        }
    }

    fn others(&self, g: GroupId) -> Vec<PeerId> {
        let me = self.peer_id();
        self.mls
            .members(g)
            .unwrap_or_default()
            .into_iter()
            .filter(|p| *p != me)
            .collect()
    }

    /// Fire-and-forget: a peer that is offline catches up later via sync.
    fn send_wire(&self, g: GroupId, to: PeerId, wire: &Wire) {
        let Ok(bytes) = postcard::to_allocvec(wire) else {
            return;
        };
        let addr = self
            .groups
            .get(&g)
            .and_then(|st| st.addrs.get(&to))
            .or_else(|| self.gone.get(&g).and_then(|x| x.addrs.get(&to)))
            .cloned();
        let node = self.node.clone();
        tokio::spawn(async move {
            let _ = node.send_via(to, addr.as_deref(), &bytes).await;
        });
    }

    fn broadcast_wire(&self, g: GroupId, wire: &Wire, except: Option<PeerId>) {
        for p in self.others(g) {
            if Some(p) != except {
                self.send_wire(g, p, wire);
            }
        }
    }

    fn send_payload(
        &mut self,
        g: GroupId,
        payload: &GroupPayload,
        to: Option<PeerId>,
    ) -> AppResult<()> {
        let bytes = self.mls.encrypt(g, &payload.to_bytes()?)?;
        match to {
            Some(p) => self.send_wire(g, p, &Wire::Mls(bytes)),
            None => self.broadcast_wire(g, &Wire::Mls(bytes), None),
        }
        Ok(())
    }

    fn send_signal(&mut self, g: GroupId, signal: &Signal, to: Option<PeerId>) -> AppResult<()> {
        let payload = GroupPayload::Signal(postcard::to_allocvec(signal)?);
        self.send_payload(g, &payload, to)
    }

    fn send_profile(&mut self, g: GroupId, to: Option<PeerId>, reply: bool) -> AppResult<()> {
        let name = self.my_name.clone();
        self.send_signal(g, &Signal::Profile { name, reply }, to)
    }

    /// Ask every member for commits and messages we missed while offline.
    pub fn startup_sync(&mut self) -> AppResult<()> {
        self.resync(true)
    }

    /// Asks every member for their state (voice, streams, names), the
    /// commits we lack and messages we miss. `startup`: we just came
    /// online, so others reset what they thought we were doing and we load
    /// the addresses we saved. Refresh passes false: it only asks, and
    /// leaves calls, streams and connections alone.
    pub fn resync(&mut self, startup: bool) -> AppResult<()> {
        let since = now().saturating_sub(ARCHIVE_AFTER_SECS);
        let groups: Vec<_> = self.groups.keys().copied().collect();
        for g in groups {
            if startup {
                for p in self.others(g) {
                    if let Some(a) = self.groups[&g].addrs.get(&p) {
                        self.node.remember_addr(p, a);
                    }
                }
                self.send_profile(g, None, false)?;
            } else {
                self.send_signal(g, &Signal::StateQuery, None)?;
            }
            let epoch = self.mls.epoch(g)?;
            self.broadcast_wire(g, &Wire::CatchUp { group: g, epoch }, None);
            self.sync_channels(g, since)?;
        }
        Ok(())
    }

    /// Asks the group for messages we miss, channel by channel.
    fn sync_channels(&mut self, g: GroupId, since: u64) -> AppResult<()> {
        let reqs: Vec<GroupPayload> = self
            .logs
            .iter()
            .filter(|((lg, _), _)| *lg == g)
            .map(|(_, log)| log.sync_request(since))
            .collect();
        for req in reqs {
            self.send_payload(g, &req, None)?;
        }
        Ok(())
    }

    /// The channel open in `g`: the chosen one while it exists, else the
    /// first.
    fn chan(&self, g: GroupId) -> ChannelId {
        let st = self.groups.get(&g);
        self.channel
            .get(&g)
            .copied()
            .filter(|c| st.is_some_and(|s| s.channels.contains_key(c)))
            .or_else(|| self.channel_order(g).first().map(|(c, _)| *c))
            .unwrap_or(general(g))
    }

    /// "general" first, then by name.
    fn channel_order(&self, g: GroupId) -> Vec<(ChannelId, String)> {
        let mut v: Vec<(ChannelId, String)> = self
            .groups
            .get(&g)
            .map(|s| s.channels.iter().map(|(c, n)| (*c, n.clone())).collect())
            .unwrap_or_default();
        v.sort_by(|a, b| (a.0 != general(g), &a.1).cmp(&(b.0 != general(g), &b.1)));
        v
    }

    fn log_mut(&mut self, g: GroupId, ch: ChannelId) -> &mut ChannelLog {
        self.logs
            .entry((g, ch))
            .or_insert_with(|| ChannelLog::new(ch))
    }

    fn group_messages(&self, g: GroupId) -> impl Iterator<Item = &Message> {
        self.logs
            .iter()
            .filter(move |((lg, _), _)| *lg == g)
            .flat_map(|(_, log)| log.messages())
    }

    /// Moves messages older than three months from the live history into
    /// each group's archive (compressed and sealed).
    fn archive_old(&mut self) -> AppResult<()> {
        let cutoff = now().saturating_sub(ARCHIVE_AFTER_SECS);
        let groups: Vec<GroupId> = self.groups.keys().copied().collect();
        let mut moved = false;
        for g in groups {
            let old: Vec<Message> = self
                .group_messages(g)
                .filter(|m| m.body.sent_unix < cutoff)
                .cloned()
                .collect();
            if old.is_empty() {
                continue;
            }
            archive::append(&self.dir, &self.key, g, &old)?;
            for ((lg, _), log) in self.logs.iter_mut() {
                if *lg == g {
                    log.prune(now(), ARCHIVE_AFTER_SECS);
                }
            }
            moved = true;
        }
        if moved {
            self.save()?;
        }
        Ok(())
    }

    /// Deletes our copies of shared files past [`FILE_TTL_SECS`].
    fn expire_files(&mut self) {
        let cutoff = now().saturating_sub(FILE_TTL_SECS);
        let old: Vec<FileId> = self
            .logs
            .values()
            .flat_map(|l| l.messages())
            .filter(|m| m.body.sent_unix < cutoff)
            .filter_map(|m| match &m.body.content {
                Content::File { id, .. } => Some(*id),
                _ => None,
            })
            .collect();
        for id in old {
            let _ = self.vault.remove(id);
            self.downloads.insert(id, FileState::Expired);
        }
    }

    fn file_expired(sent_unix: u64) -> bool {
        now().saturating_sub(sent_unix) >= FILE_TTL_SECS
    }

    fn group_label(&self, g: GroupId) -> String {
        self.groups
            .get(&g)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| "?".into())
    }

    fn render(&self, g: GroupId, m: &Message) -> String {
        let who = if m.author == self.peer_id() {
            "you".to_string()
        } else {
            self.name_of(&m.author)
        };
        match &m.body.content {
            Content::Text(t) => format!("[{}] <{who}> {t}", self.group_label(g)),
            Content::File { id, name, size } => format!(
                "[{}] <{who}> shared file \"{name}\" ({}) — /download {}",
                self.group_label(g),
                human_size(*size),
                hex(&id.0)
            ),
        }
    }

    fn current(&self) -> AppResult<GroupId> {
        self.current
            .ok_or_else(|| "no group selected: /create <name> or /join <ticket>".into())
    }

    // ---- commands ---------------------------------------------------------

    pub async fn command(&mut self, line: &str) -> AppResult<Vec<String>> {
        let line = line.trim();
        if line.is_empty() {
            return Ok(vec![]);
        }
        let (cmd, rest) = match line.strip_prefix('/') {
            Some(c) => c
                .split_once(' ')
                .map(|(a, b)| (a, b.trim()))
                .unwrap_or((c, "")),
            None => ("say", line),
        };
        let out = match cmd {
            "help" => vec![HELP.into()],
            "whoami" => vec![format!("You are {}", self.peer_id())],
            "refresh" => {
                self.resync(false)?;
                vec!["Asked everyone for the latest.".into()]
            }
            "create" => self.create_group(rest)?,
            "groups" => self.list_groups(),
            "use" => self.use_group(rest)?,
            "members" => self.list_members()?,
            "history" => self.history()?,
            "invite" => self.propose_invite()?,
            "channel" => self.channel_cmd(rest)?,
            "admin" => self.admin_cmd(rest)?,
            "deletegroup" => {
                let g = self.current()?;
                self.propose(g, Action::DeleteGroup)?
            }
            "leavegroup" => {
                let g = self.current()?;
                self.leave_group(g)?
            }
            "archive" => {
                self.show_archive = rest != "hide";
                vec![]
            }
            "proposals" => self.list_proposals()?,
            "vote" => self.cast_vote(rest)?,
            "join" => self.join(rest).await?,
            "file" => self.share_file(rest)?,
            "download" => self.download(rest)?,
            "save" => self.save_file(rest)?,
            "preview" if rest == "stop" => {
                self.media.stop_local_preview();
                vec![]
            }
            "name" => self.set_name(rest)?,
            "voice" => match rest {
                "off" => self.voice_off(),
                "restart" => {
                    if self.media.reopen_devices()? {
                        vec!["Switched to the new microphone and speakers.".into()]
                    } else {
                        vec![]
                    }
                }
                _ => self.voice_on()?,
            },
            "share" => self.share_on(rest)?,
            "unshare" => self.share_off(),
            "watch" => self.watch(rest)?,
            "unwatch" => self.unwatch()?,
            "radio" => self.radio_add(rest)?,
            "skip" => self.radio_skip()?,
            "radiostop" => self.radio_stop()?,
            "say" => self.say(rest)?,
            other => vec![format!("unknown command /{other} — try /help")],
        };
        self.save()?;
        Ok(out)
    }

    fn create_group(&mut self, name: &str) -> AppResult<Vec<String>> {
        let name = if name.is_empty() { "friends" } else { name };
        let g = self.mls.create_group()?;
        let st = GroupState {
            name: name.into(),
            joined: BTreeMap::from([(self.peer_id(), now())]),
            channels: BTreeMap::from([(general(g), "general".to_string())]),
            // Whoever starts a group runs it until others are made admins.
            admins: BTreeSet::from([self.peer_id()]),
            ..Default::default()
        };
        self.groups.insert(g, st);
        self.logs
            .insert((g, general(g)), ChannelLog::new(general(g)));
        self.current = Some(g);
        Ok(vec![format!(
            "Created group \"{name}\". Invite friends with /invite."
        )])
    }

    fn list_groups(&self) -> Vec<String> {
        if self.groups.is_empty() {
            return vec!["No groups yet.".into()];
        }
        self.groups
            .iter()
            .enumerate()
            .map(|(i, (g, st))| {
                let mark = if Some(*g) == self.current { "*" } else { " " };
                format!(
                    "{mark} {} {} ({} members)",
                    i + 1,
                    st.name,
                    self.mls.members(*g).map(|m| m.len()).unwrap_or(0)
                )
            })
            .collect()
    }

    fn use_group(&mut self, arg: &str) -> AppResult<Vec<String>> {
        let n: usize = arg
            .parse()
            .map_err(|_| "usage: /use <number from /groups>")?;
        let g = *self
            .groups
            .keys()
            .nth(n.wrapping_sub(1))
            .ok_or("no such group")?;
        self.current = Some(g);
        Ok(vec![format!("Now in \"{}\".", self.group_label(g))])
    }

    fn list_members(&self) -> AppResult<Vec<String>> {
        let g = self.current()?;
        let me = self.peer_id();
        Ok(self
            .mls
            .members(g)?
            .iter()
            .map(|p| {
                if *p == me {
                    format!("{} (you)", short(p))
                } else {
                    short(p)
                }
            })
            .collect())
    }

    fn history(&self) -> AppResult<Vec<String>> {
        let g = self.current()?;
        Ok(self
            .logs
            .get(&(g, self.chan(g)))
            .map(|log| log.messages().map(|m| self.render(g, m)).collect())
            .unwrap_or_default())
    }

    fn say(&mut self, text: &str) -> AppResult<Vec<String>> {
        self.post(Content::Text(text.into()))
    }

    /// Sends text as-is, even if it starts with `/`.
    pub fn send_text(&mut self, text: &str) -> AppResult<Vec<String>> {
        let out = self.say(text)?;
        self.save()?;
        Ok(out)
    }

    fn post(&mut self, content: Content) -> AppResult<Vec<String>> {
        let g = self.current()?;
        let ch = self.chan(g);
        let log = self
            .logs
            .entry((g, ch))
            .or_insert_with(|| ChannelLog::new(ch));
        let msg = log.compose(&self.identity, content, now())?;
        self.send_payload(g, &GroupPayload::Chat(msg), None)?;
        Ok(vec![])
    }

    fn share_file(&mut self, path: &str) -> AppResult<Vec<String>> {
        let path = Path::new(path);
        let size = std::fs::metadata(path)?.len();
        if size > MAX_FILE_BYTES {
            return Err(format!("file is larger than {} MiB", MAX_FILE_BYTES / 1024 / 1024).into());
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("bad file name")?
            .to_string();
        let id = self.vault.put_path(&name, path)?;
        let name = zc_files::sanitize_filename(&name);
        self.post(Content::File {
            id,
            name: name.clone(),
            size,
        })?;
        Ok(vec![format!(
            "Shared \"{name}\" (stored encrypted in your vault)."
        )])
    }

    /// Puts an action to the group's vote (an admin's own proposal passes
    /// at once).
    fn propose(&mut self, g: GroupId, action: Action) -> AppResult<Vec<String>> {
        let what = describe(&action);
        let p = governance::propose(&self.identity, g, action, now())?;
        self.groups
            .get_mut(&g)
            .ok_or("unknown group")?
            .proposals
            .push(p.clone());
        self.send_payload(g, &GroupPayload::Proposal(p), None)?;
        let mut out = self.evaluate(g)?;
        if out.is_empty() {
            out.push(format!("Proposed to {what}. It needs the group's vote."));
        }
        Ok(out)
    }

    fn channel_cmd(&mut self, arg: &str) -> AppResult<Vec<String>> {
        let g = self.current()?;
        let (sub, rest) = arg.split_once(' ').unwrap_or((arg, ""));
        let rest = rest.trim();
        match sub {
            "" => Ok(self
                .channel_order(g)
                .iter()
                .enumerate()
                .map(|(i, (c, n))| {
                    let mark = if *c == self.chan(g) { "*" } else { " " };
                    format!("{mark} {} #{n}", i + 1)
                })
                .collect()),
            "new" => {
                let name = channel_name(rest)?;
                self.propose(g, Action::CreateChannel { name })
            }
            "rename" => {
                let name = channel_name(rest)?;
                let channel = self.chan(g);
                self.propose(g, Action::RenameChannel { channel, name })
            }
            "delete" => {
                if self.groups[&g].channels.len() < 2 {
                    return Err("a group keeps at least one channel".into());
                }
                let channel = self.chan(g);
                self.propose(g, Action::DeleteChannel { channel })
            }
            n => {
                let order = self.channel_order(g);
                let i: usize = n
                    .parse()
                    .map_err(|_| "usage: /channel [<n> | new <name> | rename <name> | delete]")?;
                let (c, name) = order.get(i.wrapping_sub(1)).ok_or("no such channel")?;
                self.channel.insert(g, *c);
                Ok(vec![format!("Now in #{name}.")])
            }
        }
    }

    fn admin_cmd(&mut self, arg: &str) -> AppResult<Vec<String>> {
        let g = self.current()?;
        let usage = "usage: /admin <member id> on|off";
        let (who, on) = arg.rsplit_once(' ').ok_or(usage)?;
        let admin = match on.trim() {
            "on" => true,
            "off" => false,
            _ => return Err(usage.into()),
        };
        let who = who.trim();
        let peer = self
            .mls
            .members(g)?
            .into_iter()
            .find(|p| p.to_string() == who || p.short() == who)
            .ok_or("no such member")?;
        if self.groups[&g].admins.contains(&peer) == admin {
            return Ok(vec![if admin {
                "They're already an admin.".into()
            } else {
                "They aren't an admin.".into()
            }]);
        }
        self.propose(g, Action::SetAdmin { peer, admin })
    }

    /// Tells `to` what we are doing: name, call, screen share, radio.
    fn send_state(&mut self, g: GroupId, to: PeerId) -> AppResult<()> {
        self.send_profile(g, Some(to), true)?;
        if self.media.call_group() == Some(g) {
            self.send_signal(g, &Signal::Voice { on: true }, Some(to))?;
        }
        if let Some((sg, q, _)) = self.media.sharing()
            && sg == g
        {
            let quality = Some(q.label());
            let private = self.share_private;
            self.send_signal(g, &Signal::Screen { quality, private }, Some(to))?;
        }
        if let Some(h) = &self.radio_host
            && h.group == g
        {
            let state = Signal::RadioState {
                on: true,
                now: h.now.clone(),
                loading: h.loading,
                queue: h
                    .queue
                    .iter()
                    .map(|u| zc_radio::title_from_url(u))
                    .collect(),
            };
            self.send_signal(g, &state, Some(to))?;
        }
        Ok(())
    }

    /// Leaves a group for myself only. The others drop me from the group
    /// (and its keys) when they hear it.
    fn leave_group(&mut self, g: GroupId) -> AppResult<Vec<String>> {
        let alone = self.mls.members(g).unwrap_or_default().len() <= 1;
        if !alone {
            self.send_signal(g, &Signal::Leave, None)?;
        }
        let name = self.drop_group(g, None);
        self.save()?;
        Ok(vec![format!("You left \"{name}\".")])
    }

    /// Someone left: hide them now; the member with the lowest id removes
    /// them from the MLS group, so only one commit is made.
    fn member_left(&mut self, g: GroupId, who: PeerId) -> AppResult<Vec<String>> {
        let members = self.mls.members(g).unwrap_or_default();
        if !members.contains(&who) {
            return Ok(vec![]);
        }
        self.leaving.insert((g, who));
        let name = self.name_of(&who);
        if self.voice.get_mut(&g).is_some_and(|v| v.remove(&who)) {
            self.sync_voice_targets(g);
        }
        self.media.remove_viewer(who);
        if let Some(s) = self.screens.get_mut(&g) {
            s.remove(&who);
        }
        if self.media.watching() == Some((g, who)) {
            self.media.stop_watch();
        }
        let me = self.peer_id();
        let remover = members.iter().filter(|p| **p != who).min().copied();
        if remover == Some(me) {
            let epoch = self.mls.epoch(g)?;
            let commit = self.mls.remove_member(g, who)?;
            if let Some(st) = self.groups.get_mut(&g) {
                st.commits.push((epoch, commit.clone()));
                st.joined.remove(&who);
                st.admins.remove(&who);
            }
            self.leaving.remove(&(g, who));
            self.refresh_allowlist();
            self.broadcast_wire(g, &Wire::Mls(commit), None);
        }
        Ok(vec![format!("{name} left the group.")])
    }

    /// Leaves a group's state behind on this PC (calls, shares, logs, the
    /// archive) and remembers it as gone, with the vote that deleted it if
    /// there was one.
    fn drop_group(&mut self, g: GroupId, deleted: Option<(Proposal, Vec<Vote>)>) -> String {
        let name = self.group_label(g);
        let addrs = self
            .groups
            .get(&g)
            .map(|st| st.addrs.clone())
            .unwrap_or_default();
        self.gone.insert(
            g,
            GoneGroup {
                at: now(),
                deleted,
                addrs,
            },
        );
        if self.media.call_group() == Some(g) {
            self.media.leave_call();
        }
        if self.media.sharing().is_some_and(|s| s.0 == g) {
            self.media.stop_share();
        }
        if self.media.watching().is_some_and(|w| w.0 == g) {
            self.media.stop_watch();
        }
        if self.radio_host.as_ref().is_some_and(|h| h.group == g) {
            self.radio_host = None;
            self.media.radio_stop();
        }
        self.groups.remove(&g);
        self.leaving.retain(|(lg, _)| *lg != g);
        self.logs.retain(|(lg, _), _| *lg != g);
        self.channel.remove(&g);
        archive::remove(&self.dir, g);
        if self.current == Some(g) {
            self.current = self.groups.keys().next().copied();
        }
        self.refresh_allowlist();
        name
    }

    fn propose_invite(&mut self) -> AppResult<Vec<String>> {
        let g = self.current()?;
        let token: [u8; 16] = crypto::random_bytes()?;
        let p = governance::propose(&self.identity, g, Action::Invite { token }, now())?;
        let st = self.groups.get_mut(&g).ok_or("unknown group")?;
        st.my_invites.insert(token);
        st.proposals.push(p.clone());
        self.send_payload(g, &GroupPayload::Proposal(p), None)?;
        let mut out = self.evaluate(g)?;
        if out.is_empty() {
            out.push("Invite proposed. It needs a majority vote; the ticket appears here once it passes.".into());
        }
        Ok(out)
    }

    fn proposal_view(
        &self,
        g: GroupId,
        p: &Proposal,
        number: usize,
        active: &BTreeSet<PeerId>,
    ) -> ProposalView {
        let st = &self.groups[&g];
        // Every ballot cast counts here, not only those of members active
        // now: the history shows how the vote went. Someone who voted both
        // ways has no ballot, as in the tally.
        let mut ballots: BTreeMap<PeerId, Option<bool>> = BTreeMap::new();
        for v in st.votes.iter().filter(|v| v.body.proposal == p.body.id) {
            let b = ballots.entry(v.author).or_insert(Some(v.body.approve));
            if *b != Some(v.body.approve) {
                *b = None;
            }
        }
        ballots.insert(p.author, Some(true));
        let mut yes = ballots.values().filter(|b| **b == Some(true)).count();
        let mut no = ballots.values().filter(|b| **b == Some(false)).count();
        let my_vote = ballots.get(&self.peer_id()).copied().flatten();
        let mut needed = active.len() / 2 + 1;
        let decided = st.decided.contains(&p.body.id);
        let outcome = governance::tally(p, &st.votes, active, &st.admins, now());
        let result = match outcome {
            Outcome::Pending {
                yes: y,
                no: n,
                needed: k,
            } if !decided => {
                (yes, no, needed) = (y, n, k);
                VoteResult::Open
            }
            // An invite passed if its ticket was approved; the members
            // active now may differ from those who decided it.
            _ if matches!(p.body.action, Action::Invite { token } if st.approved_tokens.contains(&token)) => {
                VoteResult::Passed
            }
            Outcome::Passed => VoteResult::Passed,
            Outcome::Rejected => VoteResult::Rejected,
            Outcome::Expired => VoteResult::Expired,
            Outcome::Pending { .. } if yes > no => VoteResult::Passed,
            Outcome::Pending { .. } => VoteResult::Rejected,
        };
        let status = match result {
            VoteResult::Open => format!("{yes} yes / {no} no, needs {needed}"),
            VoteResult::Passed => "passed".into(),
            VoteResult::Rejected => "rejected".into(),
            VoteResult::Expired => "expired".into(),
        };
        ProposalView {
            number,
            author: self.name_of(&p.author),
            action: describe(&p.body.action),
            status,
            yes,
            no,
            needed,
            result,
            my_vote,
            created_unix: p.body.created_unix,
        }
    }

    fn open_proposals(&self, g: GroupId) -> Vec<&Proposal> {
        let st = &self.groups[&g];
        st.proposals
            .iter()
            .filter(|p| !st.decided.contains(&p.body.id))
            .collect()
    }

    /// The group's members, without those who said they left.
    fn roster(&self, g: GroupId) -> Vec<PeerId> {
        let mut m = self.mls.members(g).unwrap_or_default();
        m.retain(|p| !self.leaving.contains(&(g, *p)));
        m
    }

    fn active_members(&self, g: GroupId) -> BTreeSet<PeerId> {
        let st = &self.groups[&g];
        let members = self.roster(g);
        let seen: BTreeMap<PeerId, u64> = members
            .into_iter()
            .map(|p| {
                let joined = st.joined.get(&p).copied().unwrap_or(0);
                let last = st.last_seen.get(&p).copied().unwrap_or(0);
                (p, joined.max(last))
            })
            .collect();
        let mut active = governance::active_members(&seen, now());
        active.insert(self.peer_id());
        active
    }

    fn list_proposals(&self) -> AppResult<Vec<String>> {
        let g = self.current()?;
        let st = &self.groups[&g];
        let active = self.active_members(g);
        let open = self.open_proposals(g);
        if open.is_empty() {
            return Ok(vec!["No open proposals.".into()]);
        }
        Ok(open
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let state = match governance::tally(p, &st.votes, &active, &st.admins, now()) {
                    Outcome::Pending { yes, no, needed } => {
                        format!("{yes} yes / {no} no, needs {needed}")
                    }
                    o => format!("{o:?}"),
                };
                format!(
                    "{} {} wants to {} — {state}",
                    i + 1,
                    short(&p.author),
                    describe(&p.body.action)
                )
            })
            .collect())
    }

    fn cast_vote(&mut self, arg: &str) -> AppResult<Vec<String>> {
        let g = self.current()?;
        let (n, choice) = arg.split_once(' ').ok_or("usage: /vote <number> yes|no")?;
        let approve = match choice.trim() {
            "yes" | "y" => true,
            "no" | "n" => false,
            _ => return Err("usage: /vote <number> yes|no".into()),
        };
        let n: usize = n.parse().map_err(|_| "usage: /vote <number> yes|no")?;
        let p = (*self
            .open_proposals(g)
            .get(n.wrapping_sub(1))
            .ok_or("no such proposal")?)
        .clone();
        let v = governance::vote(&self.identity, &p, approve)?;
        self.groups
            .get_mut(&g)
            .ok_or("unknown group")?
            .votes
            .push(v.clone());
        self.send_payload(g, &GroupPayload::Vote(v), None)?;
        let mut out = vec![format!(
            "Voted {} on: {}",
            if approve { "yes" } else { "no" },
            describe(&p.body.action)
        )];
        out.extend(self.evaluate(g)?);
        Ok(out)
    }

    /// Applies proposals that have been decided since we last looked.
    fn evaluate(&mut self, g: GroupId) -> AppResult<Vec<String>> {
        let active = self.active_members(g);
        let addr = self.node.addr_bytes();
        let mut out = vec![];
        let mut delete_group = None;
        let st = self.groups.get_mut(&g).ok_or("unknown group")?;
        let open: Vec<Proposal> = st
            .proposals
            .iter()
            .filter(|p| !st.decided.contains(&p.body.id))
            .cloned()
            .collect();
        for p in open {
            let outcome = governance::tally(&p, &st.votes, &active, &st.admins, now());
            if matches!(outcome, Outcome::Pending { .. }) {
                continue;
            }
            st.decided.insert(p.body.id);
            if outcome != Outcome::Passed {
                out.push(format!("Vote {:?}: {}", outcome, describe(&p.body.action)));
                continue;
            }
            match p.body.action {
                Action::Invite { token } => {
                    st.approved_tokens.insert(token);
                    if st.my_invites.remove(&token) {
                        let inv = invite::create(
                            &self.identity,
                            g,
                            token,
                            now() + INVITE_VALID_SECS,
                            addr.clone(),
                        )?;
                        out.push(format!(
                            "Invite approved. Send this one-time ticket to your friend (valid 7 days):\n{}",
                            invite::encode(&inv)?
                        ));
                    } else {
                        out.push("Vote passed: invite a new member.".into());
                    }
                }
                Action::CreateChannel { ref name } => {
                    // Every peer derives the same id from the proposal.
                    st.channels.insert(p.body.id, name.clone());
                    self.logs
                        .entry((g, p.body.id))
                        .or_insert_with(|| ChannelLog::new(p.body.id));
                    out.push(format!("Channel #{name} created."));
                }
                Action::RenameChannel { channel, ref name } => {
                    if let Some(n) = st.channels.get_mut(&channel) {
                        out.push(format!("#{n} is now #{name}."));
                        *n = name.clone();
                    }
                }
                Action::DeleteChannel { channel } => {
                    if st.channels.len() > 1
                        && let Some(n) = st.channels.remove(&channel)
                    {
                        self.logs.remove(&(g, channel));
                        out.push(format!("Channel #{n} deleted."));
                    }
                }
                Action::SetAdmin { peer, admin } => {
                    if admin {
                        st.admins.insert(peer);
                        out.push(format!("{} is now an admin.", short(&peer)));
                    } else {
                        st.admins.remove(&peer);
                        out.push(format!("{} is no longer an admin.", short(&peer)));
                    }
                }
                Action::DeleteGroup => {
                    let votes = st
                        .votes
                        .iter()
                        .filter(|v| v.body.proposal == p.body.id)
                        .cloned()
                        .collect();
                    delete_group = Some((p.clone(), votes));
                }
                ref other => out.push(format!(
                    "Vote passed: {} (takes effect in a later milestone)",
                    describe(other)
                )),
            }
        }
        if let Some(evidence) = delete_group {
            let name = self.drop_group(g, Some(evidence));
            out.push(format!("The group \"{name}\" was deleted by vote."));
        }
        Ok(out)
    }

    async fn join(&mut self, ticket: &str) -> AppResult<Vec<String>> {
        let inv = invite::decode(ticket, now())?;
        if self.groups.contains_key(&inv.body.group) {
            return Ok(vec!["You are already in that group.".into()]);
        }
        let req = JoinRequest {
            ticket: ticket.trim().into(),
            key_package: self.mls.key_package()?,
            addr: self.node.addr_bytes(),
        };
        let reply = self
            .node
            .request_join(&inv.body.addr, &postcard::to_allocvec(&req)?)
            .await?;
        let (welcome, name, joined, mut addrs, mut channels, admins) =
            match postcard::from_bytes(&reply)? {
                JoinResponse::Accepted {
                    welcome,
                    name,
                    joined,
                    addrs,
                    channels,
                    admins,
                } => (welcome, name, joined, addrs, channels, admins),
                JoinResponse::Refused(why) => {
                    return Err(format!("join refused: {why}").into());
                }
            };
        let g = self.mls.join(&welcome)?;
        channels
            .entry(general(g))
            .or_insert_with(|| "general".into());
        if g != inv.body.group {
            return Err("joined a different group than the ticket named".into());
        }
        addrs.entry(inv.author).or_insert(inv.body.addr.clone());
        self.groups.insert(
            g,
            GroupState {
                name: name.clone(),
                joined,
                addrs,
                channels: channels.clone(),
                admins,
                ..Default::default()
            },
        );
        for ch in channels.keys() {
            self.logs.insert((g, *ch), ChannelLog::new(*ch));
        }
        self.current = Some(g);
        self.refresh_allowlist();
        for (p, a) in &self.groups[&g].addrs {
            self.node.remember_addr(*p, a);
        }
        self.sync_channels(g, 0)?;
        self.send_profile(g, None, false)?;
        Ok(vec![format!(
            "Joined \"{name}\" with {} members.",
            self.mls.members(g)?.len()
        )])
    }

    // ---- network events ---------------------------------------------------

    pub fn handle(&mut self, event: Event) -> AppResult<Vec<String>> {
        let out = match event {
            Event::JoinRequest { from, data, reply } => {
                let resp = match self.accept_join(from, &data) {
                    Ok(r) => r,
                    Err(e) => JoinResponse::Refused(e.to_string()),
                };
                let line = match &resp {
                    JoinResponse::Accepted { name, .. } => {
                        format!("{} joined \"{name}\".", short(&from))
                    }
                    JoinResponse::Refused(why) => {
                        format!("Refused join from {}: {why}", short(&from))
                    }
                };
                let _ = reply.send(postcard::to_allocvec(&resp)?);
                vec![line]
            }
            Event::Message { from, data } => {
                self.refresh_addr(from);
                self.on_wire(from, data)
            }
        };
        self.save()?;
        Ok(out)
    }

    #[cfg(test)]
    pub fn node_port(&self) -> Option<u16> {
        self.node.port()
    }

    /// Notes where a member reached us from, so we can find them again
    /// (saved with the rest of the state).
    fn refresh_addr(&mut self, from: PeerId) {
        for st in self.groups.values_mut() {
            if !st.joined.contains_key(&from) {
                continue;
            }
            let stored = st.addrs.get(&from).map(|v| v.as_slice());
            if let Some(a) = self.node.refreshed_addr(&from, stored) {
                self.node.remember_addr(from, &a);
                st.addrs.insert(from, a);
            }
        }
    }

    fn on_wire(&mut self, from: PeerId, data: Vec<u8>) -> Vec<String> {
        match postcard::from_bytes(&data) {
            Ok(Wire::Mls(bytes)) => self.process_mls(from, bytes, 0),
            Ok(Wire::MlsBatch(list)) => list
                .into_iter()
                .flat_map(|b| self.process_mls(from, b, 0))
                .collect(),
            Ok(Wire::CatchUp { group, epoch }) => {
                if self.groups.contains_key(&group) {
                    self.catch_up(from, group, epoch);
                } else {
                    self.tell_gone(from, group);
                }
                vec![]
            }
            Ok(Wire::Gone { group, deleted }) => self
                .heard_gone(from, group, deleted)
                .unwrap_or_else(|e| vec![format!("ignored: {e}")]),
            Err(_) => vec![],
        }
    }

    fn accept_join(&mut self, from: PeerId, data: &[u8]) -> AppResult<JoinResponse> {
        let req: JoinRequest = postcard::from_bytes(data)?;
        let inv = invite::decode(&req.ticket, now())?;
        let g = inv.body.group;
        let token = inv.body.token;
        let st = self.groups.get(&g).ok_or("not a member of that group")?;
        if !st.approved_tokens.contains(&token) {
            return Err("invite has not been approved by a group vote".into());
        }
        if st.used_tokens.contains(&token) {
            return Err("invite was already used".into());
        }
        let epoch = self.mls.epoch(g)?;
        let (commit, welcome) = self.mls.add_member(g, from, &req.key_package)?;
        let me = self.peer_id();
        let my_addr = self.node.addr_bytes();
        let st = self.groups.get_mut(&g).ok_or("unknown group")?;
        st.used_tokens.insert(token);
        st.joined.insert(from, now());
        self.node.remember_addr(from, &req.addr);
        st.addrs.insert(from, req.addr);
        st.commits.push((epoch, commit.clone()));
        let mut addrs = st.addrs.clone();
        addrs.insert(me, my_addr);
        let resp = JoinResponse::Accepted {
            welcome,
            name: st.name.clone(),
            joined: st.joined.clone(),
            addrs,
            channels: st.channels.clone(),
            admins: st.admins.clone(),
        };
        self.refresh_allowlist();
        self.broadcast_wire(g, &Wire::Mls(commit), Some(from));
        Ok(resp)
    }

    /// Tells a member of a group we no longer have that it is gone.
    fn tell_gone(&self, to: PeerId, g: GroupId) {
        let Some(x) = self.gone.get(&g) else {
            return;
        };
        if !self.mls.members(g).unwrap_or_default().contains(&to) {
            return;
        }
        let wire = Wire::Gone {
            group: g,
            deleted: x.deleted.clone(),
        };
        self.send_wire(g, to, &wire);
    }

    /// A member says a group is gone for them. With the vote that deleted
    /// it, and the vote holds up here, the group goes; otherwise only they
    /// leave it, and once everyone else has, it goes too.
    fn heard_gone(
        &mut self,
        from: PeerId,
        g: GroupId,
        deleted: Option<(Proposal, Vec<Vote>)>,
    ) -> AppResult<Vec<String>> {
        if !self.groups.contains_key(&g) || !self.mls.members(g)?.contains(&from) {
            return Ok(vec![]);
        }
        if let Some((p, votes)) = deleted
            && p.body.group == g
            && matches!(p.body.action, Action::DeleteGroup)
        {
            // Counted as when it was proposed, by everyone in the group:
            // stricter than the vote itself, which only counted the
            // members active then.
            let mut everyone: BTreeSet<PeerId> = self.roster(g).into_iter().collect();
            everyone.insert(self.peer_id());
            let admins = self.groups[&g].admins.clone();
            if governance::tally(&p, &votes, &everyone, &admins, p.body.created_unix)
                == Outcome::Passed
            {
                let name = self.drop_group(g, Some((p, votes)));
                self.save()?;
                return Ok(vec![format!("The group \"{name}\" was deleted by vote.")]);
            }
        }
        // Hiding them is what matters; removing them from the keys can fail
        // while our own keys lag behind.
        let mut out = self.member_left(g, from).unwrap_or_default();
        let me = self.peer_id();
        let anyone = self
            .mls
            .members(g)?
            .iter()
            .any(|p| *p != me && !self.leaving.contains(&(g, *p)));
        if !anyone {
            let name = self.drop_group(g, None);
            out.push(format!(
                "Everyone else has left \"{name}\", so it was removed."
            ));
        }
        self.save()?;
        Ok(out)
    }

    fn catch_up(&self, from: PeerId, g: GroupId, epoch: u64) {
        let Some(st) = self.groups.get(&g) else {
            return;
        };
        if !self.mls.members(g).unwrap_or_default().contains(&from) {
            return;
        }
        let missed: Vec<Vec<u8>> = st
            .commits
            .iter()
            .filter(|(e, _)| *e >= epoch)
            .map(|(_, c)| c.clone())
            .collect();
        if !missed.is_empty() {
            self.send_wire(g, from, &Wire::MlsBatch(missed));
        }
    }

    fn process_mls(&mut self, from: PeerId, bytes: Vec<u8>, tries: u8) -> Vec<String> {
        let (g, incoming) = match self.mls.process(&bytes) {
            Ok(r) => r,
            Err(_) => {
                // Probably arrived before the commit it depends on; retry later.
                if tries < MAX_RETRIES && self.pending.len() < MAX_PENDING {
                    self.pending.push((from, bytes, tries + 1));
                }
                return vec![];
            }
        };
        if !self.groups.contains_key(&g) {
            // A member who was away still writes to a group we don't have.
            self.tell_gone(from, g);
            return vec![];
        }
        if let Some(st) = self.groups.get_mut(&g) {
            st.last_seen.insert(from, now());
        }
        let changed = matches!(incoming, Incoming::MembershipChanged);
        let mut out = match incoming {
            Incoming::Message { sender, data } => match GroupPayload::from_bytes(&data) {
                Ok(payload) => self
                    .apply_payload(g, sender, payload)
                    .unwrap_or_else(|e| vec![format!("ignored message: {e}")]),
                Err(_) => vec![],
            },
            Incoming::MembershipChanged => self.membership_changed(g, bytes),
            Incoming::Removed => {
                let name = self.drop_group(g, None);
                vec![format!("You were removed from \"{name}\".")]
            }
        };
        if changed && !self.pending.is_empty() {
            for (from, bytes, tries) in std::mem::take(&mut self.pending) {
                out.extend(self.process_mls(from, bytes, tries));
            }
        }
        out
    }

    fn membership_changed(&mut self, g: GroupId, commit: Vec<u8>) -> Vec<String> {
        let members: BTreeSet<PeerId> = self
            .mls
            .members(g)
            .unwrap_or_default()
            .into_iter()
            .collect();
        let epoch = self.mls.epoch(g).unwrap_or(1);
        let Some(st) = self.groups.get_mut(&g) else {
            return vec![];
        };
        st.commits.push((epoch - 1, commit));
        let mut out = vec![];
        for p in &members {
            if !st.joined.contains_key(p) {
                st.joined.insert(*p, now());
                out.push(format!("+ {} joined \"{}\".", short(p), st.name));
            }
        }
        let gone: Vec<PeerId> = st
            .joined
            .keys()
            .filter(|p| !members.contains(p))
            .copied()
            .collect();
        for p in gone {
            self.leaving.remove(&(g, p));
            st.admins.remove(&p);
            st.joined.remove(&p);
            out.push(format!("+ {} left \"{}\".", short(&p), st.name));
        }
        if out.is_empty() {
            out.push(format!("+ keys rotated in \"{}\".", st.name));
        }
        self.refresh_allowlist();
        out
    }

    fn apply_payload(
        &mut self,
        g: GroupId,
        sender: PeerId,
        payload: GroupPayload,
    ) -> AppResult<Vec<String>> {
        let members: BTreeSet<PeerId> = self.groups[&g].joined.keys().copied().collect();
        let mut out = vec![];
        match payload {
            GroupPayload::Chat(msg) => {
                if msg.author != sender {
                    return Err("chat message author does not match sender".into());
                }
                let ch = msg.body.channel;
                if self.log_mut(g, ch).insert(msg.clone(), now())? {
                    out.push(self.render(g, &msg));
                }
            }
            GroupPayload::SyncResponse { messages } => {
                for msg in messages {
                    let ch = msg.body.channel;
                    if members.contains(&msg.author)
                        && self.log_mut(g, ch).insert(msg.clone(), now())?
                    {
                        out.push(self.render(g, &msg));
                    }
                }
            }
            GroupPayload::SyncRequest {
                channel,
                since_unix,
                have,
            } => {
                if let Some(log) = self.logs.get(&(g, channel)) {
                    let visible_from = self.groups[&g]
                        .joined
                        .get(&sender)
                        .copied()
                        .unwrap_or(u64::MAX);
                    let missing = log.missing_for(since_unix, &have, visible_from);
                    for chunk in missing.chunks(SYNC_CHUNK) {
                        self.send_payload(
                            g,
                            &GroupPayload::SyncResponse {
                                messages: chunk.to_vec(),
                            },
                            Some(sender),
                        )?;
                    }
                }
            }
            GroupPayload::Proposal(p) => {
                if p.author == sender && p.body.group == g {
                    let st = self.groups.get_mut(&g).ok_or("unknown group")?;
                    if !st.proposals.iter().any(|x| x.body.id == p.body.id) {
                        out.push(format!(
                            "[{}] {} proposes to {} — see /proposals, then /vote",
                            st.name,
                            short(&p.author),
                            describe(&p.body.action)
                        ));
                        st.proposals.push(p);
                    }
                    out.extend(self.evaluate(g)?);
                }
            }
            GroupPayload::Vote(v) => {
                if v.author == sender {
                    self.groups
                        .get_mut(&g)
                        .ok_or("unknown group")?
                        .votes
                        .push(v);
                    out.extend(self.evaluate(g)?);
                }
            }
            GroupPayload::Signal(bytes) => {
                if let Ok(sig) = postcard::from_bytes::<Signal>(&bytes) {
                    out.extend(self.on_signal(g, sender, sig)?);
                }
            }
        }
        Ok(out)
    }
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// Voice, screen sharing, the radio, files and names.
impl App {
    pub fn media_event(&mut self, m: zc_net::Media) {
        match m {
            zc_net::Media::Datagram { from, data } => self.media.on_datagram(from, &data),
            zc_net::Media::Frame { from, data } => self.media.on_frame(from, data),
            zc_net::Media::File { from, stream } => self.media.on_file(from, stream),
        }
    }

    pub fn internal_event(&mut self, ev: Internal) -> AppResult<Vec<String>> {
        let out = match ev {
            Internal::LocalPreviewEnded(error) => {
                self.media.stop_local_preview();
                if let Some(error) = error {
                    return Err(format!("Audio preview failed: {error}").into());
                }
                vec![]
            }
            Internal::RadioFetched { group, url, result } => {
                let Some(h) = self.radio_host.as_mut().filter(|h| h.group == group) else {
                    return Ok(vec![]);
                };
                match result {
                    Ok(track) => {
                        h.now = Some(track.title.clone());
                        h.loading = false;
                        let line = format!("Radio: now playing \"{}\".", track.title);
                        self.media.radio_play(group, track);
                        self.broadcast_radio()?;
                        vec![line]
                    }
                    Err(e) => {
                        let mut out = vec![format!("Radio: can't play {url}: {e}")];
                        out.extend(self.radio_next()?);
                        out
                    }
                }
            }
            Internal::RadioEnded { group, error } => {
                if !self.radio_host.as_ref().is_some_and(|h| h.group == group) {
                    return Ok(vec![]);
                }
                let mut out = vec![];
                if let Some(e) = error {
                    out.push(format!("Radio: {e}"));
                }
                out.extend(self.radio_next()?);
                out
            }
            Internal::FileReceived { id, result } => match result {
                Ok(()) => {
                    self.downloads.insert(id, FileState::Ready);
                    vec!["Download finished. Use Save to put it in your Downloads folder.".into()]
                }
                Err(e) => {
                    self.downloads.insert(id, FileState::Failed(e.clone()));
                    vec![format!("Download failed: {e}")]
                }
            },
            Internal::ShareEnded { id, reason } => {
                if self.media.share_id() != Some(id) {
                    return Ok(vec![]);
                }
                let mut out = vec![format!("Sharing stopped: {reason}.")];
                out.extend(self.share_off().into_iter().skip(1));
                out
            }
            Internal::FileProgress {
                id,
                done,
                total,
                sources,
            } => {
                if matches!(self.downloads.get(&id), Some(FileState::Downloading { .. })) {
                    self.downloads.insert(
                        id,
                        FileState::Downloading {
                            done,
                            total,
                            sources,
                        },
                    );
                }
                return Ok(vec![]);
            }
            Internal::FileWant {
                from,
                group,
                id,
                manifest,
                pieces,
            } => {
                // Only members of the group, for a file shared there and
                // not expired, that we hold whole.
                let allowed = self.groups.contains_key(&group)
                    && self.roster(group).contains(&from)
                    && self.group_messages(group).any(|m| {
                        !Self::file_expired(m.body.sent_unix)
                            && matches!(&m.body.content, Content::File { id: fid, .. } if *fid == id)
                    })
                    && self.vault.contains(id);
                if allowed {
                    self.media.transfers.serve(from, id, manifest, pieces);
                } else {
                    self.media.transfers.refuse(from, id);
                }
                return Ok(vec![]);
            }
        };
        self.save()?;
        Ok(out)
    }

    fn set_name(&mut self, name: &str) -> AppResult<Vec<String>> {
        let name = clean_name(name);
        if name.is_empty() {
            return Err("usage: /name <your name>".into());
        }
        self.my_name = name.clone();
        let groups: Vec<_> = self.groups.keys().copied().collect();
        for g in groups {
            self.send_profile(g, None, true)?;
        }
        Ok(vec![format!("Others now see you as \"{name}\".")])
    }

    fn sync_voice_targets(&mut self, g: GroupId) {
        let me = self.peer_id();
        let peers = self
            .voice
            .get(&g)
            .map(|v| v.iter().filter(|p| **p != me).copied().collect())
            .unwrap_or_default();
        self.media.set_voice_peers(g, peers);
    }

    fn voice_on(&mut self) -> AppResult<Vec<String>> {
        let g = self.current()?;
        if self.media.call_group() == Some(g) {
            return Ok(vec!["You are already in voice here.".into()]);
        }
        self.voice_off();
        let me = self.peer_id();
        self.voice.entry(g).or_default().insert(me);
        self.sync_voice_targets(g);
        if let Err(e) = self.media.join_call(g) {
            self.voice.entry(g).or_default().remove(&me);
            return Err(format!("can't start voice: {e}").into());
        }
        self.send_signal(g, &Signal::Voice { on: true }, None)?;
        Ok(vec![format!(
            "Joined voice in \"{}\". Use headphones: echo cancellation is not in yet.",
            self.group_label(g)
        )])
    }

    fn voice_off(&mut self) -> Vec<String> {
        let Some(g) = self.media.call_group() else {
            return vec![];
        };
        self.media.leave_call();
        let me = self.peer_id();
        if let Some(v) = self.voice.get_mut(&g) {
            v.remove(&me);
        }
        let _ = self.send_signal(g, &Signal::Voice { on: false }, None);
        vec!["Left voice.".into()]
    }

    /// `/share [open|private] [screen <id> | window <id>]`; the main screen
    /// when no source is given. Always 1080p 30 fps. `private`: only people
    /// in the call may watch.
    fn share_on(&mut self, arg: &str) -> AppResult<Vec<String>> {
        let g = self.current()?;
        let q = Quality::FULL_HD_30;
        let mut private = false;
        let mut source = Source::MainScreen;
        let usage = "usage: /share [open|private] [screen <id> | window <id>]";
        let mut words = arg.split_whitespace();
        while let Some(w) = words.next() {
            let mut id = || {
                words
                    .next()
                    .and_then(|v| v.parse::<u32>().ok())
                    .ok_or(usage)
            };
            match w {
                "screen" => source = Source::Screen(id()?),
                "window" => source = Source::Window(id()?),
                "private" => private = true,
                "open" => private = false,
                _ => return Err(usage.into()),
            }
        }
        let no_sound = self
            .media
            .start_share(g, source, q)
            .map_err(|e| format!("can't share: {e}"))?;
        let me = self.peer_id();
        self.share_private = private;
        self.screens
            .entry(g)
            .or_default()
            .insert(me, (q.label(), private));
        self.send_signal(
            g,
            &Signal::Screen {
                quality: Some(q.label()),
                private,
            },
            None,
        )?;
        let what = match source {
            Source::Window(_) => "a window",
            _ => "your screen",
        };
        let who = if private {
            "People in the call"
        } else {
            "Members"
        };
        let mut lines = vec![format!(
            "Sharing {what} at {} with its sound. {who} can click Watch.",
            q.label()
        )];
        if let Some(e) = no_sound {
            lines[0] = format!("Sharing {what} at {}. {who} can click Watch.", q.label());
            lines.push(format!("Sharing without sound: {e}"));
        }
        Ok(lines)
    }

    fn share_off(&mut self) -> Vec<String> {
        let Some((g, _, _)) = self.media.sharing() else {
            return vec![];
        };
        self.media.stop_share();
        let me = self.peer_id();
        if let Some(s) = self.screens.get_mut(&g) {
            s.remove(&me);
        }
        let _ = self.send_signal(
            g,
            &Signal::Screen {
                quality: None,
                private: false,
            },
            None,
        );
        vec!["Stopped sharing your screen.".into()]
    }

    fn watch(&mut self, arg: &str) -> AppResult<Vec<String>> {
        let g = self.current()?;
        let peer: PeerId = arg
            .trim()
            .parse()
            .map_err(|_| "usage: /watch <member id>")?;
        let Some((_, private)) = self.screens.get(&g).and_then(|s| s.get(&peer)).cloned() else {
            return Err("that member is not sharing a screen".into());
        };
        if private && self.media.call_group() != Some(g) {
            return Err("that stream is only for people in the call: join voice first".into());
        }
        self.unwatch()?;
        self.media.watch(g, peer);
        self.send_signal(g, &Signal::Watch { on: true }, Some(peer))?;
        Ok(vec![format!("Watching {}'s screen.", self.name_of(&peer))])
    }

    fn unwatch(&mut self) -> AppResult<Vec<String>> {
        let Some((g, peer)) = self.media.watching() else {
            return Ok(vec![]);
        };
        self.media.stop_watch();
        if self.groups.contains_key(&g) {
            self.send_signal(g, &Signal::Watch { on: false }, Some(peer))?;
        }
        Ok(vec![])
    }

    fn download(&mut self, arg: &str) -> AppResult<Vec<String>> {
        let g = self.current()?;
        let id = parse_file_id(arg)?;
        let me = self.peer_id();
        let (author, name, size, sent) = self
            .group_messages(g)
            .find_map(|m| match &m.body.content {
                Content::File {
                    id: fid,
                    name,
                    size,
                } if *fid == id => Some((m.author, name.clone(), *size, m.body.sent_unix)),
                _ => None,
            })
            .ok_or("no such file in this group")?;
        if Self::file_expired(sent) {
            return Err(format!(
                "\"{name}\" expired: shared files last {} days",
                FILE_TTL_SECS / 86_400
            )
            .into());
        }
        if author == me || self.vault.contains(id) {
            self.downloads.insert(id, FileState::Ready);
            return Ok(vec!["You already have this file; use Save.".into()]);
        }
        let candidates: Vec<PeerId> = self.roster(g).into_iter().filter(|p| *p != me).collect();
        self.media.transfers.download(crate::transfer::Download {
            group: g,
            id,
            size,
            author,
            candidates,
        });
        self.downloads.insert(
            id,
            FileState::Downloading {
                done: 0,
                total: 0,
                sources: 0,
            },
        );
        Ok(vec![format!(
            "Downloading \"{name}\" from everyone in the group who has it."
        )])
    }

    fn save_file(&mut self, arg: &str) -> AppResult<Vec<String>> {
        let id = parse_file_id(arg)?;
        let exported = self.vault.export(id, &downloads_dir())?;
        let path = exported.path.display().to_string();
        self.downloads.insert(id, FileState::Saved(path.clone()));
        let mut out = vec![format!("Saved to {path}")];
        if exported.risky {
            out.push(
                "Careful: this file type can run code. Only open it if you trust the sender."
                    .into(),
            );
        }
        Ok(out)
    }

    pub fn preview_image_from_vault(&self, id: &str) -> AppResult<(String, Vec<u8>)> {
        const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;
        let id = parse_file_id(id)?;
        if self.vault.manifest(id)?.size > MAX_IMAGE_BYTES as u64 {
            return Err("Image preview is limited to 64 MiB.".into());
        }
        let (name, data) = self.vault.get(id)?;
        let ext = Path::new(&name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "bmp" | "jpg" | "jpeg" | "png" | "tif" | "tiff") {
            return Err("I can preview BMP, JPEG, PNG and TIFF images.".into());
        }
        Ok((name, data))
    }

    pub fn preview_audio_from_vault(&mut self, id: &str) -> AppResult<Vec<String>> {
        const MAX_AUDIO_BYTES: usize = 128 * 1024 * 1024;
        let id = parse_file_id(id)?;
        if self.vault.manifest(id)?.size > MAX_AUDIO_BYTES as u64 {
            return Err("Audio preview is limited to 128 MiB.".into());
        }
        let (title, data) = self.vault.get(id)?;
        let ext = Path::new(&title)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !matches!(
            ext.as_str(),
            "mp3" | "ogg" | "oga" | "flac" | "wav" | "m4a" | "aac" | "mp4" | "mov" | "m4v"
        ) {
            return Err("I can preview MP3, OGG, FLAC, WAV, M4A and AAC audio files.".into());
        }
        self.play_audio_preview(title.clone(), ext, data)?;
        Ok(vec![format!("Playing {title} on this PC only.")])
    }

    pub fn pause_local_preview(&mut self, paused: bool) {
        self.media.set_local_preview_paused(paused);
    }

    pub fn video_from_vault(&mut self, id: &str) -> AppResult<(String, Vec<u8>)> {
        const MAX_VIDEO_PREVIEW_BYTES: usize = 128 * 1024 * 1024;
        let id = parse_file_id(id)?;
        if self.vault.manifest(id)?.size > MAX_VIDEO_PREVIEW_BYTES as u64 {
            return Err("Video preview is limited to 128 MiB.".into());
        }
        let (name, data) = self.vault.get(id)?;
        let ext = Path::new(&name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !matches!(
            ext.as_str(),
            "mp4" | "mov" | "m4v" | "mkv" | "webm" | "avi" | "mpeg" | "mpg" | "wmv" | "flv"
        ) {
            return Err("I can preview MP4, MOV, M4V, MKV, WebM, AVI and MPEG video files.".into());
        }
        // MP4-family audio uses the same local speaker mixer while the video
        // is shown. Other video containers remain silent.
        if matches!(ext.as_str(), "mp4" | "mov" | "m4v") {
            self.play_audio_preview(name.clone(), ext, data.clone())?;
        }
        Ok((name, data))
    }

    fn play_audio_preview(&mut self, title: String, ext: String, data: Vec<u8>) -> AppResult<()> {
        self.media.play_local_preview(zc_radio::Fetched {
            title,
            data,
            ext: Some(ext),
        })
    }

    // ---- radio ------------------------------------------------------------

    fn radio_add(&mut self, url: &str) -> AppResult<Vec<String>> {
        let g = self.current()?;
        let url = url.trim();
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return Err("usage: /radio <https link to a song>".into());
        }
        let me = self.peer_id();
        if let Some(info) = self.radio.get(&g)
            && info.dj != me
            && self.radio_host.as_ref().is_none_or(|h| h.group != g)
        {
            let dj = info.dj;
            self.send_signal(g, &Signal::RadioAdd { url: url.into() }, Some(dj))?;
            return Ok(vec![format!("Sent to the DJ, {}.", self.name_of(&dj))]);
        }
        match &mut self.radio_host {
            Some(h) if h.group != g => {
                return Err("you are already the DJ in another group".into());
            }
            Some(h) => {
                if h.queue.len() >= MAX_RADIO_QUEUE {
                    return Err("the queue is full".into());
                }
                h.queue.push_back(url.into());
            }
            None => {
                self.radio_host = Some(RadioHost {
                    group: g,
                    queue: VecDeque::from([url.to_string()]),
                    now: None,
                    loading: false,
                });
            }
        }
        let idle = self
            .radio_host
            .as_ref()
            .is_some_and(|h| h.now.is_none() && !h.loading);
        let mut out = vec![];
        if idle {
            out.extend(self.radio_next()?);
            out.push(
                "You are the DJ. People in voice hear the radio; others join voice to listen."
                    .into(),
            );
        } else {
            self.broadcast_radio()?;
            out.push("Added to the radio queue.".into());
        }
        Ok(out)
    }

    /// Starts the next queued link (we are the DJ).
    fn radio_next(&mut self) -> AppResult<Vec<String>> {
        self.media.radio_stop();
        let Some(h) = self.radio_host.as_mut() else {
            return Ok(vec![]);
        };
        let Some(url) = h.queue.pop_front() else {
            h.now = None;
            h.loading = false;
            self.broadcast_radio()?;
            return Ok(vec!["Radio: the queue is empty.".into()]);
        };
        h.now = Some(zc_radio::title_from_url(&url));
        h.loading = true;
        let group = h.group;
        let internal = self.internal.clone();
        tokio::spawn(async move {
            let result = zc_radio::fetch(&url).await.map_err(|e| e.to_string());
            let _ = internal.send(Internal::RadioFetched { group, url, result });
        });
        self.broadcast_radio()?;
        Ok(vec![])
    }

    fn broadcast_radio(&mut self) -> AppResult<()> {
        let Some(h) = &self.radio_host else {
            return Ok(());
        };
        let g = h.group;
        let state = Signal::RadioState {
            on: true,
            now: h.now.clone(),
            loading: h.loading,
            queue: h
                .queue
                .iter()
                .map(|u| zc_radio::title_from_url(u))
                .collect(),
        };
        self.send_signal(g, &state, None)
    }

    fn radio_dj(&self, g: GroupId) -> Option<PeerId> {
        if self.radio_host.as_ref().is_some_and(|h| h.group == g) {
            return Some(self.peer_id());
        }
        self.radio.get(&g).map(|r| r.dj)
    }

    fn radio_skip(&mut self) -> AppResult<Vec<String>> {
        let g = self.current()?;
        match self.radio_dj(g) {
            Some(dj) if dj == self.peer_id() => self.radio_next(),
            Some(dj) => {
                self.send_signal(g, &Signal::RadioSkip, Some(dj))?;
                Ok(vec![])
            }
            None => Err("the radio is off".into()),
        }
    }

    fn radio_stop(&mut self) -> AppResult<Vec<String>> {
        let g = self.current()?;
        match self.radio_dj(g) {
            Some(dj) if dj == self.peer_id() => {
                self.media.radio_stop();
                self.radio_host = None;
                self.send_signal(
                    g,
                    &Signal::RadioState {
                        on: false,
                        now: None,
                        loading: false,
                        queue: vec![],
                    },
                    None,
                )?;
                Ok(vec!["Radio stopped.".into()])
            }
            Some(dj) => {
                self.send_signal(g, &Signal::RadioStop, Some(dj))?;
                Ok(vec![])
            }
            None => Err("the radio is off".into()),
        }
    }

    // ---- signals ----------------------------------------------------------

    fn forget_activity(&mut self, g: GroupId, p: PeerId) {
        if self.voice.get_mut(&g).is_some_and(|v| v.remove(&p)) {
            self.sync_voice_targets(g);
        }
        if let Some(s) = self.screens.get_mut(&g) {
            s.remove(&p);
        }
        if self.media.watching() == Some((g, p)) {
            self.media.stop_watch();
        }
        self.media.remove_viewer(p);
        if self.radio.get(&g).is_some_and(|r| r.dj == p) {
            self.radio.remove(&g);
            self.media.set_dj(g, None);
        }
    }

    fn on_signal(&mut self, g: GroupId, sender: PeerId, sig: Signal) -> AppResult<Vec<String>> {
        let me = self.peer_id();
        let mut out = vec![];
        match sig {
            Signal::Profile { name, reply } => {
                let name = clean_name(&name);
                if !name.is_empty() {
                    self.names.insert(sender, name);
                }
                if !reply {
                    // They just came online or joined, so whatever we thought
                    // they were doing (voice, screen, radio) is over.
                    self.forget_activity(g, sender);
                    self.send_state(g, sender)?;
                }
            }
            Signal::StateQuery => self.send_state(g, sender)?,
            Signal::Voice { on } => {
                let set = self.voice.entry(g).or_default();
                let changed = if on {
                    set.insert(sender)
                } else {
                    set.remove(&sender)
                };
                self.sync_voice_targets(g);
                // Left the call: a private stream stops for them too.
                if !on
                    && self.share_private
                    && self.media.sharing().is_some_and(|(sg, _, _)| sg == g)
                    && self.media.remove_viewer(sender)
                {
                    self.send_signal(g, &Signal::WatchRefused, Some(sender))?;
                }
                if changed {
                    let what = if on { "joined" } else { "left" };
                    out.push(format!("{} {what} voice.", self.name_of(&sender)));
                    // A newcomer learns that we are here too.
                    if on && self.media.call_group() == Some(g) {
                        self.send_signal(g, &Signal::Voice { on: true }, Some(sender))?;
                    }
                }
            }
            Signal::Screen { quality, private } => {
                let screens = self.screens.entry(g).or_default();
                match quality {
                    Some(q) => {
                        if screens.insert(sender, (q, private)).is_none() {
                            out.push(format!(
                                "{} is sharing their screen.",
                                self.name_of(&sender)
                            ));
                        }
                    }
                    None => {
                        screens.remove(&sender);
                        if self.media.watching() == Some((g, sender)) {
                            self.media.stop_watch();
                            out.push(format!("{} stopped sharing.", self.name_of(&sender)));
                        }
                    }
                }
            }
            Signal::Leave => out.extend(self.member_left(g, sender)?),
            Signal::WatchRefused => {
                if self.media.watching() == Some((g, sender)) {
                    self.media.stop_watch();
                    out.push(format!(
                        "{}'s stream is only for people in the call.",
                        self.name_of(&sender)
                    ));
                }
            }
            Signal::Watch { on } => {
                let mine = self.media.sharing().is_some_and(|(sg, _, _)| sg == g);
                let in_call = self.voice.get(&g).is_some_and(|v| v.contains(&sender));
                if on && mine && self.share_private && !in_call {
                    self.send_signal(g, &Signal::WatchRefused, Some(sender))?;
                } else if on {
                    self.media.add_viewer(g, sender);
                    out.push(format!(
                        "{} is watching your screen.",
                        self.name_of(&sender)
                    ));
                } else {
                    self.media.remove_viewer(sender);
                }
            }
            Signal::RadioAdd { url } => {
                if self.radio_host.as_ref().is_some_and(|h| h.group == g) {
                    let who = self.name_of(&sender);
                    let prev = self.current;
                    self.current = Some(g);
                    let r = self.radio_add(&url);
                    self.current = prev;
                    r?;
                    out.push(format!("{who} added a song to the radio."));
                }
            }
            Signal::RadioState {
                on,
                now,
                loading,
                queue,
            } => {
                if on {
                    let started = !self.radio.contains_key(&g);
                    self.media.set_dj(g, Some(sender));
                    self.radio.insert(
                        g,
                        RadioInfo {
                            dj: sender,
                            now,
                            loading,
                            queue,
                        },
                    );
                    if started {
                        out.push(format!("{} started the radio.", self.name_of(&sender)));
                    }
                } else if self.radio.get(&g).is_some_and(|r| r.dj == sender) {
                    self.radio.remove(&g);
                    self.media.set_dj(g, None);
                    out.push("The radio stopped.".into());
                }
            }
            Signal::RadioSkip => {
                if self.radio_dj(g) == Some(me) {
                    out.extend(self.radio_next()?);
                }
            }
            Signal::RadioStop => {
                if self.radio_dj(g) == Some(me) {
                    let prev = self.current;
                    self.current = Some(g);
                    let r = self.radio_stop();
                    self.current = prev;
                    out.extend(r?);
                }
            }
            // Asked over the file streams now (see transfer.rs).
            Signal::FileWant { .. } => {}
        }
        Ok(out)
    }
}

const HELP: &str = "\
Commands:
  <text>              send a message to the current group
  /create <name>      create a group
  /groups, /use <n>   list groups, switch group
  /invite             propose an invite (the group votes; you get a ticket when it passes)
  /proposals          list open votes
  /vote <n> yes|no    vote on proposal n
  /join <ticket>      join a group with an invite ticket
  /refresh            ask everyone for the latest messages and state now
  /leavegroup         leave the current group (just you)
  /deletegroup        propose deleting the current group for everyone
  /members            list members of the current group
  /history            show the current group's messages
  /file <path>        share a file (stored in your encrypted vault)
  /download <id>      fetch a shared file; /save <id> writes it to Downloads
  /name <name>        set the name others see
  /voice [off]        join (or leave) voice in the current group
  /share [open|private] [screen <id> | window <id>], /unshare
                      share your screen or one window at 1080p 30 fps;
                      private: only people in the call can watch
  /watch <member id>, /unwatch          watch a member's screen
  /radio <link>       queue a song; /skip, /radiostop
  /export <path>      save your account to open on another PC (terminal client)
  /whoami             show your peer id
  /quit               exit";

/// Reads the saved account state in any format so far.
fn decode_saved(plain: &[u8]) -> AppResult<Saved> {
    let up =
        |g: BTreeMap<GroupId, GroupStateV2>| g.into_iter().map(|(k, v)| (k, v.into())).collect();
    let v4 = |v4: SavedV4| Saved {
        format: FORMAT,
        mls: v4.mls,
        groups: v4.groups,
        names: v4.names,
        my_name: v4.my_name,
        gone: BTreeMap::new(),
    };
    let saved = match postcard::from_bytes::<Saved>(plain) {
        Ok(s) if s.format == FORMAT => s,
        _ => match postcard::from_bytes::<SavedV4>(plain) {
            Ok(s) if s.format == FORMAT_V4 => v4(s),
            _ => match postcard::from_bytes::<SavedV2>(plain) {
                Ok(v2) => Saved {
                    format: FORMAT,
                    mls: v2.mls,
                    groups: up(v2.groups),
                    names: v2.names,
                    my_name: v2.my_name,
                    gone: BTreeMap::new(),
                },
                Err(_) => {
                    let v1: SavedV1 = postcard::from_bytes(plain)?;
                    Saved {
                        format: FORMAT,
                        mls: v1.mls,
                        groups: up(v1.groups),
                        names: BTreeMap::new(),
                        my_name: String::new(),
                        gone: BTreeMap::new(),
                    }
                }
            },
        },
    };
    Ok(saved)
}

#[cfg(test)]
mod format_tests {
    use super::*;

    /// A 1.0.9 save (ZC04) still opens, with no gone groups.
    #[test]
    fn older_saves_still_open() {
        let mut groups = BTreeMap::new();
        groups.insert(
            GroupId([7; 16]),
            GroupState {
                name: "club".into(),
                ..Default::default()
            },
        );
        let old = SavedV4 {
            format: FORMAT_V4,
            mls: vec![1, 2, 3],
            groups,
            names: BTreeMap::new(),
            my_name: "me".into(),
        };
        let s = decode_saved(&postcard::to_allocvec(&old).unwrap()).unwrap();
        assert_eq!(s.groups[&GroupId([7; 16])].name, "club");
        assert_eq!(s.my_name, "me");
        assert!(s.gone.is_empty());
        let new = postcard::to_allocvec(&s).unwrap();
        assert_eq!(decode_saved(&new).unwrap().format, FORMAT);
    }
}
