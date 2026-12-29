//! Application logic, independent of the UI: groups run by their admins,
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
use zc_chat::{ChannelId, ChannelLog, Content, GroupPayload, Message, MessageId};
use zc_core::crypto::SymmetricKey;
use zc_core::governance::{self, Action, Outcome, Proposal, Vote, decide};
use zc_core::{GroupId, Identity, Incoming, MlsClient, PeerId, code, crypto, invite};
use zc_files::{FileId, Vault};
use zc_net::{Config, Event, Node};
use zc_video::{Quality, Source};

use crate::AppResult;
use crate::archive::{self, ARCHIVE_AFTER_SECS};
use crate::media::SOUND_ONLY;
use crate::media::{Internal, Media, MediaShared, StreamId};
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
/// While in a call, we say so this often: anyone who missed it, or us
/// them, is right again after one round.
const VOICE_BEAT: std::time::Duration = std::time::Duration::from_secs(5);
/// How many more times we say that we left.
const VOICE_BYES: u8 = 3;
/// Someone in a call whose connection is gone for this long isn't in it.
const VOICE_LOST: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_millis(300)
} else {
    std::time::Duration::from_secs(20)
};
/// How long to wait before each further attempt to reach a member we have no
/// connection to. Whoever comes online connects by themselves; this is for
/// when both sides lost it, or both started at once. The last one repeats:
/// rarely, because every attempt asks the lookup services.
const REDIAL_SECS: [u64; 5] = [5, 10, 30, 120, 600];
/// A member is asked for everything at most this often, however often the
/// connection comes and goes; the next time waits for its turn.
const ASK_EVERY: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_secs(1)
} else {
    std::time::Duration::from_secs(10)
};
/// At most one request for missing keys per member in this time.
const KEYS_EVERY: std::time::Duration = std::time::Duration::from_secs(10);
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
/// How long someone removed while they were away can still connect, to be
/// told so.
const KICKED_TTL_SECS: u64 = 30 * 24 * 3600;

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
    /// "That group is gone for me": deleted by its creator (the signed
    /// proposal, so it can be checked; the votes are always empty now),
    /// or I left it.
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
    /// Members who may change the group: invite, channels, admins.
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
        /// How many people watch it now.
        viewers: u32,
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
    /// From a streamer, after `Screen`: the stream started `secs` ago, so
    /// players count its length from its start. Older versions ignore it.
    ScreenSince {
        secs: u64,
    },
    /// The author replaces the text of a message of theirs. Older versions
    /// ignore it.
    EditMessage {
        id: [u8; 32],
        text: String,
    },
    /// The author deletes a message of theirs. Older versions ignore it.
    DeleteMessage {
        id: [u8; 32],
    },
    /// My profile picture (a small PNG or JPEG), empty when I have none.
    /// Older versions ignore it.
    Picture {
        image: Vec<u8>,
    },
    /// I'm closing the app: show me offline now, not after the connection
    /// times out. Older versions ignore it.
    Offline,
    /// Whether I'm only listening (window away, no call, no stream).
    /// Older versions ignore it and show me online.
    Presence {
        listening: bool,
    },
    /// Everything I share now, sent after `Screen` (which only knows the
    /// first stream). Older versions ignore it.
    Streams {
        live: Vec<LiveInfo>,
    },
    /// `Watch` for one of someone's later streams. Older versions ignore it.
    WatchStream {
        slot: u8,
        on: bool,
    },
    /// After `Voice`: I joined the call `secs` ago, so everyone is seated in
    /// the order they came. Older versions ignore it.
    VoiceSince {
        secs: u64,
    },
}

#[derive(Serialize, Deserialize)]
struct LiveInfo {
    slot: u8,
    /// What it shows: "Chrome", "Screen 1", "Camera".
    name: String,
    quality: String,
    viewers: u32,
    /// How long ago it started.
    secs: u64,
}

/// A member's stream, as they announced it.
struct Live {
    /// Not told by older versions.
    name: Option<String>,
    quality: String,
    viewers: usize,
    since: std::time::Instant,
}

impl Live {
    /// They said again when it started. Each telling is a little off, so
    /// the first one stands unless it was plainly wrong: otherwise the
    /// channels would change places every time someone tunes in.
    fn started(&mut self, at: std::time::Instant) {
        let off = self.since.max(at) - self.since.min(at);
        if off > std::time::Duration::from_secs(5) {
            self.since = at;
        }
    }
}

/// A stream's name from another member, fit to show.
fn clean_stream_name(name: &str) -> Option<String> {
    let name: String = name.chars().filter(|c| !c.is_control()).take(32).collect();
    Some(name.trim().to_string()).filter(|n| !n.is_empty())
}

fn secs_ago(secs: u64) -> std::time::Instant {
    let now = std::time::Instant::now();
    now.checked_sub(std::time::Duration::from_secs(secs))
        .unwrap_or(now)
}

/// How long a change to "listening" must hold before it is announced, so
/// switching windows doesn't flicker it.
const LISTENING_AFTER: std::time::Duration = std::time::Duration::from_secs(3);
/// How long the app waits at exit for the "offline" notice to go out.
const OFFLINE_WAIT: std::time::Duration = std::time::Duration::from_millis(300);

/// What is kept besides the account state: edits, deletions and the
/// pictures of the people we know (`extras.zc`, sealed like the state).
#[derive(Serialize, Deserialize, Default)]
struct Extras {
    notes: Vec<Note>,
    pictures: Vec<(PeerId, Vec<u8>)>,
}

/// The group and channels open when the app was last used (`opened.zc`,
/// sealed like the state): it opens there again.
#[derive(Serialize, Deserialize, Default, Clone, PartialEq)]
struct Opened {
    group: Option<GroupId>,
    channels: BTreeMap<GroupId, ChannelId>,
}

/// An invite of ours under a short code (`codes.zc`). It is published while
/// we run, as only then we can let anyone in.
#[derive(Serialize, Deserialize)]
struct OpenCode {
    code: String,
    place: [u8; 32],
    sealed: String,
    group: GroupId,
    token: [u8; 16],
    expires_unix: u64,
    #[serde(skip)]
    note: Option<zc_net::Note>,
}

/// The invite in `text`, if it is there to join with: a message made by the
/// app, or nothing but the invite. Codes like ours open other things too.
pub fn offered_invite(text: &str, me: &str) -> Option<String> {
    let found = find_invite(text)?;
    let ours = text.contains("ZeroCukru") || code::parse(text).is_some();
    if found.starts_with("zc1") {
        let inv = invite::decode(&found, now()).ok()?;
        return (inv.author.to_string() != me).then_some(found);
    }
    ours.then_some(found)
}

/// The invite in `text`: a short code or a long `zc1` ticket, alone or with
/// words around it.
pub fn find_invite(text: &str) -> Option<String> {
    let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    invite::find(text)
        .or_else(|| code::parse(text))
        .or_else(|| text.split(|c| !word(c)).find_map(code::parse))
}

#[derive(Serialize, Deserialize)]
struct Note {
    group: GroupId,
    channel: ChannelId,
    edits: Vec<(MessageId, String)>,
    deleted: Vec<MessageId>,
}

/// Something new in a chat, for the window to turn into a notification.
#[derive(Clone, Debug)]
pub struct ChatNotice {
    pub group: String,
    pub author: String,
    /// The channel's name.
    pub channel: String,
    /// The text, or the file's name.
    pub preview: String,
    /// The message is a file (its name is the preview).
    pub is_file: bool,
    /// Where to go to read it: its group's and channel's numbers, as
    /// `/use` and `/channel` take them.
    pub group_no: usize,
    pub channel_no: usize,
    /// It landed in the chat the window shows right now.
    pub in_view: bool,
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
    /// The channel open in each group ("general" by default).
    channel: BTreeMap<GroupId, ChannelId>,
    /// What `opened.zc` says.
    opened: Opened,
    /// Invite codes we gave out that still open.
    codes: Vec<OpenCode>,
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
    /// When each of them joined, as near as we know.
    voice_since: HashMap<(GroupId, PeerId), std::time::Instant>,
    /// When we last said that we are in the call.
    voice_beat: std::time::Instant,
    /// The call we left, and how many more times to say so.
    voice_bye: Option<(GroupId, u8)>,
    /// For tests: messages that arrive now are lost.
    #[cfg(test)]
    pub(crate) deaf: bool,
    /// Members in a call without a connection, and since when.
    voice_lost: HashMap<PeerId, std::time::Instant>,
    /// When we last asked a member for keys we miss.
    keys_asked: HashMap<PeerId, std::time::Instant>,
    /// Members we have no connection to: how often we tried, and when next.
    redials: HashMap<PeerId, (usize, std::time::Instant)>,
    /// When we last asked a member for everything, and whether they are due
    /// again since.
    asked: HashMap<PeerId, (std::time::Instant, bool)>,
    /// Who shares a screen, per group: quality, and whether only people in
    /// Who streams what, per group: each member's streams by number.
    screens: HashMap<GroupId, BTreeMap<PeerId, BTreeMap<u8, Live>>>,
    /// Members who said they are only listening.
    listening: std::collections::HashSet<PeerId>,
    /// Members who said they are closing, until they say anything again.
    departed: std::collections::HashSet<PeerId>,
    /// The window is away (unfocused, minimized or in the tray) and nothing
    /// is playing in it, as the GUI last said.
    away: bool,
    /// What we want to show (`listening`), since when, and what was sent.
    presence_want: bool,
    presence_since: std::time::Instant,
    presence_sent: bool,
    radio: HashMap<GroupId, RadioInfo>,
    radio_host: Option<RadioHost>,
    downloads: HashMap<FileId, FileState>,
    internal: tokio::sync::mpsc::UnboundedSender<Internal>,
    /// Profile pictures by member, ours included.
    pictures: BTreeMap<PeerId, Arc<Vec<u8>>>,
    /// New messages from others, until the window takes them.
    notices: Vec<ChatNotice>,
    /// Edits, deletions or pictures changed since `extras.zc` was written.
    extras_dirty: bool,
}

