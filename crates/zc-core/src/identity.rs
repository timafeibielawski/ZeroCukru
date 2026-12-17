//! A user's identity: one Ed25519 key pair on one device (DESIGN §4).
//!
//! The same secret seeds the iroh endpoint, so a [`PeerId`] is also the
//! peer's network address.

use std::fmt;

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::crypto::{self, random_bytes};
use crate::{Error, Result};

/// Public key of a peer: its identity and network address.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PeerId(pub [u8; 32]);

impl PeerId {
    pub fn verify(&self, message: &[u8], signature: &[u8; 64]) -> Result<()> {
        let key = VerifyingKey::from_bytes(&self.0).map_err(|_| Error::Signature)?;
        key.verify(message, &Signature::from_bytes(signature))
            .map_err(|_| Error::Signature)
    }

    /// Short form for display, e.g. `3f9a1c0b`.
    pub fn short(&self) -> String {
        hex(&self.0[..4])
    }
}

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex(&self.0))
    }
}

impl fmt::Debug for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PeerId({})", self.short())
    }
}

impl std::str::FromStr for PeerId {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        let bytes = unhex(s).ok_or(Error::Format)?;
        Ok(PeerId(bytes.try_into().map_err(|_| Error::Format)?))
    }
}

pub struct Identity {
    key: SigningKey,
}

const BACKUP_MAGIC: &[u8; 4] = b"ZCID";

impl Identity {
    pub fn generate() -> Result<Self> {
        let secret = Zeroizing::new(random_bytes::<32>()?);
        Ok(Self::from_secret(&secret))
    }

    pub fn from_secret(secret: &[u8; 32]) -> Self {
        Self {
            key: SigningKey::from_bytes(secret),
        }
    }

    /// Raw secret, needed to seed the network endpoint. Never log or send it.
    pub fn secret(&self) -> Zeroizing<[u8; 32]> {
        Zeroizing::new(self.key.to_bytes())
    }

    pub fn peer_id(&self) -> PeerId {
        PeerId(self.key.verifying_key().to_bytes())
    }

    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.key.sign(message).to_bytes()
    }

    /// Passphrase-protected backup file contents (DESIGN §4).
    pub fn export_backup(&self, passphrase: &str) -> Result<Vec<u8>> {
        let mut plain = Zeroizing::new(BACKUP_MAGIC.to_vec());
        plain.extend_from_slice(self.secret().as_ref());
        crypto::seal_with_passphrase(passphrase, &plain)
    }

    pub fn import_backup(passphrase: &str, data: &[u8]) -> Result<Self> {
        let plain = crypto::open_with_passphrase(passphrase, data)?;
        if plain.len() != 36 || &plain[..4] != BACKUP_MAGIC {
            return Err(Error::Format);
        }
        let secret: [u8; 32] = plain[4..].try_into().map_err(|_| Error::Format)?;
        Ok(Self::from_secret(&Zeroizing::new(secret)))
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Identity({:?})", self.peer_id())
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_and_verify() {
        let id = Identity::generate().unwrap();
        let sig = id.sign(b"msg");
        assert!(id.peer_id().verify(b"msg", &sig).is_ok());
        assert!(id.peer_id().verify(b"other", &sig).is_err());
    }

    #[test]
    fn backup_roundtrip() {
        let id = Identity::generate().unwrap();
        let backup = id.export_backup("pass phrase").unwrap();
        let restored = Identity::import_backup("pass phrase", &backup).unwrap();
        assert_eq!(id.peer_id(), restored.peer_id());
        assert!(Identity::import_backup("nope", &backup).is_err());
    }

    #[test]
    fn peer_id_parses_from_display() {
        let id = Identity::generate().unwrap().peer_id();
        assert_eq!(id.to_string().parse::<PeerId>().unwrap(), id);
    }
}
