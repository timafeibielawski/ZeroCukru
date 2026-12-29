//! Channel logs, offline sync, retention and history sharing.
//! See docs/DESIGN.md §5.2–6.
//!
//! Every chat message is signed by its author, so it can be relayed by any
//! member (to someone who was offline) and still be verified.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use zc_core::governance::{Proposal, Vote};
use zc_core::{Identity, PeerId, Signed};
use zc_files::FileId;

const DOMAIN: &str = "zc-chat-v1";
pub const MAX_TEXT_CHARS: usize = 4000;
pub const MAX_FILE_NAME: usize = 255;
/// Default retention (DESIGN §5.3).
pub const DEFAULT_RETENTION_SECS: u64 = 90 * 24 * 3600;
/// Messages dated this far in the future are refused; protects ordering and retention.
const MAX_CLOCK_SKEW_SECS: u64 = 10 * 60;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Core(#[from] zc_core::Error),
    #[error("message too large")]
    TooLarge,
    #[error("message timestamp is in the future")]
    FromTheFuture,
    #[error("message belongs to another channel")]
    WrongChannel,
}

pub type Result<T> = std::result::Result<T, Error>;

pub type ChannelId = [u8; 16];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Content {
    Text(String),
    File { id: FileId, name: String, size: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageBody {
    pub channel: ChannelId,
    /// Orders messages consistently even when PC clocks disagree: past
    /// everything the author had seen, and since 1.3.3 no less than the time.
    /// Before that it was a plain count, and a new member, who gets no older
    /// messages, began at 1: far above everything on the others' screens.
    pub lamport: u64,
    pub sent_unix: u64,
    pub content: Content,
}

pub type Message = Signed<MessageBody>;

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub struct MessageId(pub [u8; 32]);

pub fn message_id(msg: &Message) -> Result<MessageId> {
    Ok(MessageId(*blake3::hash(&msg.to_bytes()?).as_bytes()))
}

/// Everything sent inside a group's MLS application messages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GroupPayload {
    Chat(Message),
    Proposal(Proposal),
    Vote(Vote),
    /// "I have these messages since `since_unix`; send me the rest."
    SyncRequest {
        channel: ChannelId,
        since_unix: u64,
        have: Vec<MessageId>,
    },
    SyncResponse {
        messages: Vec<Message>,
    },
    /// Front-end signalling (voice presence, screen shares, the radio queue,
    /// display names); opaque to this crate.
    Signal(Vec<u8>),
}

impl GroupPayload {
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        postcard::to_allocvec(self).map_err(|_| zc_core::Error::Format.into())
    }
    pub fn from_bytes(b: &[u8]) -> Result<Self> {
        postcard::from_bytes(b).map_err(|_| zc_core::Error::Format.into())
    }
}

/// Where a message goes among the others. The time puts right the ones from
/// versions that only counted.
fn place(body: &MessageBody) -> u64 {
    body.lamport.max(body.sent_unix)
}

/// One channel's message history.
#[derive(Default)]
pub struct ChannelLog {
    channel: ChannelId,
    messages: HashMap<MessageId, Message>,
    /// Display order: ([`place`], author, id) is the same on every peer.
    order: BTreeSet<(u64, PeerId, MessageId)>,
    lamport: u64,
    /// Texts their authors replaced. The signed message stays as it was.
    edits: HashMap<MessageId, String>,
    /// Messages their authors deleted; kept so a sync cannot bring them back.
    deleted: HashSet<MessageId>,
}

impl ChannelLog {
    pub fn new(channel: ChannelId) -> Self {
        Self {
            channel,
            ..Default::default()
        }
    }

    pub fn channel(&self) -> ChannelId {
        self.channel
    }

    /// Creates, signs and stores a new message from us.
    pub fn compose(&mut self, identity: &Identity, content: Content, now: u64) -> Result<Message> {
        let body = MessageBody {
            channel: self.channel,
            lamport: self.lamport.saturating_add(1).max(now),
            sent_unix: now,
            content,
        };
        let msg = Signed::sign(identity, DOMAIN, body)?;
        self.insert(msg.clone(), now)?;
        Ok(msg)
    }

