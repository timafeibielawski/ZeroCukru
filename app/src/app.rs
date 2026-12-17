//! Application logic, independent of the UI: groups, invites by vote,
//! encrypted chat with offline catch-up, and the file vault.
//!
//! The terminal front end in `main.rs` feeds it commands and network events
//! and prints the lines it returns.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use zc_chat::{ChannelLog, Content, DEFAULT_RETENTION_SECS, GroupPayload, Message};
use zc_core::crypto::SymmetricKey;
use zc_core::governance::{self, Action, Outcome, Proposal, Vote};
use zc_core::{GroupId, Identity, Incoming, MlsClient, PeerId, crypto, invite};
use zc_files::Vault;
use zc_net::{Config, Event, Node};

use crate::AppResult;
use crate::store::{self, Unlocked};

const STATE_FILE: &str = "state.zc";
const INVITE_VALID_SECS: u64 = 7 * 24 * 3600;
const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
/// Messages per sync response, to stay well under the network message limit.
const SYNC_CHUNK: usize = 100;
const MAX_PENDING: usize = 256;
const MAX_RETRIES: u8 = 5;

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
}

#[derive(Serialize, Deserialize)]
struct Saved {
    mls: Vec<u8>,
    groups: BTreeMap<GroupId, GroupState>,
}