/// Plain data for a front end to draw; no references into `App`.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// Our display name (or short id).
    pub me: String,
    /// Invite codes we gave out that still open.
    pub codes: Vec<String>,
    pub my_id: String,
    pub groups: Vec<GroupView>,
    pub current: Option<usize>,
    pub messages: Vec<MessageView>,
    pub members: Vec<MemberView>,
    /// We started the current group (only we can delete it).
    pub creator: bool,
    /// We are in voice in the current group.
    pub in_call: bool,
    /// We are in voice in another group (its name).
    pub call_elsewhere: Option<String>,
    /// What we share in the current group.
    pub sharing: Vec<StreamView>,
    /// The first stream we watch: its title and id.
    pub watching: Option<(String, String)>,
    /// Every stream we watch (title and id), in the order started.
    pub watches: Vec<(String, String)>,
    pub radio: Option<RadioView>,
    /// The current group's text channels, in order.
    pub channels: Vec<ChannelView>,
    /// We are an admin of the current group.
    pub admin: bool,
    /// Archived messages are shown (older than three months).
    pub showing_archive: bool,
    /// Profile pictures by full id: ours and the current group's members'.
    pub pictures: Vec<(String, Arc<Vec<u8>>)>,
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
    /// Online, but only listening (away, no call or stream).
    pub listening: bool,
    pub in_voice: bool,
    /// What they stream now, by number.
    pub streams: Vec<StreamView>,
    pub admin: bool,
    /// Started the group: can't be removed from it.
    pub creator: bool,
}

#[derive(Clone, Debug)]
pub struct StreamView {
    /// As `/watch` takes it (see [`crate::media::StreamId`]).
    pub id: String,
    /// As `/unshare` takes it, for ours.
    pub slot: u8,
    /// What it shows ("Chrome", "Camera"); older versions don't say.
    pub name: Option<String>,
    pub quality: String,
    /// How many watch it, as its sender last said.
    pub viewers: usize,
    /// When it started, as near as we know.
    pub since: std::time::Instant,
}

