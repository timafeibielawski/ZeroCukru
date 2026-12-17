//! On-disk layout of a profile directory:
//!
//! - `identity.zc` — identity secret + local storage key, sealed with the
//!   user's passphrase (Argon2id). Nothing else is readable without it.
//! - `state.zc`    — MLS state, groups and chat history, sealed with the
//!   storage key.
//! - `vault/`      — encrypted received files (see zc-files).

use std::fs;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};
use zc_core::Identity;
use zc_core::crypto::{self, SymmetricKey};
use zeroize::{Zeroize, Zeroizing};

use crate::AppResult;

const KEY_FILE: &str = "identity.zc";

#[derive(Serialize, Deserialize)]
struct KeyFile {
    secret: [u8; 32],
    storage_key: [u8; 32],
}

impl Drop for KeyFile {
    fn drop(&mut self) {
        self.secret.zeroize();
        self.storage_key.zeroize();
    }
}

pub struct Unlocked {
    pub identity: Identity,
    pub storage_key: SymmetricKey,
}

pub fn exists(dir: &Path) -> bool {
    dir.join(KEY_FILE).exists()
}

/// Creates a profile for `identity` (a new one, or one restored from backup).
pub fn create(dir: &Path, passphrase: &str, identity: Identity) -> AppResult<Unlocked> {
    fs::create_dir_all(dir)?;
    let storage_key = crypto::random_key()?;
    let kf = KeyFile {
        secret: *identity.secret(),
        storage_key: *storage_key,
    };
    let plain = Zeroizing::new(postcard::to_allocvec(&kf)?);
    write_atomic(
        &dir.join(KEY_FILE),
        &crypto::seal_with_passphrase(passphrase, &plain)?,
    )?;
    Ok(Unlocked {
        identity,
        storage_key,
    })
}

pub fn unlock(dir: &Path, passphrase: &str) -> AppResult<Unlocked> {
    let sealed = fs::read(dir.join(KEY_FILE))?;
    let plain = crypto::open_with_passphrase(passphrase, &sealed)?;
    let kf: KeyFile = postcard::from_bytes(&plain)?;
    Ok(Unlocked {
        identity: Identity::from_secret(&kf.secret),
        storage_key: Zeroizing::new(kf.storage_key),
    })
}

/// Write to a temp file, then rename: a crash never leaves a torn file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut f = fs::File::create(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_then_unlock() {
        let dir = tempfile::tempdir().unwrap();
        let id = Identity::generate().unwrap();
        let peer = id.peer_id();
        let made = create(dir.path(), "pw", id).unwrap();
        let opened = unlock(dir.path(), "pw").unwrap();
        assert_eq!(opened.identity.peer_id(), peer);
        assert_eq!(*opened.storage_key, *made.storage_key);
        assert!(unlock(dir.path(), "wrong").is_err());
    }
}