pub struct App {
    identity: Identity,
    key: SymmetricKey,
    dir: PathBuf,
    mls: MlsClient,
    node: Node,
    vault: Vault,
    groups: BTreeMap<GroupId, GroupState>,
    logs: HashMap<GroupId, ChannelLog>,
    current: Option<GroupId>,
    /// Messages that arrived before the commit they depend on.
    pending: Vec<(PeerId, Vec<u8>, u8)>,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// M1 has one channel per group, sharing the group's id.
fn channel_of(g: GroupId) -> [u8; 16] {
    g.0
}

fn short(p: &PeerId) -> String {
    p.short()
}

fn describe(action: &Action) -> String {
    match action {
        Action::Invite { .. } => "invite a new member".into(),
        Action::Kick { peer } => format!("remove {}", short(peer)),
        Action::CreateChannel { name } => format!("create channel #{name}"),
        Action::DeleteChannel { .. } => "delete a channel".into(),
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
        net: Config,
    ) -> AppResult<(App, tokio::sync::mpsc::Receiver<Event>)> {
        let Unlocked {
            identity,
            storage_key: key,
        } = unlocked;
        let (mls, groups) = match std::fs::read(dir.join(STATE_FILE)) {
            Ok(sealed) => {
                let saved: Saved =
                    postcard::from_bytes(&crypto::open(&key, b"zc-app-state", &sealed)?)?;
                (MlsClient::load(&identity, &key, &saved.mls)?, saved.groups)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                (MlsClient::new(&identity)?, BTreeMap::new())
            }
            Err(e) => return Err(e.into()),
        };
        let vault = Vault::open(dir.join("vault"), &key)?;
        let (node, events) = Node::spawn(&identity.secret(), net).await?;
        let mut logs = HashMap::new();
        for (g, st) in &groups {
            let mut log = ChannelLog::new(channel_of(*g));
            for m in &st.messages {
                let _ = log.insert(m.clone(), now());
            }
            log.prune(now(), DEFAULT_RETENTION_SECS);
            logs.insert(*g, log);
        }
        let mut app = App {
            identity,
            key,
            dir: dir.to_path_buf(),
            mls,
            node,
            vault,
            current: groups.keys().next().copied(),
            groups,
            logs,
            pending: Vec::new(),
        };
        app.refresh_allowlist();
        Ok((app, events))
    }

    pub fn peer_id(&self) -> PeerId {
        self.identity.peer_id()
    }

    pub async fn shutdown(&self) {
        self.node.shutdown().await;
    }

    fn save(&mut self) -> AppResult<()> {
        for (g, st) in self.groups.iter_mut() {
            if let Some(log) = self.logs.get(g) {
                st.messages = log.messages().cloned().collect();
            }
        }
        let saved = Saved {
            mls: self.mls.save(&self.key)?,
            groups: std::mem::take(&mut self.groups),
        };
        let bytes = postcard::to_allocvec(&saved);
        self.groups = saved.groups;
        let sealed = crypto::seal(&self.key, b"zc-app-state", &zeroize::Zeroizing::new(bytes?))?;
        store::write_atomic(&self.dir.join(STATE_FILE), &sealed)?;
        Ok(())
    }

    pub fn export_backup(&self, path: &Path, passphrase: &str) -> AppResult<()> {
        store::write_atomic(path, &self.identity.export_backup(passphrase)?)?;
        Ok(())
    }

    /// Only members of our groups may connect (DESIGN §3).
    fn refresh_allowlist(&mut self) {
        let me = self.peer_id();
        let mut everyone = BTreeSet::new();
        for g in self.groups.keys() {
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
            .and_then(|st| st.addrs.get(&to).cloned());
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

    /// Ask every member for commits and messages we missed while offline.
    pub fn startup_sync(&mut self) -> AppResult<()> {
        let groups: Vec<_> = self.groups.keys().copied().collect();
        for g in groups {
            let epoch = self.mls.epoch(g)?;
            self.broadcast_wire(g, &Wire::CatchUp { group: g, epoch }, None);
            let since = now().saturating_sub(DEFAULT_RETENTION_SECS);
            let req = self.logs[&g].sync_request(since);
            self.send_payload(g, &req, None)?;
        }
        Ok(())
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
            short(&m.author)
        };
        match &m.body.content {
            Content::Text(t) => format!("[{}] <{who}> {t}", self.group_label(g)),
            Content::File { name, size, .. } => format!(
                "[{}] <{who}> shared file \"{name}\" ({size} bytes) — downloading arrives in milestone 3",
                self.group_label(g)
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
            "create" => self.create_group(rest)?,
            "groups" => self.list_groups(),
            "use" => self.use_group(rest)?,
            "members" => self.list_members()?,
            "history" => self.history()?,
            "invite" => self.propose_invite()?,
            "proposals" => self.list_proposals()?,
            "vote" => self.cast_vote(rest)?,
            "join" => self.join(rest).await?,
            "file" => self.share_file(rest)?,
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
            ..Default::default()
        };
        self.groups.insert(g, st);
        self.logs.insert(g, ChannelLog::new(channel_of(g)));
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
        Ok(self.logs[&g]
            .messages()
            .map(|m| self.render(g, m))
            .collect())
    }

    fn say(&mut self, text: &str) -> AppResult<Vec<String>> {
        self.post(Content::Text(text.into()))
    }

    fn post(&mut self, content: Content) -> AppResult<Vec<String>> {
        let g = self.current()?;
        let log = self.logs.get_mut(&g).ok_or("group has no log")?;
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
        let id = self.vault.put(&name, &std::fs::read(path)?)?;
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

    fn open_proposals(&self, g: GroupId) -> Vec<&Proposal> {
        let st = &self.groups[&g];
        st.proposals
            .iter()
            .filter(|p| !st.decided.contains(&p.body.id))
            .collect()
    }

    fn active_members(&self, g: GroupId) -> BTreeSet<PeerId> {
        let st = &self.groups[&g];
        let members = self.mls.members(g).unwrap_or_default();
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
                let state = match governance::tally(p, &st.votes, &active, now()) {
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
        let st = self.groups.get_mut(&g).ok_or("unknown group")?;
        let open: Vec<Proposal> = st
            .proposals
            .iter()
            .filter(|p| !st.decided.contains(&p.body.id))
            .cloned()
            .collect();
        for p in open {
            let outcome = governance::tally(&p, &st.votes, &active, now());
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
                ref other => out.push(format!(
                    "Vote passed: {} (takes effect in a later milestone)",
                    describe(other)
                )),
            }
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
        let (welcome, name, joined, mut addrs) = match postcard::from_bytes(&reply)? {
            JoinResponse::Accepted {
                welcome,
                name,
                joined,
                addrs,
            } => (welcome, name, joined, addrs),
            JoinResponse::Refused(why) => return Err(format!("join refused: {why}").into()),
        };
        let g = self.mls.join(&welcome)?;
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
                ..Default::default()
            },
        );
        self.logs.insert(g, ChannelLog::new(channel_of(g)));
        self.current = Some(g);
        self.refresh_allowlist();
        let req = self.logs[&g].sync_request(0);
        self.send_payload(g, &req, None)?;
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
            Event::Message { from, data } => match postcard::from_bytes(&data) {
                Ok(Wire::Mls(bytes)) => self.process_mls(from, bytes, 0),
                Ok(Wire::MlsBatch(list)) => list
                    .into_iter()
                    .flat_map(|b| self.process_mls(from, b, 0))
                    .collect(),
                Ok(Wire::CatchUp { group, epoch }) => {
                    self.catch_up(from, group, epoch);
                    vec![]
                }
                Err(_) => vec![],
            },
        };
        self.save()?;
        Ok(out)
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
        st.addrs.insert(from, req.addr);
        st.commits.push((epoch, commit.clone()));
        let mut addrs = st.addrs.clone();
        addrs.insert(me, my_addr);
        let resp = JoinResponse::Accepted {
            welcome,
            name: st.name.clone(),
            joined: st.joined.clone(),
            addrs,
        };
        self.refresh_allowlist();
        self.broadcast_wire(g, &Wire::Mls(commit), Some(from));
        Ok(resp)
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
                let name = self.group_label(g);
                self.groups.remove(&g);
                self.logs.remove(&g);
                if self.current == Some(g) {
                    self.current = self.groups.keys().next().copied();
                }
                self.refresh_allowlist();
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
                if self
                    .logs
                    .get_mut(&g)
                    .ok_or("no log")?
                    .insert(msg.clone(), now())?
                {
                    out.push(self.render(g, &msg));
                }
            }
            GroupPayload::SyncResponse { messages } => {
                for msg in messages {
                    if members.contains(&msg.author)
                        && self
                            .logs
                            .get_mut(&g)
                            .ok_or("no log")?
                            .insert(msg.clone(), now())?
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
                if channel == channel_of(g) {
                    let visible_from = self.groups[&g]
                        .joined
                        .get(&sender)
                        .copied()
                        .unwrap_or(u64::MAX);
                    let missing = self.logs[&g].missing_for(since_unix, &have, visible_from);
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
  /members            list members of the current group
  /history            show the current group's messages
  /file <path>        share a file (stored in your encrypted vault)
  /backup <path>      write a passphrase-protected identity backup
  /whoami             show your peer id
  /quit               exit";
