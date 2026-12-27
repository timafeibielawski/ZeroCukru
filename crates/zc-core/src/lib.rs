//! Identity keys, MLS groups, signed proposals and votes, invites. See docs/DESIGN.md §4–5.

pub mod code;
pub mod crypto;
pub mod governance;
pub mod group;
pub mod identity;
pub mod invite;
pub mod signed;

pub use group::{GroupId, Incoming, MlsClient};
pub use identity::{Identity, PeerId};
pub use signed::Signed;

/// Errors from zc-core.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("decryption failed: wrong key or passphrase, or corrupted data")]
    Decrypt,
    #[error("data is not in the expected format")]
    Format,
    #[error("invalid signature")]
    Signature,
    #[error("OS random number generator failed")]
    Random,
    #[error("MLS error: {0}")]
    Mls(String),
    #[error("unknown group")]
    UnknownGroup,
    #[error("peer is not a member of this group")]
    NotAMember,
    #[error("invite has expired")]
    Expired,
}

pub type Result<T> = std::result::Result<T, Error>;