    /// Verifies and stores a message. Returns false if we already had it.
    /// The caller must check the author is a group member.
    pub fn insert(&mut self, msg: Message, now: u64) -> Result<bool> {
        let body = msg.verify(DOMAIN)?;
        if body.channel != self.channel {
            return Err(Error::WrongChannel);
        }
        match &body.content {
            Content::Text(t) if t.chars().count() > MAX_TEXT_CHARS => return Err(Error::TooLarge),
            Content::File { name, .. } if name.len() > MAX_FILE_NAME => {
                return Err(Error::TooLarge);
            }
            _ => {}
        }
        if body.sent_unix > now + MAX_CLOCK_SKEW_SECS {
            return Err(Error::FromTheFuture);
        }
        let id = message_id(&msg)?;
        if self.messages.contains_key(&id) || self.deleted.contains(&id) {
            return Ok(false);
        }
        let at = place(body);
        self.lamport = self.lamport.max(at);
        self.order.insert((at, msg.author, id));
        self.messages.insert(id, msg);
        Ok(true)
    }

    /// Messages in display order, with their ids.
    pub fn entries(&self) -> impl Iterator<Item = (MessageId, &Message)> {
        self.order
            .iter()
            .map(|(_, _, id)| (*id, &self.messages[id]))
    }

    pub fn get(&self, id: &MessageId) -> Option<&Message> {
        self.messages.get(id)
    }

    /// Replaces the shown text of a text message, if `author` wrote it.
    /// Returns whether it was applied.
    pub fn edit(&mut self, id: MessageId, author: &PeerId, text: String) -> bool {
        let ok = self.messages.get(&id).is_some_and(|m| {
            m.author == *author
                && matches!(m.body.content, Content::Text(_))
                && !text.is_empty()
                && text.chars().count() <= MAX_TEXT_CHARS
        });
        if ok {
            self.edits.insert(id, text);
        }
        ok
    }

    /// Removes a message, if `author` wrote it, and remembers it is gone.
    pub fn delete(&mut self, id: MessageId, author: &PeerId) -> bool {
        let Some(m) = self.messages.get(&id) else {
            return false;
        };
        if m.author != *author {
            return false;
        }
        self.order.remove(&(place(&m.body), m.author, id));
        self.messages.remove(&id);
        self.edits.remove(&id);
        self.deleted.insert(id);
        true
    }

    /// The edited text of a message, if it was edited.
    pub fn edited(&self, id: &MessageId) -> Option<&str> {
        self.edits.get(id).map(String::as_str)
    }

    /// What must be kept besides the messages: edits and deletions.
    pub fn annotations(&self) -> (Vec<(MessageId, String)>, Vec<MessageId>) {
        (
            self.edits.iter().map(|(i, t)| (*i, t.clone())).collect(),
            self.deleted.iter().copied().collect(),
        )
    }

    /// Puts back what [`annotations`](Self::annotations) gave.
    pub fn restore(&mut self, edits: Vec<(MessageId, String)>, deleted: Vec<MessageId>) {
        for id in deleted {
            if let Some(m) = self.messages.remove(&id) {
                self.order.remove(&(place(&m.body), m.author, id));
            }
            self.deleted.insert(id);
        }
        for (id, text) in edits {
            if self.messages.contains_key(&id) && text.chars().count() <= MAX_TEXT_CHARS {
                self.edits.insert(id, text);
            }
        }
    }

    /// Messages in display order.
    pub fn messages(&self) -> impl Iterator<Item = &Message> {
        self.order.iter().map(|(_, _, id)| &self.messages[id])
    }

