//! Encrypted file vault, safe export and (later) iroh-blobs transfers.
//! See docs/DESIGN.md §11.
//!
//! Received files live in the vault encrypted, named by hash with no
//! extension, so nothing in it can be opened or run by accident. The only
//! way out is [`Vault::export`], which sanitizes the name and marks the file
//! as downloaded from the internet.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zc_core::crypto::{self, KEY_LEN};

mod names;
pub use names::{is_bidi_control, is_risky, sanitize_filename};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Crypto(#[from] zc_core::Error),
    #[error("file not in vault")]
    NotFound,
    #[error("vault data is corrupted")]
    Corrupted,
}

pub type Result<T> = std::result::Result<T, Error>;

/// BLAKE3 hash of a file's contents.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub struct FileId(pub [u8; 32]);

impl FileId {
    pub fn of(data: &[u8]) -> Self {
        FileId(*blake3::hash(data).as_bytes())
    }

    fn file_name(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }
}

#[derive(Serialize, Deserialize)]
struct Stored {
    name: String,
    data: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Exported {
    pub path: PathBuf,
    /// The file type can run code; the UI must warn before opening it.
    pub risky: bool,
}

pub struct Vault {
    dir: PathBuf,
    key: zc_core::crypto::SymmetricKey,
}

impl Vault {
    pub fn open(dir: impl Into<PathBuf>, key: &[u8; KEY_LEN]) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            key: zeroize::Zeroizing::new(*key),
        })
    }

    /// Stores a file. Identical contents are stored once.
    pub fn put(&self, name: &str, data: &[u8]) -> Result<FileId> {
        let id = FileId::of(data);
        let path = self.dir.join(id.file_name());
        if !path.exists() {
            let plain = postcard::to_allocvec(&Stored {
                name: sanitize_filename(name),
                data: data.to_vec(),
            })
            .map_err(|_| Error::Corrupted)?;
            let sealed = crypto::seal(&self.key, &id.0, &plain)?;
            // Write then rename, so a crash never leaves a half-written file.
            let tmp = path.with_extension("part");
            fs::File::create(&tmp)?.write_all(&sealed)?;
            fs::rename(&tmp, &path)?;
        }
        Ok(id)
    }

    /// Returns the stored name and contents, after checking they match the id.
    pub fn get(&self, id: FileId) -> Result<(String, Vec<u8>)> {
        let sealed = match fs::read(self.dir.join(id.file_name())) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Error::NotFound),
            r => r?,
        };
        let plain = crypto::open(&self.key, &id.0, &sealed)?;
        let stored: Stored = postcard::from_bytes(&plain).map_err(|_| Error::Corrupted)?;
        if FileId::of(&stored.data) != id {
            return Err(Error::Corrupted);
        }
        Ok((stored.name, stored.data))
    }

    pub fn contains(&self, id: FileId) -> bool {
        self.dir.join(id.file_name()).exists()
    }

    /// Deletes a stored file; one that isn't there is fine.
    pub fn remove(&self, id: FileId) -> Result<()> {
        match fs::remove_file(self.dir.join(id.file_name())) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Writes the file into `dest_dir` under a safe, non-clashing name.
    pub fn export(&self, id: FileId, dest_dir: &Path) -> Result<Exported> {
        let (name, data) = self.get(id)?;
        let path = unique_path(dest_dir, &name);
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?
            .write_all(&data)?;
        mark_downloaded(&path)?;
        Ok(Exported {
            risky: is_risky(&name),
            path,
        })
    }
}

fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (1..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .expect("unbounded range always yields a free name")
}

/// Windows: add the Mark-of-the-Web, so SmartScreen and Office Protected View
/// treat the file as coming from the internet.
#[cfg(windows)]
fn mark_downloaded(path: &Path) -> io::Result<()> {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    fs::write(PathBuf::from(stream), "[ZoneTransfer]\r\nZoneId=3\r\n")
}

/// Unix: make sure the file is never executable.
#[cfg(unix)]
fn mark_downloaded(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o644))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vault() -> (tempfile::TempDir, Vault) {
        let dir = tempfile::tempdir().unwrap();
        let v = Vault::open(dir.path().join("vault"), &crypto::random_key().unwrap()).unwrap();
        (dir, v)
    }

    #[test]
    fn stored_encrypted_without_extension() {
        let (_d, v) = vault();
        let id = v.put("notes.txt", b"plain secret text").unwrap();
        let files: Vec<_> = fs::read_dir(&v.dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(files.len(), 1);
        assert!(files[0].extension().is_none());
        let raw = fs::read(&files[0]).unwrap();
        assert!(!raw.windows(6).any(|w| w == b"secret"));
        assert_eq!(
            v.get(id).unwrap(),
            ("notes.txt".into(), b"plain secret text".to_vec())
        );
    }

    #[test]
    fn wrong_key_and_tampering_fail() {
        let (d, v) = vault();
        let id = v.put("a", b"data").unwrap();
        let other = Vault::open(d.path().join("vault"), &crypto::random_key().unwrap()).unwrap();
        assert!(other.get(id).is_err());
        let path = v.dir.join(id.file_name());
        let mut raw = fs::read(&path).unwrap();
        *raw.last_mut().unwrap() ^= 1;
        fs::write(&path, raw).unwrap();
        assert!(v.get(id).is_err());
    }

    #[test]
    fn export_sanitizes_and_never_overwrites() {
        let (d, v) = vault();
        let out = d.path().join("out");
        fs::create_dir(&out).unwrap();
        let id = v.put("../../evil.exe", b"MZ").unwrap();
        let first = v.export(id, &out).unwrap();
        assert_eq!(first.path, out.join("evil.exe"));
        assert!(first.risky);
        let second = v.export(id, &out).unwrap();
        assert_eq!(second.path, out.join("evil (1).exe"));
        assert_eq!(fs::read(&first.path).unwrap(), b"MZ");
    }

    #[cfg(windows)]
    #[test]
    fn export_adds_mark_of_the_web() {
        let (d, v) = vault();
        let id = v.put("doc.pdf", b"%PDF").unwrap();
        let exported = v.export(id, d.path()).unwrap();
        let mut ads = exported.path.into_os_string();
        ads.push(":Zone.Identifier");
        assert!(fs::read_to_string(ads).unwrap().contains("ZoneId=3"));
    }
}
