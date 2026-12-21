//! Who may change a group (DESIGN §5.4).
//!
//! Every change is a signed proposal. Each peer checks it on its own: an
//! admin's proposal takes effect at once, anyone else's is refused. Only
//! the group's creator can delete the group, and nobody can remove the
//! creator or take their admin away.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::signed::Signed;
use crate::{GroupId, Identity, PeerId, Result};

const PROPOSAL_DOMAIN: &str = "zc-proposal-v1";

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
    /// Give the group a new name. Kept last: older versions can't read it
    /// and skip it, but still read every action before it.
    RenameGroup {
        name: String,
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

/// A ballot from the vote system before 1.1. Old profiles and old "group
/// gone" notes still carry them; they no longer count for anything.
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    Rejected,
}

/// Whether `proposal` may take effect, given the group's admins and its
/// creator (`None` when unknown: then any admin may delete the group).
pub fn decide(proposal: &Proposal, admins: &BTreeSet<PeerId>, creator: Option<PeerId>) -> Outcome {
    if proposal.verify(PROPOSAL_DOMAIN).is_err() {
        return Outcome::Rejected;
    }
    let author = proposal.author;
    let allowed = match &proposal.body.action {
        Action::DeleteGroup => match creator {
            Some(c) => author == c,
            None => admins.contains(&author),
        },
        Action::Kick { peer } | Action::SetAdmin { peer, admin: false }
            if Some(*peer) == creator =>
        {
            false
        }
        _ => admins.contains(&author),
    };
    if allowed {
        Outcome::Passed
    } else {
        Outcome::Rejected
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

    fn act(by: &Identity, action: Action) -> Proposal {
        propose(by, GroupId([0; 16]), action, NOW).unwrap()
    }

    fn channel(by: &Identity) -> Proposal {
        act(by, Action::CreateChannel { name: "x".into() })
    }

    #[test]
    fn admins_act_alone_and_others_are_refused() {
        let m = ids(3);
        let admins = BTreeSet::from([m[0].peer_id()]);
        let creator = Some(m[0].peer_id());
        assert_eq!(decide(&channel(&m[0]), &admins, creator), Outcome::Passed);
        assert_eq!(decide(&channel(&m[1]), &admins, creator), Outcome::Rejected);
        let invite = act(&m[1], Action::Invite { token: [1; 16] });
        assert_eq!(decide(&invite, &admins, creator), Outcome::Rejected);
    }

    #[test]
    fn only_the_creator_deletes_the_group() {
        let m = ids(2);
        let admins = BTreeSet::from([m[0].peer_id(), m[1].peer_id()]);
        let creator = Some(m[0].peer_id());
        assert_eq!(
            decide(&act(&m[1], Action::DeleteGroup), &admins, creator),
            Outcome::Rejected
        );
        assert_eq!(
            decide(&act(&m[0], Action::DeleteGroup), &admins, creator),
            Outcome::Passed
        );
    }

    #[test]
    fn nobody_removes_the_creator() {
        let m = ids(2);
        let admins = BTreeSet::from([m[0].peer_id(), m[1].peer_id()]);
        let creator = Some(m[0].peer_id());
        for action in [
            Action::Kick {
                peer: m[0].peer_id(),
            },
            Action::SetAdmin {
                peer: m[0].peer_id(),
                admin: false,
            },
        ] {
            assert_eq!(
                decide(&act(&m[1], action), &admins, creator),
                Outcome::Rejected
            );
        }
        let demote = act(
            &m[0],
            Action::SetAdmin {
                peer: m[1].peer_id(),
                admin: false,
            },
        );
        assert_eq!(decide(&demote, &admins, creator), Outcome::Passed);
    }

    #[test]
    fn forgeries_are_refused() {
        let m = ids(1);
        let admins = BTreeSet::from([m[0].peer_id()]);
        let mut p = channel(&m[0]);
        p.body.action = Action::DeleteGroup;
        assert_eq!(decide(&p, &admins, None), Outcome::Rejected);
    }

    #[test]
    fn committer_and_commit_choice_are_deterministic() {
        let online: BTreeSet<PeerId> = ids(3).iter().map(|i| i.peer_id()).collect();
        assert_eq!(committer(&online), online.iter().min().copied());
        assert_eq!(winning_commit(b"a", b"b"), winning_commit(b"b", b"a"));
    }
}
