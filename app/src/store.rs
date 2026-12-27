//! On-disk layout of a profile directory:
//!
//! - `identity.zc` — identity secret + local storage key, sealed with the
//!   user's passphrase (Argon2id). Nothing else is readable without it.
//! - `device.zc`   — optional: the same keys sealed to the OS user
//!   ("Remember me on this PC"), so the profile opens without the passphrase.
//! - `state.zc`    — MLS state, groups and chat history, sealed with the
//!   storage key.
//! - `opened.zc`   — the group and channels last open, sealed likewise.
//! - `codes.zc`    — our open invite codes, sealed likewise.
//! - `vault/`      — encrypted received files (see zc-files).
//!
//! An exported account file bundles `identity.zc` and `state.zc` as they are:
//! both stay sealed, and the passphrase opens them on any PC.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::PoisonError;

use serde::{Deserialize, Serialize};
use zc_core::Identity;
use zc_core::crypto::{self, SymmetricKey};
use zeroize::{Zeroize, Zeroizing};

use crate::AppResult;

const KEY_FILE: &str = "identity.zc";
const DEVICE_FILE: &str = "device.zc";
pub const STATE_FILE: &str = "state.zc";
/// Edits, deletions and profile pictures, sealed with the storage key.
pub const EXTRAS_FILE: &str = "extras.zc";
/// The group and channels last open, sealed with the storage key.
pub const OPENED_FILE: &str = "opened.zc";
pub const CODES_FILE: &str = "codes.zc";
/// The name shown on the sign-in screen: the one thing kept unencrypted,
/// like the user name on a PC's own sign-in screen.
const NAME_FILE: &str = "name.txt";
/// A reminder of the password, chosen by the user; never the password.
const HINT_FILE: &str = "hint.txt";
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
    unlock(dir, passphrase).map_err(|_| "wrong password")?;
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
            .map_err(|_| "wrong password, or not a ZeroCukru account file")?;
        return create(dir, passphrase, identity);
    };
    let file: AccountFile =
        postcard::from_bytes(body).map_err(|_| "not a ZeroCukru account file")?;
    let plain =
        crypto::open_with_passphrase(passphrase, &file.identity).map_err(|_| "wrong password")?;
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

/// Removes the account from this PC for good: keys, groups, history,
/// received files and settings. Checks the passphrase first. Account files
/// saved elsewhere with "Move account to another PC" are left alone.
pub fn delete_account(dir: &Path, passphrase: &str) -> AppResult<()> {
    unlock(dir, passphrase).map_err(|_| "That password isn't right.")?;
    // The key file first: once it is gone nothing left can be opened, even
    // if a later step fails.
    for name in [
        KEY_FILE,
        DEVICE_FILE,
        STATE_FILE,
        EXTRAS_FILE,
        OPENED_FILE,
        CODES_FILE,
        NAME_FILE,
        HINT_FILE,
        "audio.prefs",
        crate::app::PORT_FILE,
    ] {
        for path in [dir.join(name), dir.join(name).with_extension("tmp")] {
            retrying(|| fs::remove_file(&path))
                .map_err(|e| format!("couldn't remove {}: {e}", path.display()))?;
        }
    }
    let vault = dir.join("vault");
    retrying(|| fs::remove_dir_all(&vault))
        .map_err(|e| format!("couldn't remove {}: {e}", vault.display()))?;
    Ok(())
}

/// Runs a removal, treating "already gone" as done. Windows often holds a
/// file for a moment after it was read (antivirus, the search indexer), so
/// a refusal is retried for a few seconds before giving up.
fn retrying(mut remove: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match remove() {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) if tries >= 30 => return Err(e),
            Err(_) => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }
}

/// Account files ("Move account to another PC") lying where people keep
/// them: Documents, Desktop, Downloads (also under OneDrive) and USB sticks,
/// each also in a `ZeroCukru` folder. Newest first.
pub fn find_account_files() -> Vec<PathBuf> {
    let mut places = Vec::new();
    if let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
        for sub in [
            "Documents",
            "Desktop",
            "Downloads",
            "OneDrive\\Documents",
            "OneDrive\\Desktop",
        ] {
            places.push(home.join(sub));
        }
    }
    places.extend(zc_platform::dialog::removable_drives());
    let mut found = Vec::new();
    for place in places {
        for dir in [place.join("ZeroCukru"), place] {
            found.extend(account_files_in(&dir));
        }
    }
    found.sort_by_key(|f| std::cmp::Reverse(f.1));
    let mut seen = std::collections::HashSet::new();
    found
        .into_iter()
        .map(|(p, _)| p)
        .filter(|p| seen.insert(p.to_string_lossy().to_lowercase()))
        .collect()
}

fn account_files_in(dir: &Path) -> Vec<(PathBuf, std::time::SystemTime)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| {
            e.path()
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("zca"))
        })
        .filter(|e| is_account_file(&e.path()))
        .map(|e| {
            let modified = e
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            (e.path(), modified)
        })
        .collect()
}

fn is_account_file(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 8];
    fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok()
        && &magic == ACCOUNT_MAGIC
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

/// The password hint, for the sign-in screen.
pub fn saved_hint(dir: &Path) -> Option<String> {
    let hint = std::fs::read_to_string(dir.join(HINT_FILE)).ok()?;
    let hint = hint.trim();
    (!hint.is_empty()).then(|| hint.to_string())
}

