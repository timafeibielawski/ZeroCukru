//! On-disk layout of a profile directory:
//!
//! - `identity.zc` — identity secret + local storage key, sealed with the
//!   user's passphrase (Argon2id). Nothing else is readable without it.
//! - `device.zc`   — optional: the same keys sealed to the OS user
//!   ("Remember me on this PC"), so the profile opens without the passphrase.
//! - `state.zc`    — MLS state, groups and chat history, sealed with the
//!   storage key.
//! - `vault/`      — encrypted received files (see zc-files).
//!
//! An exported account file bundles `identity.zc` and `state.zc` as they are:
//! both stay sealed, and the passphrase opens them on any PC.

use std::fs;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};
use zc_core::Identity;
use zc_core::crypto::{self, SymmetricKey};
use zeroize::{Zeroize, Zeroizing};

use crate::AppResult;

const KEY_FILE: &str = "identity.zc";
const DEVICE_FILE: &str = "device.zc";
pub const STATE_FILE: &str = "state.zc";
/// The name shown on the sign-in screen: the one thing kept unencrypted,
/// like the user name on a PC's own sign-in screen.
const NAME_FILE: &str = "name.txt";
const ACCOUNT_MAGIC: &[u8; 8] = b"ZCACCT01";

/// An account carried to another PC.
#[derive(Serialize, Deserialize)]
struct AccountFile {
    /// `identity.zc`, sealed with the passphrase.
    identity: Vec<u8>,
    /// `state.zc` (groups, names, history), sealed with the storage key.
    state: Option<Vec<u8>>,
}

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

/// Writes the account to one file that the passphrase opens on any PC.
/// Checks the passphrase first, so the file is never one nobody can open.
pub fn export_account(dir: &Path, passphrase: &str, to: &Path) -> AppResult<()> {
    unlock(dir, passphrase).map_err(|_| "wrong passphrase")?;
    let state = match fs::read(dir.join(STATE_FILE)) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let file = AccountFile {
        identity: fs::read(dir.join(KEY_FILE))?,
        state,
    };
    let mut bytes = ACCOUNT_MAGIC.to_vec();
    bytes.extend(postcard::to_allocvec(&file)?);
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    write_atomic(to, &bytes)?;
    Ok(())
}

/// Sets up this PC with an account exported from another one. Also takes
/// identity backups from older versions (identity only, no groups).
pub fn import_account(dir: &Path, from: &Path, passphrase: &str) -> AppResult<Unlocked> {
    if exists(dir) {
        return Err(format!("{} already has an account", dir.display()).into());
    }
    let bytes = fs::read(from)?;
    let Some(body) = bytes.strip_prefix(ACCOUNT_MAGIC) else {
        let identity = Identity::import_backup(passphrase, &bytes)
            .map_err(|_| "wrong passphrase, or not a ZeroCukru account file")?;
        return create(dir, passphrase, identity);
    };
    let file: AccountFile =
        postcard::from_bytes(body).map_err(|_| "not a ZeroCukru account file")?;
    let plain =
        crypto::open_with_passphrase(passphrase, &file.identity).map_err(|_| "wrong passphrase")?;
    let kf: KeyFile = postcard::from_bytes(&plain)?;
    fs::create_dir_all(dir)?;
    if let Some(state) = &file.state {
        write_atomic(&dir.join(STATE_FILE), state)?;
    }
    // Last, so a failed import leaves no half-made account behind.
    write_atomic(&dir.join(KEY_FILE), &file.identity)?;
    Ok(Unlocked {
        identity: Identity::from_secret(&kf.secret),
        storage_key: Zeroizing::new(kf.storage_key),
    })
}

/// Opens the profile with the keys remembered on this PC, if any.
pub fn unlock_remembered(dir: &Path) -> Option<Unlocked> {
    let sealed = fs::read(dir.join(DEVICE_FILE)).ok()?;
    let plain = Zeroizing::new(zc_platform::keystore::unseal(&sealed).ok()?);
    let kf: KeyFile = postcard::from_bytes(&plain).ok()?;
    Some(Unlocked {
        identity: Identity::from_secret(&kf.secret),
        storage_key: Zeroizing::new(kf.storage_key),
    })
}

pub fn is_remembered(dir: &Path) -> bool {
    dir.join(DEVICE_FILE).exists()
}

/// Lets this PC open the profile without the passphrase from now on.
pub fn remember(dir: &Path, unlocked: &Unlocked) -> AppResult<()> {
    let kf = KeyFile {
        secret: *unlocked.identity.secret(),
        storage_key: *unlocked.storage_key,
    };
    let plain = Zeroizing::new(postcard::to_allocvec(&kf)?);
    let sealed = zc_platform::keystore::seal(&plain)?;
    write_atomic(&dir.join(DEVICE_FILE), &sealed)?;
    Ok(())
}

/// Asks for the passphrase again on the next start.
pub fn forget(dir: &Path) -> AppResult<()> {
    match fs::remove_file(dir.join(DEVICE_FILE)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// The account's name, for the sign-in screen.
pub fn saved_name(dir: &Path) -> Option<String> {
    let name = std::fs::read_to_string(dir.join(NAME_FILE)).ok()?;
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_string())
}

pub fn save_name(dir: &Path, name: &str) -> std::io::Result<()> {
    write_atomic(&dir.join(NAME_FILE), name.as_bytes())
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

    #[test]
    fn account_moves_to_another_pc() {
        let home = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let file = home.path().join("me.zca");
        let id = Identity::generate().unwrap();
        let peer = id.peer_id();
        let made = create(home.path(), "pw", id).unwrap();
        std::fs::write(home.path().join(STATE_FILE), b"sealed state").unwrap();

        assert!(export_account(home.path(), "wrong", &file).is_err());
        assert!(!file.exists());
        export_account(home.path(), "pw", &file).unwrap();

        let new_pc = other.path().join("profile");
        assert!(import_account(&new_pc, &file, "wrong").is_err());
        assert!(!exists(&new_pc));
        let opened = import_account(&new_pc, &file, "pw").unwrap();
        assert_eq!(opened.identity.peer_id(), peer);
        assert_eq!(*opened.storage_key, *made.storage_key);
        assert_eq!(
            std::fs::read(new_pc.join(STATE_FILE)).unwrap(),
            b"sealed state"
        );
        assert!(
            import_account(&new_pc, &file, "pw").is_err(),
            "never overwrites"
        );

        // Old identity backups still work.
        let backup = home.path().join("old.zcb");
        std::fs::write(&backup, opened.identity.export_backup("pw").unwrap()).unwrap();
        let third = other.path().join("third");
        assert_eq!(
            import_account(&third, &backup, "pw")
                .unwrap()
                .identity
                .peer_id(),
            peer
        );
    }

    #[cfg(windows)]
    #[test]
    fn remember_then_forget() {
        let dir = tempfile::tempdir().unwrap();
        let id = Identity::generate().unwrap();
        let peer = id.peer_id();
        let made = create(dir.path(), "pw", id).unwrap();
        assert!(unlock_remembered(dir.path()).is_none());
        remember(dir.path(), &made).unwrap();
        let opened = unlock_remembered(dir.path()).unwrap();
        assert_eq!(opened.identity.peer_id(), peer);
        assert_eq!(*opened.storage_key, *made.storage_key);
        forget(dir.path()).unwrap();
        assert!(unlock_remembered(dir.path()).is_none());
        forget(dir.path()).unwrap();
    }
}
