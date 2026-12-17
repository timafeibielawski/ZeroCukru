//! Group decisions by vote (DESIGN §5.4).
//!
//! Every proposal and vote is signed, and every peer tallies on its own, so
//! no single member can decide for the group.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::signed::Signed;
use crate::{GroupId, Identity, PeerId, Result};

pub const VOTE_WINDOW_SECS: u64 = 72 * 3600;
/// Members unseen this long stop counting toward the majority.
pub const INACTIVE_AFTER_SECS: u64 = 30 * 24 * 3600;

const PROPOSAL_DOMAIN: &str = "zc-proposal-v1";
const VOTE_DOMAIN: &str = "zc-vote-v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    /// Allow whoever holds this invite token to join.
    Invite {
        token: [u8; 16],
    },
    Kick {
        peer: PeerId,
    },
    CreateChannel {
        name: String,
    },
    DeleteChannel {
        channel: [u8; 16],
    },
    /// Share history of messages sent while this is on with future members.
    SetHistorySharing {
        channel: [u8; 16],
        enabled: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalBody {
    pub id: [u8; 16],
    pub group: GroupId,
    pub action: Action,
    pub created_unix: u64,
}

pub type Proposal = Signed<ProposalBody>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoteBody {
    pub proposal: [u8; 16],
    pub approve: bool,
}

pub type Vote = Signed<VoteBody>;

pub fn propose(identity: &Identity, group: GroupId, action: Action, now: u64) -> Result<Proposal> {
    let body = ProposalBody {
        id: crate::crypto::random_bytes()?,
        group,
        action,
        created_unix: now,
    };
    Signed::sign(identity, PROPOSAL_DOMAIN, body)
}

pub fn vote(identity: &Identity, proposal: &Proposal, approve: bool) -> Result<Vote> {
    Signed::sign(
        identity,
        VOTE_DOMAIN,
        VoteBody {
            proposal: proposal.body.id,
            approve,
        },
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Pending {
        yes: usize,
        no: usize,
        needed: usize,
    },
    Passed,
    Rejected,
    Expired,
}

/// Members who count toward the majority: everyone seen within
/// [`INACTIVE_AFTER_SECS`]. The proposer always counts.
pub fn active_members(last_seen: &BTreeMap<PeerId, u64>, now: u64) -> BTreeSet<PeerId> {
    last_seen
        .iter()
        .filter(|(_, seen)| now.saturating_sub(**seen) < INACTIVE_AFTER_SECS)
        .map(|(p, _)| *p)
        .collect()
}

/// Counts valid votes from active members. The proposer's proposal counts as
/// their yes vote. A strict majority of active members passes or rejects.
pub fn tally(proposal: &Proposal, votes: &[Vote], active: &BTreeSet<PeerId>, now: u64) -> Outcome {
    if proposal.verify(PROPOSAL_DOMAIN).is_err() {
        return Outcome::Rejected;
    }
    // A member who signed both yes and no has their ballot voided, so peers
    // that received the votes in different orders still reach the same tally.
    let mut seen: BTreeMap<PeerId, Option<bool>> = BTreeMap::new();
    for v in votes {
        if v.body.proposal == proposal.body.id
            && active.contains(&v.author)
            && v.verify(VOTE_DOMAIN).is_ok()
        {
            let entry = seen.entry(v.author).or_insert(Some(v.body.approve));
            if *entry != Some(v.body.approve) {
                *entry = None;
            }
        }
    }
    let mut ballots: BTreeMap<PeerId, bool> = seen
        .into_iter()
        .filter_map(|(p, b)| b.map(|b| (p, b)))
        .collect();
    if active.contains(&proposal.author) {
        ballots.insert(proposal.author, true);
    }
    let needed = active.len() / 2 + 1;
    let yes = ballots.values().filter(|a| **a).count();
    let no = ballots.len() - yes;
    if yes >= needed {
        Outcome::Passed
    } else if no >= needed || active.len() - no < needed {
        Outcome::Rejected
    } else if now.saturating_sub(proposal.body.created_unix) > VOTE_WINDOW_SECS {
        Outcome::Expired
    } else {
        Outcome::Pending { yes, no, needed }
    }
}

/// Which online member applies a passed decision as an MLS commit. Every
/// peer computes the same answer, so they don't race each other.
pub fn committer(online: &BTreeSet<PeerId>) -> Option<PeerId> {
    online.iter().next().copied()
}

/// When two commits collide in one epoch, every peer keeps the one whose
/// bytes hash lowest; the other change is re-issued.
pub fn winning_commit<'a>(a: &'a [u8], b: &'a [u8]) -> &'a [u8] {
    if blake3::hash(a).as_bytes() <= blake3::hash(b).as_bytes() {
        a
    } else {
        b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_000_000_000;

    fn ids(n: usize) -> Vec<Identity> {
        (0..n).map(|_| Identity::generate().unwrap()).collect()
    }

    fn active(ids: &[Identity]) -> BTreeSet<PeerId> {
        ids.iter().map(|i| i.peer_id()).collect()
    }

    #[test]
    fn majority_passes() {
        let m = ids(5);
        let p = propose(
            &m[0],
            GroupId([0; 16]),
            Action::CreateChannel {
                name: "games".into(),
            },
            NOW,
        )
        .unwrap();
        let mut votes = vec![vote(&m[1], &p, true).unwrap()];
        assert!(matches!(
            tally(&p, &votes, &active(&m), NOW),
            Outcome::Pending {
                yes: 2,
                needed: 3,
                ..
            }
        ));
        votes.push(vote(&m[2], &p, true).unwrap());
        assert_eq!(tally(&p, &votes, &active(&m), NOW), Outcome::Passed);
    }

    #[test]
    fn rejected_when_majority_impossible() {
        let m = ids(4);
        let p = propose(
            &m[0],
            GroupId([0; 16]),
            Action::Kick {
                peer: m[3].peer_id(),
            },
            NOW,
        )
        .unwrap();
        let votes: Vec<_> = m[1..].iter().map(|i| vote(i, &p, false).unwrap()).collect();
        assert_eq!(tally(&p, &votes, &active(&m), NOW), Outcome::Rejected);
    }

    #[test]
    fn solo_creator_passes_alone() {
        let m = ids(1);
        let p = propose(
            &m[0],
            GroupId([0; 16]),
            Action::Invite { token: [1; 16] },
            NOW,
        )
        .unwrap();
        assert_eq!(tally(&p, &[], &active(&m), NOW), Outcome::Passed);
    }

    #[test]
    fn ignores_outsiders_duplicates_and_forgeries() {
        let m = ids(5);
        let outsider = Identity::generate().unwrap();
        let p = propose(
            &m[0],
            GroupId([0; 16]),
            Action::CreateChannel { name: "x".into() },
            NOW,
        )
        .unwrap();
        let mut forged = vote(&m[2], &p, false).unwrap();
        forged.body.approve = true;
        let votes = vec![
            vote(&outsider, &p, true).unwrap(),
            vote(&m[1], &p, true).unwrap(),
            vote(&m[1], &p, true).unwrap(),
            forged,
            vote(&m[3], &p, true).unwrap(),
            vote(&m[3], &p, false).unwrap(),
        ];
        assert!(matches!(
            tally(&p, &votes, &active(&m), NOW),
            Outcome::Pending { yes: 2, .. }
        ));
    }

    #[test]
    fn expires_and_inactive_members_dont_block() {
        let m = ids(4);
        let p = propose(
            &m[0],
            GroupId([0; 16]),
            Action::CreateChannel { name: "x".into() },
            NOW,
        )
        .unwrap();
        assert_eq!(
            tally(&p, &[], &active(&m), NOW + VOTE_WINDOW_SECS + 1),
            Outcome::Expired
        );

        let mut seen: BTreeMap<_, _> = m.iter().map(|i| (i.peer_id(), NOW)).collect();
        seen.insert(m[2].peer_id(), NOW - INACTIVE_AFTER_SECS);
        seen.insert(m[3].peer_id(), NOW - INACTIVE_AFTER_SECS);
        let votes = vec![vote(&m[1], &p, true).unwrap()];
        assert_eq!(
            tally(&p, &votes, &active_members(&seen, NOW), NOW),
            Outcome::Passed
        );
    }

    #[test]
    fn committer_and_commit_choice_are_deterministic() {
        let online = active(&ids(3));
        assert_eq!(committer(&online), online.iter().min().copied());
        assert_eq!(winning_commit(b"a", b"b"), winning_commit(b"b", b"a"));
    }
}