    pub fn len(&self) -> usize {
        self.messages.len()
    }

    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }

    pub fn sync_request(&self, since_unix: u64) -> GroupPayload {
        let have = self
            .messages
            .iter()
            .filter(|(_, m)| m.body.sent_unix >= since_unix)
            .map(|(id, _)| *id)
            .collect();
        GroupPayload::SyncRequest {
            channel: self.channel,
            since_unix,
            have,
        }
    }

    /// Messages the requester is missing. `visible_from_unix` enforces the
    /// history rule (DESIGN §5.2): a member only gets messages sent while
    /// they were a member, unless history sharing covered them.
    ///
    /// Times are whole seconds, so a message from the second someone joined
    /// may predate them: it is withheld. They got it live if it came after.
    pub fn missing_for(
        &self,
        since_unix: u64,
        have: &[MessageId],
        visible_from_unix: u64,
    ) -> Vec<Message> {
        let have: BTreeSet<_> = have.iter().collect();
        self.messages()
            .filter(|m| m.body.sent_unix >= since_unix && m.body.sent_unix > visible_from_unix)
            .filter(|m| message_id(m).map(|id| !have.contains(&id)).unwrap_or(false))
            .cloned()
            .collect()
    }

    /// What `author` changed about the messages in `have`: the edited texts
    /// and the deletions, for someone who may have missed them. Whose the
    /// deleted ones were is not known any more; the receiver checks.
    pub fn changes_for(
        &self,
        have: &[MessageId],
        author: &PeerId,
    ) -> (Vec<(MessageId, String)>, Vec<MessageId>) {
        let edits = self
            .edits
            .iter()
            .filter(|(id, _)| self.messages.get(id).is_some_and(|m| m.author == *author))
            .map(|(id, text)| (*id, text.clone()))
            .collect();
        let deleted = have.iter().filter(|id| self.deleted.contains(id));
        (edits, deleted.copied().collect())
    }

    /// Drops messages older than `max_age_secs`. Returns how many were removed.
    pub fn prune(&mut self, now: u64, max_age_secs: u64) -> usize {
        let cutoff = now.saturating_sub(max_age_secs);
        let old: Vec<_> = self
            .order
            .iter()
            .filter(|(_, _, id)| self.messages[id].body.sent_unix < cutoff)
            .copied()
            .collect();
        for key in &old {
            self.order.remove(key);
            self.messages.remove(&key.2);
            self.edits.remove(&key.2);
        }
        old.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_700_000_000;
    const CH: ChannelId = [9; 16];

    fn text(s: &str) -> Content {
        Content::Text(s.into())
    }

    #[test]
    fn peers_converge_on_same_order() {
        let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let mut la = ChannelLog::new(CH);
        let mut lb = ChannelLog::new(CH);
        let m1 = la.compose(&a, text("hi"), NOW).unwrap();
        let m2 = lb.compose(&b, text("hey"), NOW).unwrap(); // concurrent: same lamport
        assert!(lb.insert(m1.clone(), NOW).unwrap());
        assert!(la.insert(m2, NOW).unwrap());
        assert!(!la.insert(m1, NOW).unwrap(), "duplicates are ignored");
        let order = |l: &ChannelLog| {
            l.messages()
                .map(|m| m.body.content.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(order(&la), order(&lb));
        let reply = la.compose(&a, text("reply"), NOW).unwrap();
        assert_eq!(reply.body.lamport, NOW + 1, "moves past what we've seen");
        // Also with a clock that is behind.
        let late = lb.insert(reply, NOW).unwrap();
        let m = lb.compose(&b, text("slow clock"), NOW - 60).unwrap();
        assert!(late && lb.messages().last() == Some(&m));
    }

    /// A new member starts with an empty log, so their count said nothing.
    #[test]
    fn a_new_members_message_comes_last() {
        let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let mut old = ChannelLog::new(CH);
        for i in 0..50 {
            old.compose(&a, text("before"), NOW + i).unwrap();
        }
        let first = ChannelLog::new(CH)
            .compose(&b, text("hi, I'm new"), NOW + 3600)
            .unwrap();
        old.insert(first.clone(), NOW + 3600).unwrap();
        assert_eq!(old.messages().last(), Some(&first));
        // The same from a version that began to count at 1.
        let body = MessageBody {
            channel: CH,
            lamport: 1,
            sent_unix: NOW + 7200,
            content: text("me too"),
        };
        let counted = Signed::sign(&b, DOMAIN, body).unwrap();
        old.insert(counted.clone(), NOW + 7200).unwrap();
        assert_eq!(old.messages().last(), Some(&counted));
        let reply = old.compose(&a, text("welcome"), NOW + 7201).unwrap();
        assert_eq!(old.messages().last(), Some(&reply));
        assert!(old.delete(message_id(&counted).unwrap(), &b.peer_id()));
        assert_eq!(old.messages().count(), 52);
    }

    #[test]
    fn rejects_forged_oversized_future_and_misplaced() {
        let a = Identity::generate().unwrap();
        let mut log = ChannelLog::new(CH);
        let mut forged = log.compose(&a, text("real"), NOW).unwrap();
        forged.body.content = text("fake");
        assert!(log.insert(forged, NOW).is_err());
        let mut other = ChannelLog::new([1; 16]);
        let elsewhere = other.compose(&a, text("x"), NOW).unwrap();
        assert!(matches!(
            log.insert(elsewhere, NOW),
            Err(Error::WrongChannel)
        ));
        assert!(matches!(
            log.compose(&a, text(&"x".repeat(MAX_TEXT_CHARS + 1)), NOW),
            Err(Error::TooLarge)
        ));
        let mut future = ChannelLog::new(CH);
        let m = future.compose(&a, text("later"), NOW + 3600).unwrap();
        assert!(matches!(log.insert(m, NOW), Err(Error::FromTheFuture)));
    }

    #[test]
    fn sync_sends_only_missing_and_respects_history_rule() {
        let a = Identity::generate().unwrap();
        let mut full = ChannelLog::new(CH);
        let early = full.compose(&a, text("before you joined"), NOW).unwrap();
        let seen = full.compose(&a, text("seen"), NOW + 100).unwrap();
        let missed = full.compose(&a, text("missed"), NOW + 200).unwrap();

        let mut returning = ChannelLog::new(CH);
        returning.insert(seen, NOW + 300).unwrap();
        let GroupPayload::SyncRequest {
            since_unix, have, ..
        } = returning.sync_request(0)
        else {
            panic!()
        };
        let joined = NOW + 50;
        let got = full.missing_for(since_unix, &have, joined);
        assert_eq!(got, vec![missed]);
        assert!(!got.contains(&early));
        // Same second as the join: it may be from before, so it is withheld.
        assert!(full.missing_for(0, &[], NOW).iter().all(|m| m != &early));
    }

    #[test]
    fn only_the_author_edits_or_deletes() {
        let (a, b) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let mut log = ChannelLog::new(CH);
        let m = log.compose(&a, text("hello"), NOW).unwrap();
        let id = message_id(&m).unwrap();
        assert!(!log.edit(id, &b.peer_id(), "hacked".into()));
        assert!(!log.delete(id, &b.peer_id()));
        assert!(log.edit(id, &a.peer_id(), "hello!".into()));
        assert_eq!(log.edited(&id), Some("hello!"));
        let (edits, deleted) = log.annotations();
        let mut again = ChannelLog::new(CH);
        again.insert(m.clone(), NOW).unwrap();
        again.restore(edits, deleted);
        assert_eq!(again.edited(&id), Some("hello!"));
        assert!(log.delete(id, &a.peer_id()));
        assert_eq!(log.len(), 0);
        assert!(!log.insert(m, NOW).unwrap(), "a sync cannot bring it back");
    }

    #[test]
    fn prune_and_payload_roundtrip() {
        let a = Identity::generate().unwrap();
        let mut log = ChannelLog::new(CH);
        log.compose(&a, text("old"), NOW).unwrap();
        let new = log.compose(&a, text("new"), NOW + 10).unwrap();
        assert_eq!(log.prune(NOW + 10, 5), 1);
        assert_eq!(log.messages().collect::<Vec<_>>(), vec![&new]);

        let p = GroupPayload::Chat(new);
        assert_eq!(GroupPayload::from_bytes(&p.to_bytes().unwrap()).unwrap(), p);
    }
}
