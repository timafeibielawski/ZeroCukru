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
    RenameChannel {
        channel: [u8; 16],
        name: String,
    },
    /// Make a member an admin, or take it back.
    SetAdmin {
        peer: PeerId,
        admin: bool,
    },
    /// Remove the group from every member's PC.
    DeleteGroup,
}

/// An admin's ballot counts this many times.
pub const ADMIN_WEIGHT: usize = 3;
/// Weighted votes that decide on their own, without a head-count majority:
/// one admin is enough.
pub const DECISIVE_WEIGHT: usize = 3;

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

/// Whether an action takes power away from an admin. Those need a real
/// majority: one admin's weight can't decide them alone.
fn protected(action: &Action, admins: &BTreeSet<PeerId>) -> bool {
    match action {
        Action::SetAdmin { peer, admin: false } | Action::Kick { peer } => admins.contains(peer),
        _ => false,
    }
}

/// Counts valid votes from active members. The proposer's proposal counts as
/// their yes vote. A strict majority of active members passes or rejects;
/// so does a side holding [`DECISIVE_WEIGHT`] with an admin on it (an
/// admin's ballot weighs [`ADMIN_WEIGHT`]) and outweighing the other side.
pub fn tally(
    proposal: &Proposal,
    votes: &[Vote],
    active: &BTreeSet<PeerId>,
    admins: &BTreeSet<PeerId>,
    now: u64,
) -> Outcome {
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
    let weight = |p: &PeerId| if admins.contains(p) { ADMIN_WEIGHT } else { 1 };
    let side = |want: bool| -> (usize, bool) {
        let mut w = 0;
        let mut admin = false;
        for (p, a) in &ballots {
            if *a == want {
                w += weight(p);
                admin |= admins.contains(p);
            }
        }
        (w, admin)
    };
    let ((yes_w, yes_admin), (no_w, no_admin)) = (side(true), side(false));
    let weighted = !protected(&proposal.body.action, admins);
    let decides = |w: usize, admin: bool, other: usize| {
        weighted && admin && w >= DECISIVE_WEIGHT && w > other
    };
    // An active admin yet to vote could still carry it alone.
    let admin_to_come = weighted
        && active
            .iter()
            .any(|p| admins.contains(p) && !ballots.contains_key(p));
    if yes >= needed || decides(yes_w, yes_admin, no_w) {
        Outcome::Passed
    } else if no >= needed
        || decides(no_w, no_admin, yes_w)
        || (active.len() - no < needed && !admin_to_come && !yes_admin)
    {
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

    fn none() -> BTreeSet<PeerId> {
        BTreeSet::new()
    }

    fn channel(by: &Identity) -> Proposal {
        propose(
            by,
            GroupId([0; 16]),
            Action::CreateChannel { name: "x".into() },
            NOW,
        )
        .unwrap()
    }

    #[test]
    fn an_admin_decides_alone() {
        let m = ids(7);
        let admins = BTreeSet::from([m[0].peer_id()]);
        // The admin proposing is a yes worth 3: passed at once.
        assert_eq!(
            tally(&channel(&m[0]), &[], &active(&m), &admins, NOW),
            Outcome::Passed
        );
        // Someone else proposes; the admin's yes carries it.
        let p = channel(&m[1]);
        assert!(matches!(
            tally(&p, &[], &active(&m), &admins, NOW),
            Outcome::Pending { .. }
        ));
        let yes = vec![vote(&m[0], &p, true).unwrap()];
        assert_eq!(tally(&p, &yes, &active(&m), &admins, NOW), Outcome::Passed);
        // The admin's no outweighs two plain yeses (2 < 3).
        let no = vec![
            vote(&m[0], &p, false).unwrap(),
            vote(&m[2], &p, true).unwrap(),
        ];
        assert_eq!(tally(&p, &no, &active(&m), &admins, NOW), Outcome::Rejected);
        // Three plain members are not an admin: still a head count.
        let three = vec![
            vote(&m[2], &p, true).unwrap(),
            vote(&m[3], &p, true).unwrap(),
        ];
        assert!(matches!(
            tally(&p, &three, &active(&m), &admins, NOW),
            Outcome::Pending {
                yes: 3,
                needed: 4,
                ..
            }
        ));
        // A plain majority still wins against the admin.
        let crowd: Vec<_> = m[2..6]
            .iter()
            .map(|i| vote(i, &p, true).unwrap())
            .chain([vote(&m[0], &p, false).unwrap()])
            .collect();
        assert_eq!(
            tally(&p, &crowd, &active(&m), &admins, NOW),
            Outcome::Passed
        );
    }

    #[test]
    fn one_admin_cannot_strip_another_alone() {
        let m = ids(5);
        let admins = BTreeSet::from([m[0].peer_id(), m[1].peer_id()]);
        let p = propose(
            &m[0],
            GroupId([0; 16]),
            Action::SetAdmin {
                peer: m[1].peer_id(),
                admin: false,
            },
            NOW,
        )
        .unwrap();
        assert!(matches!(
            tally(&p, &[], &active(&m), &admins, NOW),
            Outcome::Pending { .. }
        ));
        let votes = vec![
            vote(&m[2], &p, true).unwrap(),
            vote(&m[3], &p, true).unwrap(),
        ];
        assert_eq!(
            tally(&p, &votes, &active(&m), &admins, NOW),
            Outcome::Passed
        );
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
            tally(&p, &votes, &active(&m), &none(), NOW),
            Outcome::Pending {
                yes: 2,
                needed: 3,
                ..
            }
        ));
        votes.push(vote(&m[2], &p, true).unwrap());
        assert_eq!(
            tally(&p, &votes, &active(&m), &none(), NOW),
            Outcome::Passed
        );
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
        assert_eq!(
            tally(&p, &votes, &active(&m), &none(), NOW),
            Outcome::Rejected
        );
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
        assert_eq!(tally(&p, &[], &active(&m), &none(), NOW), Outcome::Passed);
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
            tally(&p, &votes, &active(&m), &none(), NOW),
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
            tally(&p, &[], &active(&m), &none(), NOW + VOTE_WINDOW_SECS + 1),
            Outcome::Expired
        );

        let mut seen: BTreeMap<_, _> = m.iter().map(|i| (i.peer_id(), NOW)).collect();
        seen.insert(m[2].peer_id(), NOW - INACTIVE_AFTER_SECS);
        seen.insert(m[3].peer_id(), NOW - INACTIVE_AFTER_SECS);
        let votes = vec![vote(&m[1], &p, true).unwrap()];
        assert_eq!(
            tally(&p, &votes, &active_members(&seen, NOW), &none(), NOW),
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