/// Keeps a password hint next to the account; an empty one removes it.
pub fn save_hint(dir: &Path, hint: &str) -> std::io::Result<()> {
    let hint = hint.trim();
    if hint.is_empty() {
        return match fs::remove_file(dir.join(HINT_FILE)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    write_atomic(&dir.join(HINT_FILE), hint.as_bytes())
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

/// Writes the account state on its own thread. Waiting for the disk
/// used to hold up everything else, voice packets included, on every chat
/// message. Only the newest version of each file is written; older ones
/// queued behind it are skipped.
pub struct Saver {
    state: std::sync::Arc<(std::sync::Mutex<SaverState>, std::sync::Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[derive(Default)]
struct SaverState {
    /// Files waiting to be written, each at its newest.
    next: Vec<(PathBuf, Vec<u8>)>,
    busy: bool,
    stop: bool,
    error: Option<String>,
}

impl Saver {
    pub fn new() -> Self {
        let state: std::sync::Arc<(std::sync::Mutex<SaverState>, std::sync::Condvar)> =
            Default::default();
        let s = state.clone();
        let thread = std::thread::Builder::new()
            .name("zc-save".into())
            .spawn(move || {
                let (lock, cv) = &*s;
                loop {
                    let mut st = lock.lock().unwrap_or_else(PoisonError::into_inner);
                    while st.next.is_empty() && !st.stop {
                        st = cv.wait(st).unwrap_or_else(PoisonError::into_inner);
                    }
                    if st.next.is_empty() {
                        return;
                    }
                    let (path, bytes) = st.next.remove(0);
                    st.busy = true;
                    drop(st);
                    let r = write_atomic(&path, &bytes);
                    let mut st = lock.lock().unwrap_or_else(PoisonError::into_inner);
                    st.busy = false;
                    if let Err(e) = r {
                        eprintln!("saving the account failed: {e}");
                        st.error = Some(e.to_string());
                    }
                    cv.notify_all();
                }
            })
            .ok();
        Self { state, thread }
    }

    /// Queues `bytes` to be written to `path`; returns at once. An earlier
    /// write that failed is reported here.
    pub fn put(&self, path: PathBuf, bytes: Vec<u8>) -> std::io::Result<()> {
        if self.thread.is_none() {
            return write_atomic(&path, &bytes);
        }
        let (lock, cv) = &*self.state;
        let mut st = lock.lock().unwrap_or_else(PoisonError::into_inner);
        // Only an older version of the same file makes way.
        match st.next.iter_mut().find(|(p, _)| *p == path) {
            Some(waiting) => waiting.1 = bytes,
            None => st.next.push((path, bytes)),
        }
        cv.notify_all();
        match st.error.take() {
            Some(e) => Err(std::io::Error::other(e)),
            None => Ok(()),
        }
    }

    /// Waits until everything queued is on disk.
    pub fn flush(&self) {
        let (lock, cv) = &*self.state;
        let mut st = lock.lock().unwrap_or_else(PoisonError::into_inner);
        while !st.next.is_empty() || st.busy {
            st = cv.wait(st).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Default for Saver {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        self.flush();
        self.state
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stop = true;
        self.state.1.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saver_writes_the_newest_state() {
        let dir = std::env::temp_dir().join(format!("zc-saver-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state");
        let saver = Saver::new();
        for i in 0..50u8 {
            saver.put(path.clone(), vec![i; 1000]).unwrap();
        }
        saver.flush();
        assert_eq!(fs::read(&path).unwrap(), vec![49u8; 1000]);
        drop(saver);
        let _ = fs::remove_dir_all(dir);
    }

    /// Files saved right after one another all get written.
    #[test]
    fn saver_keeps_every_file() {
        let dir = tempfile::tempdir().unwrap();
        let saver = Saver::new();
        let names = ["state", "extras", "opened"];
        for i in 0..50u8 {
            for n in names {
                saver.put(dir.path().join(n), vec![i; 1000]).unwrap();
            }
        }
        saver.flush();
        for n in names {
            assert_eq!(fs::read(dir.path().join(n)).unwrap(), vec![49u8; 1000]);
        }
    }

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

    #[test]
    fn delete_needs_the_passphrase_and_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("profile");
        let made = create(&p, "pw", Identity::generate().unwrap()).unwrap();
        std::fs::write(p.join(STATE_FILE), b"sealed state").unwrap();
        save_name(&p, "me").unwrap();
        std::fs::create_dir_all(p.join("vault")).unwrap();
        std::fs::write(p.join("vault").join("x"), b"file").unwrap();
        let _ = remember(&p, &made);
        let file = dir.path().join("keep.zca");
        export_account(&p, "pw", &file).unwrap();

        assert!(delete_account(&p, "wrong").is_err());
        assert!(exists(&p));
        delete_account(&p, "pw").unwrap();
        assert!(!exists(&p));
        assert_eq!(
            std::fs::read_dir(&p).unwrap().count(),
            0,
            "everything is gone"
        );
        assert!(file.exists(), "saved account files stay");
        assert!(is_account_file(&file));
        assert_eq!(account_files_in(dir.path()).len(), 1);
        std::fs::write(dir.path().join("fake.zca"), b"not an account").unwrap();
        assert_eq!(account_files_in(dir.path()).len(), 1, "only real ones");
    }

    #[cfg(windows)]
    #[test]
    fn delete_waits_out_a_briefly_held_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("profile");
        create(&p, "pw", Identity::generate().unwrap()).unwrap();
        // Something (like an antivirus scan) holds the key file without
        // letting it be deleted (share mode: read only), then lets go.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(p.join(KEY_FILE))
            .unwrap();
        assert!(
            std::fs::remove_file(p.join(KEY_FILE)).is_err(),
            "really held"
        );
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            drop(held);
        });
        delete_account(&p, "pw").unwrap();
        release.join().unwrap();
        assert!(!exists(&p));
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