impl StreamView {
    /// Whether it has no picture.
    pub fn sound_only(&self) -> bool {
        self.quality == SOUND_ONLY
    }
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
    /// Hex id, as `/edit` and `/delete` take it.
    pub id: String,
    /// The author's full id.
    pub author_id: String,
    /// Its text was replaced by its author.
    pub edited: bool,
    pub author: String,
    pub mine: bool,
    pub text: String,
    pub file: Option<FileView>,
    /// When it was sent (Unix seconds).
    pub sent_unix: u64,
    /// From the archive (older than three months).
    pub archived: bool,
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
/// Group names are short: they head the chat in big letters.
pub const GROUP_NAME_MAX: usize = 10;

fn group_name(name: &str) -> AppResult<String> {
    let n: String = name.trim().chars().take(GROUP_NAME_MAX).collect();
    let n = n.trim().to_string();
    if n.is_empty() {
        return Err("a group needs a name".into());
    }
    Ok(n)
}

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
    if s.len() != 64 || !s.is_ascii() {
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
        Action::RenameGroup { name } => format!("rename the group to \"{name}\""),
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
            channel: BTreeMap::new(),
            opened: Opened::default(),
            codes: Vec::new(),
            show_archive: false,
            leaving: BTreeSet::new(),
            gone,
            pending: Vec::new(),
            names,
            my_name,
            media,
            voice: HashMap::new(),
            voice_since: HashMap::new(),
            voice_beat: std::time::Instant::now(),
            voice_bye: None,
            #[cfg(test)]
            deaf: false,
            voice_lost: HashMap::new(),
            keys_asked: HashMap::new(),
            redials: HashMap::new(),
            asked: HashMap::new(),
            screens: HashMap::new(),
            listening: Default::default(),
            departed: Default::default(),
            away: false,
            presence_want: false,
            presence_since: std::time::Instant::now(),
            presence_sent: false,
            radio: HashMap::new(),
            radio_host: None,
            downloads: HashMap::new(),
            internal,
            pictures: BTreeMap::new(),
            notices: Vec::new(),
            extras_dirty: false,
        };
        app.load_extras();
        app.load_opened();
        app.load_codes();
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
            codes: self.open_codes(),
            my_id: me.to_string(),
            groups,
            current,
            watching: self
                .media
                .watching()
                .map(|(g, id)| (self.stream_title(g, id), id.to_string())),
            watches: self
                .media
                .watching_all()
                .into_iter()
                .map(|(g, id)| (self.stream_title(g, id), id.to_string()))
                .collect(),
            ..Default::default()
        };
        let Some(g) = self.current else {
            return snap;
        };
        snap.in_call = call == Some(g);
        snap.call_elsewhere = call.filter(|c| *c != g).map(|c| self.group_label(c));
        if self.media.sharing() == Some(g) {
            snap.sharing = self.my_streams();
        }
        let ch = self.chan(g);
        let view = |m: &Message, archived: bool, id: MessageId, edit: Option<&str>| {
            let (text, file) = match &m.body.content {
                Content::Text(t) => (edit.unwrap_or(t).to_string(), None),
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
                id: hex(&id.0),
                author_id: m.author.to_string(),
                edited: edit.is_some(),
                author: self.name_of(&m.author),
                mine: m.author == me,
                text,
                file,
                sent_unix: m.body.sent_unix,
                archived,
            }
        };
        if self.show_archive {
            snap.messages = archive::read(&self.dir, &self.key, g)
                .unwrap_or_default()
                .iter()
                .filter(|m| m.body.channel == ch)
                .map(|m| {
                    let id = zc_chat::message_id(m).unwrap_or(MessageId([0; 32]));
                    view(m, true, id, None)
                })
                .collect();
        }
        snap.showing_archive = self.show_archive;
        if let Some(log) = self.logs.get(&(g, ch)) {
            snap.messages.extend(
                log.entries()
                    .map(|(id, m)| view(m, false, id, log.edited(&id))),
            );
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
        snap.pictures = self
            .pictures
            .iter()
            .map(|(p, img)| (p.to_string(), img.clone()))
            .collect();
        let voice = self.voice.get(&g);
        let screens = self.screens.get(&g);
        let admins = &self.groups[&g].admins;
        let creator = self.creator(g);
        snap.admin = admins.contains(&me);
        snap.creator = self.creator(g) == Some(me);
        snap.members = self
            .roster(g)
            .iter()
            .map(|p| MemberView {
                id: p.to_string(),
                key: p.0,
                name: self.name_of(p),
                me: *p == me,
                online: *p == me || (self.node.link(p).is_some() && !self.departed.contains(p)),
                listening: if *p == me {
                    self.presence_sent
                } else {
                    self.listening.contains(p)
                },
                in_voice: voice.is_some_and(|v| v.contains(p)),
                streams: if *p == me {
                    snap.sharing.clone()
                } else {
                    screens
                        .and_then(|s| s.get(p))
                        .into_iter()
                        .flatten()
                        .map(|(slot, l)| StreamView {
                            id: StreamId {
                                peer: *p,
                                slot: *slot,
                            }
                            .to_string(),
                            slot: *slot,
                            name: l.name.clone(),
                            quality: l.quality.clone(),
                            viewers: l.viewers,
                            since: l.since,
                        })
                        .collect()
                },
                admin: admins.contains(p),
                creator: creator == Some(*p),
            })
            .collect();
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

    fn my_streams(&self) -> Vec<StreamView> {
        let peer = self.peer_id();
        let view = |s: crate::media::ShareView| StreamView {
            id: StreamId { peer, slot: s.slot }.to_string(),
            slot: s.slot,
            name: Some(s.name),
            quality: s.quality,
            viewers: s.viewers,
            since: s.since,
        };
        self.media.shares().into_iter().map(view).collect()
    }

    fn live(&self, g: GroupId, id: StreamId) -> Option<&Live> {
        self.screens.get(&g)?.get(&id.peer)?.get(&id.slot)
    }

    /// "Cago: Chrome", or just "Cago" when we don't know what it shows.
    fn stream_title(&self, g: GroupId, id: StreamId) -> String {
        let who = self.name_of(&id.peer);
        match self.live(g, id).and_then(|l| l.name.as_ref()) {
            Some(name) => format!("{who}: {name}"),
            None => who,
        }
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

    /// The window says whether it is away (unfocused, minimized or in the
    /// tray) with nothing playing in it.
    pub fn set_away(&mut self, away: bool) {
        self.away = away;
        self.update_presence();
    }

    /// Announces "listening" or "online" when it changes: into listening
    /// only after it has held for a few seconds, back at once.
    pub fn update_presence(&mut self) {
        let want = self.away
            && self.media.call_group().is_none()
            && self.media.sharing().is_none()
            && self.media.watching().is_none();
        if want != self.presence_want {
            self.presence_want = want;
            self.presence_since = std::time::Instant::now();
        }
        if want == self.presence_sent
            || (want && !cfg!(test) && self.presence_since.elapsed() < LISTENING_AFTER)
        {
            return;
        }
        self.presence_sent = want;
        let groups: Vec<_> = self.groups.keys().copied().collect();
        for g in groups {
            let _ = self.send_signal(g, &Signal::Presence { listening: want }, None);
        }
    }

    /// Keeps the list of who is in voice right; call it every few seconds.
    /// A message can get lost, so being in a call is said again and again,
    /// and members whose connection is gone are taken out of it.
    pub fn voice_tick(&mut self) -> Vec<String> {
        self.redial();
        let due: Vec<PeerId> = self
            .asked
            .iter()
            .filter(|(p, (_, due))| *due && self.node.connected(p))
            .map(|(p, _)| *p)
            .collect();
        for p in due {
            let _ = self.greet(p);
        }
        let call = self.media.call_group();
        if let Some(g) = call
            && self.voice_beat.elapsed() >= VOICE_BEAT
        {
            self.voice_beat = std::time::Instant::now();
            let _ = self.say_in_voice(g, None);
        }
        if let Some((g, left)) = self.voice_bye.take()
            && call != Some(g)
        {
            let _ = self.send_signal(g, &Signal::Voice { on: false }, None);
            self.voice_bye = (left > 1).then_some((g, left - 1));
        }
        let me = self.peer_id();
        let listed: Vec<(GroupId, PeerId)> = self
            .voice
            .iter()
            .flat_map(|(g, v)| v.iter().map(|p| (*g, *p)))
            .filter(|(_, p)| *p != me)
            .collect();
        let mut out = vec![];
        let mut lost = HashMap::new();
        for (g, p) in listed {
            if self.node.link(&p).is_some() && !self.departed.contains(&p) {
                continue;
            }
            let since = self.voice_lost.get(&p).copied();
            let since = since.unwrap_or_else(std::time::Instant::now);
            if since.elapsed() < VOICE_LOST {
                lost.insert(p, since);
                continue;
            }
            self.forget_activity(g, p);
            if call == Some(g) {
                self.media.shared.chime(false);
            }
            out.push(format!("{} left voice.", self.name_of(&p)));
        }
        self.voice_lost = lost;
        out
    }

    /// Tries again to reach the members we lost.
    fn redial(&mut self) {
        let groups: Vec<_> = self.groups.keys().copied().collect();
        let everyone: BTreeSet<PeerId> = groups.iter().flat_map(|g| self.others(*g)).collect();
        self.redials.retain(|p, _| everyone.contains(p));
        for p in everyone {
            // Who said goodbye comes back by themselves.
            if self.node.connected(&p) || self.departed.contains(&p) {
                self.redials.remove(&p);
                continue;
            }
            self.dial(p);
        }
    }

    /// Tries to reach a member, unless we did a moment ago.
    fn dial(&mut self, p: PeerId) {
        let now = std::time::Instant::now();
        let (tries, next) = self.redials.get(&p).copied().unwrap_or((0, now));
        if now < next {
            return;
        }
        self.node.warm_up(p);
        let wait = REDIAL_SECS[tries.min(REDIAL_SECS.len() - 1)];
        let next = now + std::time::Duration::from_secs(wait);
        self.redials.insert(p, (tries + 1, next));
    }

    /// There is a new connection to `p`. Asking uses it, or makes another if
    /// they closed it at once, so without a limit that would go in circles.
    fn greet(&mut self, p: PeerId) -> AppResult<()> {
        if let Some((at, due)) = self.asked.get_mut(&p)
            && at.elapsed() < ASK_EVERY
        {
            *due = true;
            return Ok(());
        }
        self.asked.insert(p, (std::time::Instant::now(), false));
        self.ask_everything(p)
    }

    /// Asks one member for all we may have missed: what they are doing, key
    /// changes, messages.
    fn ask_everything(&mut self, p: PeerId) -> AppResult<()> {
        let since = now().saturating_sub(ARCHIVE_AFTER_SECS);
        let groups: Vec<_> = self.groups.keys().copied().collect();
        for g in groups {
            if !self.others(g).contains(&p) {
                continue;
            }
            let epoch = self.mls.epoch(g)?;
            self.send_wire(g, p, &Wire::CatchUp { group: g, epoch });
            self.send_signal(g, &Signal::StateQuery, Some(p))?;
            self.sync_channels(g, since, Some(p))?;
        }
        Ok(())
    }

    /// `from` wrote something we can't read, so we may have missed a change
    /// of the group's keys: ask them for it, and for what it said.
    fn ask_keys(&mut self, from: PeerId) {
        let asked = self.keys_asked.get(&from);
        if asked.is_some_and(|t| t.elapsed() < KEYS_EVERY) {
            return;
        }
        self.keys_asked.insert(from, std::time::Instant::now());
        let _ = self.ask_everything(from);
    }

    /// Tells every group we are closing.
    pub(crate) fn say_offline(&mut self) {
        let groups: Vec<_> = self.groups.keys().copied().collect();
        for g in groups {
            let _ = self.send_signal(g, &Signal::Offline, None);
        }
    }

    /// The address we go around a VPN with, if we do.
    pub fn around(&self) -> Option<std::net::Ipv4Addr> {
        self.node.around()
    }

    pub async fn shutdown(&mut self) {
        // Tell everyone first, so they show us offline at once.
        self.say_offline();
        tokio::time::sleep(OFFLINE_WAIT).await;
        self.voice_off();
        self.media.stop_local_preview();
        self.share_off(None);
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
        if self.drop_used_codes() {
            self.save_codes()?;
        }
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
        if self.extras_dirty {
            self.extras_dirty = false;
            let extras = Extras {
                notes: self
                    .logs
                    .iter()
                    .filter_map(|((g, ch), log)| {
                        let (edits, deleted) = log.annotations();
                        (!edits.is_empty() || !deleted.is_empty()).then_some(Note {
                            group: *g,
                            channel: *ch,
                            edits,
                            deleted,
                        })
                    })
                    .collect(),
                pictures: self
                    .pictures
                    .iter()
                    .map(|(p, img)| (*p, img.as_ref().clone()))
                    .collect(),
            };
            let sealed = crypto::seal(
                &self.key,
                b"zc-app-extras",
                &zeroize::Zeroizing::new(postcard::to_allocvec(&extras)?),
            )?;
            self.saver.put(self.dir.join(store::EXTRAS_FILE), sealed)?;
        }
        Ok(())
    }

    /// Remembers which group and channels are open, if that changed.
    fn save_opened(&mut self) -> AppResult<()> {
        let now = Opened {
            group: self.current,
            channels: self.channel.clone(),
        };
        if now != self.opened {
            let plain = postcard::to_allocvec(&now)?;
            let sealed = crypto::seal(&self.key, b"zc-app-opened", &plain)?;
            self.saver.put(self.dir.join(store::OPENED_FILE), sealed)?;
            self.opened = now;
        }
        Ok(())
    }

    /// Opens the group and channels of last time. Without them (a first
    /// start, or a group since left) it stays the first group; a deleted
    /// channel is passed over by `chan`.
    fn load_opened(&mut self) {
        let Ok(sealed) = std::fs::read(self.dir.join(store::OPENED_FILE)) else {
            return;
        };
        let Ok(plain) = crypto::open(&self.key, b"zc-app-opened", &sealed) else {
            return;
        };
        let Ok(opened) = postcard::from_bytes::<Opened>(&plain) else {
            return;
        };
        if let Some(g) = opened.group.filter(|g| self.groups.contains_key(g)) {
            self.current = Some(g);
        }
        self.channel = opened.channels.clone();
        self.channel.retain(|g, _| self.groups.contains_key(g));
        self.opened = opened;
    }

    /// Publishes the codes from earlier runs again.
    fn load_codes(&mut self) {
        let Ok(sealed) = std::fs::read(self.dir.join(store::CODES_FILE)) else {
            return;
        };
        let codes = crypto::open(&self.key, b"zc-app-codes", &sealed)
            .ok()
            .and_then(|plain| postcard::from_bytes(&plain).ok());
        self.codes = codes.unwrap_or_default();
        self.drop_used_codes();
        for c in &mut self.codes {
            c.note = self.node.publish_note(&c.place, &c.sealed).ok().flatten();
        }
    }

    /// The codes we gave out that still open.
    pub fn open_codes(&self) -> Vec<String> {
        self.codes.iter().map(|c| c.code.clone()).collect()
    }

    fn save_codes(&self) -> AppResult<()> {
        let plain = zeroize::Zeroizing::new(postcard::to_allocvec(&self.codes)?);
        let sealed = crypto::seal(&self.key, b"zc-app-codes", &plain)?;
        Ok(self.saver.put(self.dir.join(store::CODES_FILE), sealed)?)
    }

    /// Whether any used or expired code, or one of a group we left, went.
    fn drop_used_codes(&mut self) -> bool {
        let before = self.codes.len();
        let groups = &self.groups;
        self.codes.retain(|c| {
            let open = |st: &GroupState| !st.used_tokens.contains(&c.token);
            now() <= c.expires_unix && groups.get(&c.group).is_some_and(open)
        });
        self.codes.len() != before
    }

    /// A short code for our approved invite `token`. None without lookups.
    fn make_code(
        &mut self,
        g: GroupId,
        token: [u8; 16],
        expires_unix: u64,
    ) -> AppResult<Option<String>> {
        let bare = zc_net::bare_addr(self.peer_id())?;
        let inv = invite::create(&self.identity, g, token, expires_unix, bare)?;
        let code = code::generate()?;
        let keys = code::keys(&code)?;
        let sealed = code::seal(&keys, &inv)?;
        let Some(note) = self.node.publish_note(&keys.place, &sealed)? else {
            return Ok(None);
        };
        self.codes.push(OpenCode {
            code: code.clone(),
            place: *keys.place,
            sealed,
            group: g,
            token,
            expires_unix,
            note: Some(note),
        });
        self.save_codes()?;
        Ok(Some(code))
    }

    /// Puts back edits, deletions and pictures kept from earlier runs.
    fn load_extras(&mut self) {
        let Ok(sealed) = std::fs::read(self.dir.join(store::EXTRAS_FILE)) else {
            return;
        };
        let Ok(plain) = crypto::open(&self.key, b"zc-app-extras", &sealed) else {
            return;
        };
        let Ok(extras) = postcard::from_bytes::<Extras>(&plain) else {
            return;
        };
        for n in extras.notes {
            if let Some(log) = self.logs.get_mut(&(n.group, n.channel)) {
                log.restore(n.edits, n.deleted);
            }
        }
        for (p, img) in extras.pictures {
            self.pictures.insert(p, Arc::new(img));
        }
    }

    /// The channel of the current group's message `id`, if it is there.
    fn channel_of_message(&self, g: GroupId, id: &MessageId) -> Option<ChannelId> {
        self.logs
            .iter()
            .find(|((lg, _), log)| *lg == g && log.get(id).is_some())
            .map(|((_, ch), _)| *ch)
    }

    fn parse_message_id(arg: &str) -> AppResult<MessageId> {
        let bytes = (arg.len() == 64 && arg.is_ascii())
            .then(|| {
                (0..32)
                    .map(|i| u8::from_str_radix(&arg[i * 2..i * 2 + 2], 16).ok())
                    .collect::<Option<Vec<u8>>>()
            })
            .flatten()
            .ok_or("that is not a message id")?;
        let mut id = [0u8; 32];
        id.copy_from_slice(&bytes);
        Ok(MessageId(id))
    }

    /// `/edit <id> <text>`: replaces the text of a message of ours.
    fn edit_message(&mut self, arg: &str) -> AppResult<Vec<String>> {
        let g = self.current()?;
        let (id, text) = arg.split_once(' ').ok_or("usage: /edit <id> <text>")?;
        let id = Self::parse_message_id(id)?;
        let text = text.trim().to_string();
        let me = self.peer_id();
        let ch = self.channel_of_message(g, &id).ok_or("no such message")?;
        if !self.log_mut(g, ch).edit(id, &me, text.clone()) {
            return Err("you can only edit your own text messages".into());
        }
        self.extras_dirty = true;
        self.send_signal(g, &Signal::EditMessage { id: id.0, text }, None)?;
        Ok(vec![])
    }

    /// `/delete <id>`: takes a message of ours away for everyone.
    fn delete_message(&mut self, arg: &str) -> AppResult<Vec<String>> {
        let g = self.current()?;
        let id = Self::parse_message_id(arg.trim())?;
        let me = self.peer_id();
        let ch = self.channel_of_message(g, &id).ok_or("no such message")?;
        if !self.log_mut(g, ch).delete(id, &me) {
            return Err("you can only delete your own messages".into());
        }
        self.extras_dirty = true;
        self.send_signal(g, &Signal::DeleteMessage { id: id.0 }, None)?;
        Ok(vec![])
    }

    /// `/picture <file>` or `/picture remove`: our profile picture.
    fn set_picture(&mut self, arg: &str) -> AppResult<Vec<String>> {
        if arg == "remove" {
            self.pictures.remove(&self.peer_id());
            return self.share_picture(true);
        }
        let bytes = std::fs::read(arg.trim_matches('"'))?;
        self.set_picture_bytes(&bytes)
    }

    /// Our picture from an image's bytes (a file, or what the crop box made).
    pub fn set_picture_bytes(&mut self, bytes: &[u8]) -> AppResult<Vec<String>> {
        let me = self.peer_id();
        self.pictures
            .insert(me, Arc::new(crate::picture::from_file(bytes)?));
        let out = self.share_picture(false)?;
        self.save()?;
        Ok(out)
    }

    fn share_picture(&mut self, removed: bool) -> AppResult<Vec<String>> {
        self.extras_dirty = true;
        let groups: Vec<_> = self.groups.keys().copied().collect();
        for g in groups {
            self.send_picture(g, None)?;
        }
        Ok(vec![if removed {
            "Your picture is gone.".into()
        } else {
            "Others now see your new picture.".into()
        }])
    }

    fn send_picture(&mut self, g: GroupId, to: Option<PeerId>) -> AppResult<()> {
        let image = self
            .pictures
            .get(&self.peer_id())
            .map(|p| p.as_ref().clone())
            .unwrap_or_default();
        self.send_signal(g, &Signal::Picture { image }, to)
    }

    /// For tests: pretends `peer` announced a stream in the current group.
    #[cfg(test)]
    pub(crate) fn test_announce_stream(&mut self, peer: PeerId) {
        let g = self.current.unwrap();
        self.screens
            .entry(g)
            .or_default()
            .entry(peer)
            .or_default()
            .insert(
                0,
                Live {
                    name: None,
                    quality: Quality::FULL_HD_30.label(),
                    viewers: 0,
                    since: std::time::Instant::now(),
                },
            );
    }

    /// For tests: tells the group we stream these, as (number, name),
    /// without any running.
    #[cfg(test)]
    pub(crate) fn test_send_streams(&mut self, live: &[(u8, &str)]) {
        let g = self.current.unwrap();
        let quality = Quality::FULL_HD_30.label();
        let screen = Signal::Screen {
            quality: live.iter().any(|l| l.0 == 0).then(|| quality.clone()),
            private: true,
            viewers: 0,
        };
        self.send_signal(g, &screen, None).unwrap();
        self.send_signal(g, &Signal::ScreenSince { secs: 0 }, None)
            .unwrap();
        let live = live
            .iter()
            .map(|(slot, name)| LiveInfo {
                slot: *slot,
                name: name.to_string(),
                quality: quality.clone(),
                viewers: 0,
                secs: 0,
            })
            .collect();
        self.send_signal(g, &Signal::Streams { live }, None)
            .unwrap();
    }

    /// For tests: `from` brings us a ticket, whoever it names.
    #[cfg(test)]
    pub(crate) fn test_ticket(&mut self, from: PeerId, ticket: &str) -> AppResult<()> {
        let req = JoinRequest {
            ticket: ticket.into(),
            key_package: vec![],
            addr: vec![],
        };
        self.accept_join(from, &postcard::to_allocvec(&req)?)
            .map(|_| ())
    }

    /// For tests: who we think is in the current group's call.
    #[cfg(test)]
    pub(crate) fn test_voice(&mut self) -> &mut BTreeSet<PeerId> {
        let g = self.current.unwrap();
        self.voice.entry(g).or_default()
    }

    /// For tests: the join (true) and leave sounds asked for so far.
    #[cfg(test)]
    pub(crate) fn test_chimes(&self) -> std::sync::MutexGuard<'_, Vec<bool>> {
        self.media.shared.chimes.lock().unwrap()
    }

    /// For tests: says we joined or left the call, without a microphone.
    #[cfg(test)]
    pub(crate) fn test_say_voice(&mut self, on: bool) {
        let g = self.current.unwrap();
        self.send_signal(g, &Signal::Voice { on }, None).unwrap();
    }

    /// For tests: says we have been in the call for `secs`.
    #[cfg(test)]
    pub(crate) fn test_say_voice_since(&mut self, secs: u64) {
        let g = self.current.unwrap();
        self.send_signal(g, &Signal::Voice { on: true }, None)
            .unwrap();
        self.send_signal(g, &Signal::VoiceSince { secs }, None)
            .unwrap();
    }

    /// For tests: where `who` sits in the current group's call.
    #[cfg(test)]
    pub(crate) fn test_seat(&self, who: PeerId) -> Option<f32> {
        self.media.shared.test_seat(self.current.unwrap(), who)
    }

    /// For tests: the next `voice_tick` says again that we are in the call.
    #[cfg(test)]
    pub(crate) fn test_voice_beat_due(&mut self) {
        self.voice_beat -= VOICE_BEAT;
    }

    /// For tests: tells the group our stream ended, without one running.
    #[cfg(test)]
    pub(crate) fn test_send_stream_end(&mut self) {
        let g = self.current.unwrap();
        let signal = Signal::Screen {
            quality: None,
            private: false,
            viewers: 0,
        };
        self.send_signal(g, &signal, None).unwrap();
    }

    /// For tests: sends an edit for any message id, as a cheater would.
    #[cfg(test)]
    pub(crate) fn test_forge_edit(&mut self, id: [u8; 32], text: &str) {
        let g = self.current.unwrap();
        let _ = self.send_signal(
            g,
            &Signal::EditMessage {
                id,
                text: text.into(),
            },
            None,
        );
    }

    /// New messages from others since the window last asked.
    pub fn take_notices(&mut self) -> Vec<ChatNotice> {
        std::mem::take(&mut self.notices)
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
        for g in self.groups.keys() {
            everyone.extend(self.kicked(*g));
        }
        everyone.remove(&me);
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

    /// Who an admin removed from `g` lately. They may still ask what became
    /// of the group, and get nothing but the change that removed them.
    fn kicked(&self, g: GroupId) -> BTreeSet<PeerId> {
        let Some(st) = self.groups.get(&g) else {
            return BTreeSet::new();
        };
        let members = self.mls.members(g).unwrap_or_default();
        let creator = self.creator(g);
        st.proposals
            .iter()
            .filter(|p| now().saturating_sub(p.body.created_unix) < KICKED_TTL_SECS)
            .filter_map(|p| match p.body.action {
                Action::Kick { peer } if !members.contains(&peer) => Some((p, peer)),
                _ => None,
            })
            .filter(|(p, _)| decide(p, &st.admins, creator) == Outcome::Passed)
            .map(|(_, peer)| peer)
            .collect()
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

    /// Fire-and-forget: a peer that is offline catches up once connected.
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
        if let Some(a) = addr {
            self.node.remember_addr(to, &a);
        }
        self.node.post(to, bytes);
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
                // The rest is asked of everyone as they connect.
                self.send_profile(g, None, false)?;
                continue;
            }
            self.send_signal(g, &Signal::StateQuery, None)?;
            let epoch = self.mls.epoch(g)?;
            self.broadcast_wire(g, &Wire::CatchUp { group: g, epoch }, None);
            self.sync_channels(g, since, None)?;
        }
        Ok(())
    }

    /// Asks the group (or one of them) for messages we miss, channel by
    /// channel.
    fn sync_channels(&mut self, g: GroupId, since: u64, to: Option<PeerId>) -> AppResult<()> {
        let reqs: Vec<GroupPayload> = self
            .logs
            .iter()
            .filter(|((lg, _), _)| *lg == g)
            .map(|(_, log)| log.sync_request(since))
            .collect();
        for req in reqs {
            self.send_payload(g, &req, to)?;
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
            .ok_or_else(|| "no group selected: /create <name> or /join <code>".into())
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
            "kick" => self.kick_cmd(rest)?,
            "renamegroup" => {
                let g = self.current()?;
                let name = group_name(rest)?;
                self.propose(g, Action::RenameGroup { name })?
            }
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
            "join" => self.join(rest).await?,
            "file" => self.share_file(rest)?,
            "edit" => self.edit_message(rest)?,
            "delete" => self.delete_message(rest)?,
            "picture" => self.set_picture(rest)?,
            "download" => self.download(rest)?,
            "save" => self.save_file(rest)?,
            "preview" if rest == "stop" => {
                self.media.stop_local_preview();
                vec![]
            }
            "name" => self.set_name(rest)?,
            "voice" => match rest {
                "off" => {
                    let out = self.voice_off();
                    if !out.is_empty() {
                        self.media.shared.leave_chime();
                    }
                    out
                }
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
            "unshare" => self.share_off_cmd(rest)?,
            "watch" => self.watch(rest)?,
            "unwatch" => self.unwatch(rest)?,
            "radio" => self.radio_add(rest)?,
            "skip" => self.radio_skip()?,
            "radiostop" => self.radio_stop()?,
            "say" => self.say(rest)?,
            other => vec![format!("unknown command /{other} — try /help")],
        };
        self.save()?;
        self.save_opened()?;
        Ok(out)
    }

    fn create_group(&mut self, name: &str) -> AppResult<Vec<String>> {
        let name = if name.trim().is_empty() {
            "friends".to_string()
        } else {
            group_name(name)?
        };
        let name = name.as_str();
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

    /// The group's creator, as the group's keys record it (the same on
    /// every PC). `None` once the creator has left: then any admin may
    /// delete the group.
    fn creator(&self, g: GroupId) -> Option<PeerId> {
        self.mls.creator(g).ok().flatten()
    }

    /// Refuses, before anything is sent, what we aren't allowed to do.
    fn check_allowed(&self, g: GroupId, action: &Action) -> AppResult<()> {
        let me = self.peer_id();
        let st = self.groups.get(&g).ok_or("unknown group")?;
        match action {
            Action::DeleteGroup if self.creator(g) != Some(me) => {
                Err("Only the person who created the group can delete it.".into())
            }
            Action::Kick { peer } | Action::SetAdmin { peer, admin: false }
                if self.creator(g) == Some(*peer) =>
            {
                Err("The group's creator can't be removed or lose admin.".into())
            }
            _ if !st.admins.contains(&me) => Err("Only admins can do that.".into()),
            _ => Ok(()),
        }
    }

    /// Makes a change to the group. Admins' changes take effect at once.
    fn propose(&mut self, g: GroupId, action: Action) -> AppResult<Vec<String>> {
        self.check_allowed(g, &action)?;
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
            out.push(format!("Asked to {what}."));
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
        let peer = self.member_by_id(g, who)?;
        if self.groups[&g].admins.contains(&peer) == admin {
            return Ok(vec![if admin {
                "They're already an admin.".into()
            } else {
                "They aren't an admin.".into()
            }]);
        }
        self.propose(g, Action::SetAdmin { peer, admin })
    }

    fn member_by_id(&self, g: GroupId, id: &str) -> AppResult<PeerId> {
        let id = id.trim();
        self.roster(g)
            .into_iter()
            .find(|p| p.to_string() == id || p.short() == id)
            .ok_or_else(|| "no such member".into())
    }

    /// `/kick <member id>`: removes someone from the current group (admins).
    fn kick_cmd(&mut self, arg: &str) -> AppResult<Vec<String>> {
        let g = self.current()?;
        if arg.is_empty() {
            return Err("usage: /kick <member id>".into());
        }
        let peer = self.member_by_id(g, arg)?;
        if peer == self.peer_id() {
            return Err("To go yourself, leave the group instead.".into());
        }
        self.propose(g, Action::Kick { peer })
    }

    /// An admin removed `who`; `by` had the right to. Everyone hides them at
    /// once; the admin changes the group's keys, so they can't read on.
    fn member_kicked(&mut self, g: GroupId, who: PeerId, by: PeerId) -> AppResult<Vec<String>> {
        let me = self.peer_id();
        if who == me {
            let name = self.drop_group(g, None);
            return Ok(vec![format!("You were removed from \"{name}\".")]);
        }
        if !self.mls.members(g)?.contains(&who) {
            // The key change came first, and was announced.
            return Ok(vec![]);
        }
        let line = format!(
            "{} removed {} from the group.",
            self.name_of(&by),
            self.name_of(&who)
        );
        if by == me {
            let epoch = self.mls.epoch(g)?;
            let commit = self.mls.remove_member(g, who)?;
            if let Some(st) = self.groups.get_mut(&g) {
                st.commits.push((epoch, commit.clone()));
                st.joined.remove(&who);
                st.admins.remove(&who);
            }
            // Before anything else is sent: it goes out with the new keys.
            let wire = Wire::Mls(commit);
            self.broadcast_wire(g, &wire, None);
            self.send_wire(g, who, &wire);
        } else {
            self.leaving.insert((g, who));
        }
        self.cut_off(g, who);
        self.refresh_allowlist();
        Ok(vec![line])
    }

    /// Ends what someone no longer in the group was doing there.
    fn cut_off(&mut self, g: GroupId, who: PeerId) {
        let in_call = self.media.call_group() == Some(g)
            && self.voice.get(&g).is_some_and(|v| v.contains(&who));
        self.forget_activity(g, who);
        if in_call {
            self.media.shared.chime(false);
        }
    }

    /// Tells `to` what we are doing: name, call, screen share, radio.
    fn send_state(&mut self, g: GroupId, to: PeerId) -> AppResult<()> {
        self.send_profile(g, Some(to), true)?;
        if self.pictures.contains_key(&self.peer_id()) {
            self.send_picture(g, Some(to))?;
        }
        if self.presence_sent {
            self.send_signal(g, &Signal::Presence { listening: true }, Some(to))?;
        }
        // Also when we aren't: they may think we still are.
        let on = self.media.call_group() == Some(g);
        if on {
            self.say_in_voice(g, Some(to))?;
        } else {
            self.send_signal(g, &Signal::Voice { on }, Some(to))?;
        }
        if self.media.sharing() == Some(g) {
            self.announce_streams(g, Some(to))?;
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
        if self.media.remove_viewer(who, None) {
            let _ = self.announce_streams(g, None);
        }
        if let Some(s) = self.screens.get_mut(&g) {
            s.remove(&who);
        }
        self.media.stop_watch_peer(g, who);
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
            self.media.shared.lan.leave();
        }
        if self.media.sharing() == Some(g) {
            self.media.stop_share(None);
        }
        if self.media.watching_all().iter().any(|w| w.0 == g) {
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
        self.check_allowed(g, &Action::Invite { token })?;
        let p = governance::propose(&self.identity, g, Action::Invite { token }, now())?;
        let st = self.groups.get_mut(&g).ok_or("unknown group")?;
        st.my_invites.insert(token);
        st.proposals.push(p.clone());
        self.send_payload(g, &GroupPayload::Proposal(p), None)?;
        let mut out = self.evaluate(g)?;
        if out.is_empty() {
            out.push("Making the invite…".into());
        }
        Ok(out)
    }

    /// The group's members, without those who said they left.
    fn roster(&self, g: GroupId) -> Vec<PeerId> {
        let mut m = self.mls.members(g).unwrap_or_default();
        m.retain(|p| !self.leaving.contains(&(g, *p)));
        m
    }

    /// Applies the changes we haven't looked at yet, or refuses them.
    fn evaluate(&mut self, g: GroupId) -> AppResult<Vec<String>> {
        let creator = self.creator(g);
        let me = self.peer_id();
        let addr = self.node.addr_bytes();
        let mut out = vec![];
        let mut delete_group = None;
        let mut kicks = vec![];
        let mut invites = vec![];
        let st = self.groups.get_mut(&g).ok_or("unknown group")?;
        let open: Vec<Proposal> = st
            .proposals
            .iter()
            .filter(|p| !st.decided.contains(&p.body.id))
            .cloned()
            .collect();
        for p in open {
            let outcome = decide(&p, &st.admins, creator);
            st.decided.insert(p.body.id);
            if outcome != Outcome::Passed {
                if p.author == me {
                    out.push(format!("Not allowed: {}.", describe(&p.body.action)));
                }
                continue;
            }
            match p.body.action {
                Action::Invite { token } => {
                    st.approved_tokens.insert(token);
                    if st.my_invites.remove(&token) {
                        invites.push(token);
                    } else {
                        out.push(format!("{} made an invite.", short(&p.author)));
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
                Action::RenameGroup { ref name } => {
                    out.push(format!("The group \"{}\" is now \"{name}\".", st.name));
                    st.name = name.clone();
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
                Action::Kick { peer } => kicks.push((peer, p.author)),
                ref other => out.push(format!(
                    "Not done yet: {} (comes in a later version)",
                    describe(other)
                )),
            }
        }
        for token in invites {
            let until = now() + INVITE_VALID_SECS;
            let inv = invite::create(&self.identity, g, token, until, addr.clone())?;
            // Without a code the long ticket still works.
            let code = self.make_code(g, token, until).unwrap_or_else(|e| {
                eprintln!("no short code: {e}");
                None
            });
            out.push(format!(
                "Send this one-time invite to your friend (valid 7 days):\n{}\n{}",
                code.unwrap_or_default(),
                invite::encode(&inv)?
            ));
        }
        for (who, by) in kicks {
            if self.groups.contains_key(&g) {
                out.extend(self.member_kicked(g, who, by)?);
            }
        }
        if let Some(evidence) = delete_group {
            let name = self.drop_group(g, Some(evidence));
            out.push(format!("The group \"{name}\" was deleted by its creator."));
        }
        Ok(out)
    }

    /// The long form of the invite a short code opens.
    async fn look_up(&self, code: &str) -> AppResult<String> {
        // Slow on purpose: off the thread that keeps connections going.
        let code = code.to_string();
        let keys = tokio::task::spawn_blocking(move || code::keys(&code)).await??;
        let sealed = self.node.find_note(&keys.place).await.ok_or(
            "No invite under that code. Check the code and your connection, \
             or ask for a new one.",
        )?;
        let addr = |author| zc_net::bare_addr(author).unwrap_or_default();
        Ok(invite::encode(&code::open(&keys, &sealed, addr)?)?)
    }

    async fn join(&mut self, text: &str) -> AppResult<Vec<String>> {
        let found = find_invite(text).ok_or("That is no invite, or the code has a typo.")?;
        let ticket = match code::parse(&found) {
            Some(code) => self.look_up(&code).await?,
            None => found,
        };
        let inv = invite::decode(&ticket, now())?;
        if self.groups.contains_key(&inv.body.group) {
            return Ok(vec!["You are already in that group.".into()]);
        }
        let req = JoinRequest {
            ticket,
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
        // Only now: until an invite is accepted, the old keys tell members
        // who were away that we left.
        self.mls.forget(inv.body.group)?;
        self.gone.remove(&inv.body.group);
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
        self.sync_channels(g, 0, None)?;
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
            Event::Connected { peer } => {
                self.greet(peer)?;
                vec![]
            }
            Event::Disconnected { peer } => {
                // At once: in a call every second counts.
                let ours = self.groups.keys().any(|g| self.others(*g).contains(&peer));
                if ours && !self.departed.contains(&peer) {
                    self.dial(peer);
                }
                vec![]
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
        #[cfg(test)]
        if self.deaf {
            return vec![];
        }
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
        // A removed admin doesn't come back on an invite of their own.
        if !st.admins.contains(&inv.author) {
            return Err("whoever made this invite is no longer an admin".into());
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
        let Some(st) = self.groups.get(&g) else {
            return Ok(vec![]);
        };
        // Someone who left may be out of the group here already: their
        // goodbye can come first. Someone who was removed has no say.
        let removed = |p: &Proposal| matches!(p.body.action, Action::Kick { peer } if peer == from);
        let member = self.mls.members(g)?.contains(&from);
        if !member && st.proposals.iter().any(removed) {
            return Ok(vec![]);
        }
        if let Some((p, votes)) = deleted
            && member
            && p.body.group == g
            && matches!(p.body.action, Action::DeleteGroup)
        {
            let admins = self.groups[&g].admins.clone();
            if decide(&p, &admins, self.creator(g)) == Outcome::Passed {
                let name = self.drop_group(g, Some((p, votes)));
                self.save()?;
                return Ok(vec![format!(
                    "The group \"{name}\" was deleted by its creator."
                )]);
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
        if !self.mls.members(g).unwrap_or_default().contains(&from)
            && !self.kicked(g).contains(&from)
        {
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
                // Probably arrived before the commit it depends on; retry
                // later, and ask in case that commit never comes.
                if tries == 0 {
                    self.ask_keys(from);
                }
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
            // Some may have been given up on while the keys were missing.
            let since = now().saturating_sub(ARCHIVE_AFTER_SECS);
            let _ = self.sync_channels(g, since, None);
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
        let mut left = vec![];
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
            let since = st.joined.remove(&p).unwrap_or(0);
            let kicked = st.proposals.iter().any(|x| {
                matches!(x.body.action, Action::Kick { peer } if peer == p)
                    && x.body.created_unix >= since
            });
            let how = if kicked { "was removed from" } else { "left" };
            out.push(format!("+ {} {how} \"{}\".", short(&p), st.name));
            left.push(p);
        }
        if out.is_empty() {
            out.push(format!("+ keys rotated in \"{}\".", st.name));
        }
        for p in left {
            self.cut_off(g, p);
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
                    if msg.author != self.peer_id() {
                        self.notices.push(ChatNotice {
                            group: self.group_label(g),
                            channel: self
                                .channel_order(g)
                                .iter()
                                .find(|(c, _)| *c == ch)
                                .map(|(_, n)| n.clone())
                                .unwrap_or_default(),
                            is_file: matches!(msg.body.content, Content::File { .. }),
                            group_no: self
                                .groups
                                .keys()
                                .position(|k| *k == g)
                                .map_or(0, |i| i + 1),
                            channel_no: self
                                .channel_order(g)
                                .iter()
                                .position(|(c, _)| *c == ch)
                                .map_or(0, |i| i + 1),
                            author: self.name_of(&msg.author),
                            preview: match &msg.body.content {
                                Content::Text(t) => t.clone(),
                                Content::File { name, .. } => name.clone(),
                            },
                            in_view: self.current == Some(g) && self.chan(g) == ch,
                        });
                    }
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
                    let (edits, deleted) = log.changes_for(&have, &self.identity.peer_id());
                    for chunk in missing.chunks(SYNC_CHUNK) {
                        self.send_payload(
                            g,
                            &GroupPayload::SyncResponse {
                                messages: chunk.to_vec(),
                            },
                            Some(sender),
                        )?;
                    }
                    for (id, text) in edits {
                        let edit = Signal::EditMessage { id: id.0, text };
                        self.send_signal(g, &edit, Some(sender))?;
                    }
                    for id in deleted {
                        self.send_signal(g, &Signal::DeleteMessage { id: id.0 }, Some(sender))?;
                    }
                }
            }
            GroupPayload::Proposal(p) => {
                if p.author == sender && p.body.group == g {
                    let st = self.groups.get_mut(&g).ok_or("unknown group")?;
                    if !st.proposals.iter().any(|x| x.body.id == p.body.id) {
                        st.proposals.push(p);
                    }
                    out.extend(self.evaluate(g)?);
                }
            }
            // From the vote system before 1.1: nothing counts votes now.
            GroupPayload::Vote(_) => {}
            GroupPayload::Signal(bytes) => {
                // One sent just before they were removed can come after it.
                if !self.roster(g).contains(&sender) {
                    return Ok(out);
                }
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
                let Some(slot) = self.media.share_slot(id) else {
                    return Ok(vec![]);
                };
                self.share_off(Some(slot));
                vec![format!("Sharing stopped: {reason}.")]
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

    /// Says that we are in the call, and since when.
    fn say_in_voice(&mut self, g: GroupId, to: Option<PeerId>) -> AppResult<()> {
        self.send_signal(g, &Signal::Voice { on: true }, to)?;
        if let Some(since) = self.voice_since.get(&(g, self.peer_id())) {
            let secs = since.elapsed().as_secs();
            self.send_signal(g, &Signal::VoiceSince { secs }, to)?;
        }
        Ok(())
    }

    fn sync_voice_targets(&mut self, g: GroupId) {
        let me = self.peer_id();
        let here = self.voice.get(&g).cloned().unwrap_or_default();
        self.voice_since
            .retain(|(vg, p), _| *vg != g || here.contains(p));
        for p in &here {
            self.voice_since
                .entry((g, *p))
                .or_insert_with(std::time::Instant::now);
        }
        let peers: Vec<PeerId> = self
            .voice
            .get(&g)
            .map(|v| v.iter().filter(|p| **p != me).copied().collect())
            .unwrap_or_default();
        if self.media.call_group() == Some(g) {
            let members = self.roster(g);
            self.media.shared.lan.sync(g, me, &members, &peers);
        }
        let mut by_age = peers;
        by_age.sort_by_key(|p| self.voice_since[&(g, *p)]);
        self.media.set_voice_peers(g, by_age);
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
        // Said first: opening the sound devices can take a while.
        self.send_signal(g, &Signal::Voice { on: true }, None)?;
        if let Err(e) = self.media.join_call(g) {
            self.voice.entry(g).or_default().remove(&me);
            let _ = self.send_signal(g, &Signal::Voice { on: false }, None);
            return Err(format!("can't start voice: {e}").into());
        }
        self.sync_voice_targets(g);
        self.media.shared.chime(true);
        self.voice_bye = self.voice_bye.filter(|(left, _)| *left != g);
        self.voice_beat = std::time::Instant::now();
        Ok(vec![format!(
            "Joined voice in \"{}\".",
            self.group_label(g)
        )])
    }

    fn voice_off(&mut self) -> Vec<String> {
        let Some(g) = self.media.call_group() else {
            return vec![];
        };
        // Said first: closing streams and sound devices can take a while.
        let _ = self.send_signal(g, &Signal::Voice { on: false }, None);
        // Streams are for people in the call: leaving ends mine and what I watch.
        self.share_off(None);
        let _ = self.unwatch("");
        self.media.leave_call();
        self.media.shared.lan.leave();
        let me = self.peer_id();
        if let Some(v) = self.voice.get_mut(&g) {
            v.remove(&me);
        }
        self.voice_bye = Some((g, VOICE_BYES));
        vec!["Left voice.".into()]
    }

    /// `/share [sound] [screen <id> | window <id> | camera [<n>]]`: one more stream,
    /// of the main screen when no source is given. Always 1080p 30 fps at
    /// most, and only for people in the call. `sound`: without the picture.
    fn share_on(&mut self, arg: &str) -> AppResult<Vec<String>> {
        let g = self.current()?;
        let (only_sound, arg) = match arg.trim_start().strip_prefix("sound") {
            Some(rest) if rest.is_empty() || rest.starts_with(' ') => (true, rest),
            _ => (false, arg),
        };
        let source = share_source(arg);
        let camera = matches!(source, Ok(Source::Camera(_)));
        if self.media.call_group() != Some(g) {
            let what = if camera { "camera" } else { "screen" };
            return Err(format!("Join the voice call to share your {what}").into());
        }
        let q = Quality::FULL_HD_30;
        let source = source?;
        if only_sound && camera {
            return Err("a camera has no sound to share".into());
        }
        if camera && zc_video::cameras().is_empty() {
            return Err("no camera found".into());
        }
        let (slot, no_sound) = self
            .media
            .start_share(g, source, (!only_sound).then_some(q))
            .map_err(|e| format!("can't share: {e}"))?;
        self.announce_streams(g, None)?;
        let what = self
            .media
            .shares()
            .into_iter()
            .find(|s| s.slot == slot)
            .map(|s| s.name)
            .unwrap_or_default();
        if only_sound {
            return Ok(vec![format!(
                "Sharing the sound of {what}. People in the call can listen."
            )]);
        }
        let mut lines = vec![format!(
            "Sharing {what} at {}. People in the call can watch.",
            q.label()
        )];
        if let Some(e) = no_sound {
            lines.push(format!("Sharing without sound: {e}"));
        }
        Ok(lines)
    }

    /// `/unshare [<n>]`: one stream (counted from 0), or all of them.
    fn share_off_cmd(&mut self, arg: &str) -> AppResult<Vec<String>> {
        let only = match arg.trim() {
            "" => None,
            n => Some(n.parse().map_err(|_| "usage: /unshare [<number>]")?),
        };
        Ok(self.share_off(only))
    }

    fn share_off(&mut self, only: Option<u8>) -> Vec<String> {
        let Some(g) = self.media.sharing() else {
            return vec![];
        };
        self.media.stop_share(only);
        let _ = self.announce_streams(g, None);
        if self.media.sharing().is_some() {
            vec!["Stopped that stream.".into()]
        } else {
            vec!["Stopped sharing.".into()]
        }
    }

    /// Tells the group (or one member) everything we stream now, how many
    /// watch, and since when. Versions before 1.2.6 only know one stream per
    /// person, so the first is announced their way too.
    fn announce_streams(&mut self, g: GroupId, to: Option<PeerId>) -> AppResult<()> {
        let shares = self.media.shares();
        let first = shares.iter().find(|s| s.slot == 0);
        let screen = Signal::Screen {
            quality: first.map(|s| s.quality.clone()),
            private: true,
            viewers: first.map_or(0, |s| s.viewers as u32),
        };
        let since = first.map(|s| s.since.elapsed().as_secs());
        self.send_signal(g, &screen, to)?;
        if let Some(secs) = since {
            self.send_signal(g, &Signal::ScreenSince { secs }, to)?;
        }
        let live = shares
            .into_iter()
            .map(|s| LiveInfo {
                slot: s.slot,
                name: s.name,
                quality: s.quality,
                viewers: s.viewers as u32,
                secs: s.since.elapsed().as_secs(),
            })
            .collect();
        self.send_signal(g, &Signal::Streams { live }, to)
    }

    /// Asks a streamer to start or stop sending us one of their streams.
    fn send_watch(&mut self, g: GroupId, id: StreamId, on: bool) -> AppResult<()> {
        let signal = match id.slot {
            0 => Signal::Watch { on },
            slot => Signal::WatchStream { slot, on },
        };
        self.send_signal(g, &signal, Some(id.peer))
    }

    /// Someone starts or stops watching one of our streams.
    fn viewer(&mut self, g: GroupId, sender: PeerId, slot: u8, on: bool) -> AppResult<Vec<String>> {
        let mut out = vec![];
        let mine = self.media.sharing() == Some(g);
        let in_call = self.voice.get(&g).is_some_and(|v| v.contains(&sender));
        if on && mine && !in_call {
            self.send_signal(g, &Signal::WatchRefused, Some(sender))?;
        } else if on {
            let what = self.media.shares().into_iter().find(|s| s.slot == slot);
            if let Some(what) = what.filter(|_| mine) {
                self.media.add_viewer(g, sender, slot);
                out.push(format!(
                    "{} is watching {}.",
                    self.name_of(&sender),
                    what.name
                ));
                self.announce_streams(g, None)?;
            }
        } else if self.media.remove_viewer(sender, Some(slot)) {
            self.announce_streams(g, None)?;
        }
        Ok(out)
    }

    /// `peer` no longer sends this stream; whether we were watching it.
    fn stream_ended(&mut self, g: GroupId, id: StreamId) -> bool {
        if let Some(theirs) = self.screens.get_mut(&g).and_then(|s| s.get_mut(&id.peer)) {
            theirs.remove(&id.slot);
        }
        self.media.watching_all().contains(&(g, id)) && self.media.stop_watch_of(id)
    }

    fn watch(&mut self, arg: &str) -> AppResult<Vec<String>> {
        let g = self.current()?;
        let id: StreamId = arg
            .trim()
            .parse()
            .map_err(|_| "usage: /watch <member id>[/<stream>]")?;
        if self.media.call_group() != Some(g) {
            return Err("Join the voice call to watch streams".into());
        }
        if self.live(g, id).is_none() {
            return Err("that member is not sharing that".into());
        }
        if self.media.watching_all().contains(&(g, id)) {
            return Ok(vec![]);
        }
        self.media.watch(g, id)?;
        self.send_watch(g, id, true)?;
        Ok(vec![format!("Watching {}.", self.stream_title(g, id))])
    }

    /// `/unwatch [<member id>[/<stream>]]`: one stream, or all of them.
    fn unwatch(&mut self, arg: &str) -> AppResult<Vec<String>> {
        let only: Option<StreamId> = match arg.trim() {
            "" => None,
            id => Some(id.parse().map_err(|_| "usage: /unwatch [<member id>]")?),
        };
        for (g, id) in self.media.watching_all() {
            if only.is_some_and(|o| o != id) {
                continue;
            }
            self.media.stop_watch_of(id);
            if self.groups.contains_key(&g) {
                self.send_watch(g, id, false)?;
            }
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
        if !matches!(
            ext.as_str(),
            "bmp" | "gif" | "jpg" | "jpeg" | "png" | "tif" | "tiff"
        ) {
            return Err("I can show BMP, GIF, JPEG, PNG and TIFF pictures.".into());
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
        self.play_audio_preview(title.clone(), ext, data, 0)?;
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
            self.play_audio_preview(name.clone(), ext, data.clone(), 0)?;
        }
        Ok((name, data))
    }

    fn play_audio_preview(
        &mut self,
        title: String,
        ext: String,
        data: Vec<u8>,
        start_ms: u64,
    ) -> AppResult<()> {
        self.media.play_local_preview(
            zc_radio::Fetched {
                title,
                data,
                ext: Some(ext),
            },
            start_ms,
        )
    }

    /// Restarts the sound of a file in the vault from `start_ms`, held
    /// paused or playing, for the player's time bar. Files without sound
    /// the previews can play are left alone.
    pub fn seek_preview(&mut self, id: &str, start_ms: u64, paused: bool) -> AppResult<()> {
        let id = parse_file_id(id)?;
        let (title, data) = self.vault.get(id)?;
        let ext = Path::new(&title)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let has_sound = matches!(
            ext.as_str(),
            "mp3" | "ogg" | "oga" | "flac" | "wav" | "m4a" | "aac" | "mp4" | "mov" | "m4v"
        );
        if !has_sound {
            return Ok(());
        }
        self.play_audio_preview(title, ext, data, start_ms)?;
        self.media.set_local_preview_paused(paused);
        Ok(())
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
        self.media.stop_watch_peer(g, p);
        if self.media.remove_viewer(p, None) {
            let _ = self.announce_streams(g, None);
        }
        if self.radio.get(&g).is_some_and(|r| r.dj == p) {
            self.radio.remove(&g);
            self.media.set_dj(g, None);
        }
    }

    fn on_signal(&mut self, g: GroupId, sender: PeerId, sig: Signal) -> AppResult<Vec<String>> {
        let me = self.peer_id();
        let mut out = vec![];
        // Anything but a goodbye shows they are back.
        if !matches!(sig, Signal::Offline) {
            self.departed.remove(&sender);
        }
        match sig {
            Signal::Offline => {
                if sender != me {
                    self.departed.insert(sender);
                    self.listening.remove(&sender);
                    // Closing the app ends their call too; the others hear it.
                    let in_call = self.voice.get(&g).is_some_and(|v| v.contains(&sender));
                    if in_call {
                        self.forget_activity(g, sender);
                        if self.media.call_group() == Some(g) {
                            self.media.shared.chime(false);
                        }
                        out.push(format!("{} left voice.", self.name_of(&sender)));
                    }
                }
            }
            Signal::Presence { listening } => {
                if sender != me {
                    if listening {
                        self.listening.insert(sender);
                    } else {
                        self.listening.remove(&sender);
                    }
                }
            }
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
            Signal::EditMessage { id, text } => {
                // Only the author may: judged by who sent it, not by what
                // the message claims.
                if let Some(ch) = self.channel_of_message(g, &MessageId(id))
                    && self.log_mut(g, ch).edit(MessageId(id), &sender, text)
                {
                    self.extras_dirty = true;
                }
            }
            Signal::DeleteMessage { id } => {
                if let Some(ch) = self.channel_of_message(g, &MessageId(id))
                    && self.log_mut(g, ch).delete(MessageId(id), &sender)
                {
                    self.extras_dirty = true;
                }
            }
            Signal::Picture { image } => {
                if sender != me {
                    if image.is_empty() {
                        self.extras_dirty |= self.pictures.remove(&sender).is_some();
                    } else if let Ok(img) = crate::picture::from_peer(&image) {
                        self.pictures.insert(sender, Arc::new(img));
                        self.extras_dirty = true;
                    }
                }
            }
            Signal::ScreenSince { secs } => {
                let theirs = self.screens.get_mut(&g).and_then(|s| s.get_mut(&sender));
                if let Some(l) = theirs.and_then(|t| t.get_mut(&0)) {
                    l.started(secs_ago(secs));
                }
            }
            Signal::VoiceSince { secs } => {
                let at = secs_ago(secs);
                // Each telling is a little off: the first stands unless it
                // was plainly wrong, so nobody changes seats for nothing.
                if let Some(since) = self.voice_since.get_mut(&(g, sender))
                    && at.max(*since) - at.min(*since) > std::time::Duration::from_secs(5)
                {
                    *since = at;
                    self.sync_voice_targets(g);
                }
            }
            Signal::Voice { on } => {
                let set = self.voice.entry(g).or_default();
                let changed = if on {
                    set.insert(sender)
                } else {
                    set.remove(&sender)
                };
                self.sync_voice_targets(g);
                // Left the call: a private stream stops for them too.
                if !on && self.media.sharing() == Some(g) && self.media.remove_viewer(sender, None)
                {
                    self.announce_streams(g, None)?;
                    self.send_signal(g, &Signal::WatchRefused, Some(sender))?;
                }
                if changed {
                    let what = if on { "joined" } else { "left" };
                    out.push(format!("{} {what} voice.", self.name_of(&sender)));
                    if self.media.call_group() == Some(g) && sender != me {
                        self.media.shared.chime(on);
                    }
                    // A newcomer learns that we are here too.
                    if on && self.media.call_group() == Some(g) {
                        self.say_in_voice(g, Some(sender))?;
                    }
                }
            }
            Signal::Screen {
                quality, viewers, ..
            } => match quality {
                // Their first stream; `Streams` says the rest, if they can.
                Some(quality) => {
                    let who = self.name_of(&sender);
                    let theirs = self
                        .screens
                        .entry(g)
                        .or_default()
                        .entry(sender)
                        .or_default();
                    if let Some(l) = theirs.get_mut(&0) {
                        l.quality = quality;
                        l.viewers = viewers as usize;
                    } else {
                        let live = Live {
                            name: None,
                            quality,
                            viewers: viewers as usize,
                            // Until they say when it started.
                            since: std::time::Instant::now(),
                        };
                        theirs.insert(0, live);
                        out.push(format!("{who} is sharing their screen."));
                    }
                }
                None => {
                    let title = self.stream_title(g, sender.into());
                    if self.stream_ended(g, sender.into()) {
                        out.push(format!("{title} stopped sharing."));
                    }
                }
            },
            Signal::Streams { live } => {
                let old: Vec<u8> = self
                    .screens
                    .get(&g)
                    .and_then(|s| s.get(&sender))
                    .map(|t| t.keys().copied().collect())
                    .unwrap_or_default();
                let mut live: BTreeMap<u8, Live> = live
                    .into_iter()
                    .filter(|l| usize::from(l.slot) < crate::media::MAX_SHARES)
                    .map(|l| {
                        let view = Live {
                            name: clean_stream_name(&l.name),
                            quality: l.quality,
                            viewers: l.viewers as usize,
                            since: secs_ago(l.secs),
                        };
                        (l.slot, view)
                    })
                    .collect();
                for slot in &old {
                    let id = StreamId {
                        peer: sender,
                        slot: *slot,
                    };
                    if !live.contains_key(slot) {
                        let title = self.stream_title(g, id);
                        if self.stream_ended(g, id) {
                            out.push(format!("{title} stopped."));
                        }
                    }
                }
                for (slot, l) in &live {
                    if !old.contains(slot) {
                        let what = l.name.as_deref().unwrap_or("something");
                        out.push(format!("{} is sharing {what}.", self.name_of(&sender)));
                    }
                }
                let known = self.screens.entry(g).or_default();
                for (slot, l) in known.remove(&sender).into_iter().flatten() {
                    if let Some(new) = live.get_mut(&slot) {
                        let at = std::mem::replace(&mut new.since, l.since);
                        new.started(at);
                    }
                }
                known.insert(sender, live);
            }
            Signal::Leave => out.extend(self.member_left(g, sender)?),
            Signal::WatchRefused => {
                if self.media.stop_watch_peer(g, sender) {
                    out.push(format!(
                        "{}'s stream is only for people in the call.",
                        self.name_of(&sender)
                    ));
                }
            }
            Signal::Watch { on } => out.extend(self.viewer(g, sender, 0, on)?),
            Signal::WatchStream { slot, on } => out.extend(self.viewer(g, sender, slot, on)?),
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
  /create <name>      create a group (names are up to 10 characters)
  /renamegroup <name> rename the current group (admins)
  /groups, /use <n>   list groups, switch group
  /invite             make an invite code (admins)
  /join <code>        join a group with an invite code or ticket
  /refresh            ask everyone for the latest messages and state now
  /kick <id>          remove a member from the current group (admins)
  /leavegroup         leave the current group (just you)
  /deletegroup        delete the current group for everyone (its creator only)
  /members            list members of the current group
  /history            show the current group's messages
  /file <path>        share a file (stored in your encrypted vault)
  /download <id>      fetch a shared file; /save <id> writes it to Downloads
  /name <name>        set the name others see
  /voice [off]        join (or leave) voice in the current group
  /share [sound] [screen <id> | window <id> | camera [<n>]]
                      share one more thing with the call (up to 3 at once)
  /unshare [<n>]      stop one of your streams (counted from 0), or all
  /watch <member id>[/<n>]              watch a member's stream (up to 4 at once)
  /unwatch [<member id>[/<n>]]          stop one stream, or all of them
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

/// What `/share`'s arguments ask for.
fn share_source(arg: &str) -> Result<Source, &'static str> {
    let usage = "usage: /share [sound] [screen <id> | window <id> | camera [<n>]]";
    let mut source = Source::MainScreen;
    let mut words = arg.split_whitespace().peekable();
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
            "camera" => {
                let n = words.next_if(|v| v.parse::<u32>().is_ok());
                source = Source::Camera(n.and_then(|v| v.parse().ok()).unwrap_or(0));
            }
            // Old words: every stream is for the call only now.
            "private" | "open" => {}
            _ => return Err(usage),
        }
    }
    Ok(source)
}

#[cfg(test)]
mod share_tests {
    use super::*;

    #[test]
    fn camera_argument() {
        assert_eq!(share_source("camera"), Ok(Source::Camera(0)));
        assert_eq!(share_source("private camera 1"), Ok(Source::Camera(1)));
        assert_eq!(share_source("camera private"), Ok(Source::Camera(0)));
        assert!(share_source("camera x").is_err());
    }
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
