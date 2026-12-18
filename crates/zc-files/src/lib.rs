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

/// Files travel and are stored in pieces of this size (the last one may be
/// shorter). Each piece is sealed on its own, so one can be read, sent or
/// checked without touching the rest of the file.
pub const PIECE: usize = 1 << 20;
/// What sealing adds to a piece: the nonce and the tag.
const SEALED_EXTRA: usize = 24 + 16;
/// Marks the piece format; files without it are whole-file sealed (1.0.6
/// and older) and are converted the first time they are read in pieces.
const MAGIC: &[u8; 4] = b"ZCV2";
/// Largest sealed piece list we accept (32 bytes a piece: ~64 GB of file).
const MAX_HEADER: usize = 2 << 20;

/// A file's name, size and the hash of every piece: enough to fetch the
/// pieces from anyone and check each one as it arrives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub name: String,
    pub size: u64,
    pub pieces: Vec<[u8; 32]>,
}

impl Manifest {
    fn build(name: &str, size: u64) -> Self {
        Self {
            name: sanitize_filename(name),
            size,
            pieces: Vec::with_capacity(pieces_for(size)),
        }
    }

    pub fn count(&self) -> usize {
        self.pieces.len()
    }

    /// Bytes in piece `i`.
    pub fn piece_len(&self, i: usize) -> usize {
        let start = i as u64 * PIECE as u64;
        (self.size.saturating_sub(start)).min(PIECE as u64) as usize
    }

    /// The piece list has the right shape for the size (it says nothing of
    /// whether the hashes are right: the finished file's id checks that).
    pub fn fits(&self, size: u64) -> bool {
        self.size == size && self.pieces.len() == pieces_for(size)
    }

    /// Whether `data` is piece `i`.
    pub fn check(&self, i: usize, data: &[u8]) -> bool {
        i < self.pieces.len()
            && data.len() == self.piece_len(i)
            && *blake3::hash(data).as_bytes() == self.pieces[i]
    }
}

pub fn pieces_for(size: u64) -> usize {
    (size.div_ceil(PIECE as u64) as usize).max(1)
}

fn piece_aad(id: FileId, i: usize) -> [u8; 40] {
    let mut aad = [0u8; 40];
    aad[..32].copy_from_slice(&id.0);
    aad[32..].copy_from_slice(&(i as u64).to_le_bytes());
    aad
}

fn read_full(r: &mut impl io::Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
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

    fn path(&self, id: FileId) -> PathBuf {
        self.dir.join(id.file_name())
    }

    /// Stores a file. Identical contents are stored once.
    pub fn put(&self, name: &str, data: &[u8]) -> Result<FileId> {
        self.put_reader(name, || Ok(io::Cursor::new(data)))
    }

    /// Stores a file from disk a piece at a time, so a big file never has
    /// to fit in memory.
    pub fn put_path(&self, name: &str, path: &Path) -> Result<FileId> {
        self.put_reader(name, || Ok(io::BufReader::new(fs::File::open(path)?)))
    }

    /// Two passes over `open()`: the first finds the id and piece hashes,
    /// the second seals the pieces.
    fn put_reader<R: io::Read>(&self, name: &str, open: impl Fn() -> Result<R>) -> Result<FileId> {
        let mut whole = blake3::Hasher::new();
        let mut size = 0u64;
        let mut hashes = vec![];
        let mut buf = vec![0u8; PIECE];
        let mut r = open()?;
        loop {
            let n = read_full(&mut r, &mut buf)?;
            if n == 0 && !hashes.is_empty() {
                break;
            }
            whole.update(&buf[..n]);
            hashes.push(*blake3::hash(&buf[..n]).as_bytes());
            size += n as u64;
            if n < PIECE {
                break;
            }
        }
        let id = FileId(*whole.finalize().as_bytes());
        if self.contains(id) {
            return Ok(id);
        }
        let mut manifest = Manifest::build(name, size);
        manifest.pieces = hashes;
        let mut r = open()?;
        self.write_file(id, &manifest, |i| {
            let n = read_full(&mut r, &mut buf[..manifest.piece_len(i)])?;
            let data = &buf[..n];
            if !manifest.check(i, data) {
                // The file changed between the two passes.
                return Err(Error::Corrupted);
            }
            Ok(crypto::seal(&self.key, &piece_aad(id, i), data)?)
        })?;
        Ok(id)
    }

    /// Writes the piece format: magic, sealed piece list, sealed pieces.
    /// Write then rename, so a crash never leaves a half-written file.
    fn write_file(
        &self,
        id: FileId,
        manifest: &Manifest,
        mut sealed_piece: impl FnMut(usize) -> Result<Vec<u8>>,
    ) -> Result<()> {
        let path = self.path(id);
        let tmp = path.with_extension("part");
        let result = (|| {
            let mut out = io::BufWriter::new(fs::File::create(&tmp)?);
            let header = postcard::to_allocvec(manifest).map_err(|_| Error::Corrupted)?;
            let header = crypto::seal(&self.key, &id.0, &header)?;
            out.write_all(MAGIC)?;
            out.write_all(&(header.len() as u32).to_le_bytes())?;
            out.write_all(&header)?;
            for i in 0..manifest.count() {
                let sealed = sealed_piece(i)?;
                if sealed.len() != manifest.piece_len(i) + SEALED_EXTRA {
                    return Err(Error::Corrupted);
                }
                out.write_all(&sealed)?;
            }
            out.into_inner().map_err(|e| e.into_error())?.sync_all()?;
            Ok(())
        })();
        match result {
            Ok(()) => Ok(fs::rename(&tmp, &path)?),
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                Err(e)
            }
        }
    }

    /// The piece list and where the pieces start in the file. Converts a
    /// file stored whole by an older version first.
    fn header(&self, id: FileId) -> Result<(Manifest, u64)> {
        let mut f = match fs::File::open(self.path(id)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(Error::NotFound),
            r => r?,
        };
        let mut head = [0u8; 8];
        if read_full(&mut f, &mut head)? < 8 || &head[..4] != MAGIC {
            drop(f);
            self.convert(id)?;
            return self.header(id);
        }
        let len = u32::from_le_bytes(head[4..].try_into().expect("4 bytes")) as usize;
        if len > MAX_HEADER {
            return Err(Error::Corrupted);
        }
        let mut sealed = vec![0u8; len];
        io::Read::read_exact(&mut f, &mut sealed)?;
        let plain = crypto::open(&self.key, &id.0, &sealed)?;
        let m: Manifest = postcard::from_bytes(&plain).map_err(|_| Error::Corrupted)?;
        if !m.fits(m.size) {
            return Err(Error::Corrupted);
        }
        Ok((m, 8 + len as u64))
    }

    /// Rewrites a whole-file sealed file (1.0.6 and older) in pieces.
    fn convert(&self, id: FileId) -> Result<()> {
        let sealed = fs::read(self.path(id))?;
        let plain = crypto::open(&self.key, &id.0, &sealed)?;
        let stored: Stored = postcard::from_bytes(&plain).map_err(|_| Error::Corrupted)?;
        if FileId::of(&stored.data) != id {
            return Err(Error::Corrupted);
        }
        let mut m = Manifest::build(&stored.name, stored.data.len() as u64);
        m.pieces = (0..pieces_for(m.size))
            .map(|i| {
                let at = i * PIECE;
                *blake3::hash(&stored.data[at..at + m.piece_len(i)]).as_bytes()
            })
            .collect();
        self.write_file(id, &m, |i| {
            let at = i * PIECE;
            Ok(crypto::seal(
                &self.key,
                &piece_aad(id, i),
                &stored.data[at..at + m.piece_len(i)],
            )?)
        })
    }

    /// The file's name, size and piece hashes.
    pub fn manifest(&self, id: FileId) -> Result<Manifest> {
        Ok(self.header(id)?.0)
    }

    /// Piece `i` of a stored file, checked against its hash.
    pub fn piece(&self, id: FileId, i: usize) -> Result<Vec<u8>> {
        let (m, start) = self.header(id)?;
        self.read_piece(id, &m, start, i)
    }

    fn read_piece(&self, id: FileId, m: &Manifest, start: u64, i: usize) -> Result<Vec<u8>> {
        use std::io::{Read, Seek, SeekFrom};
        if i >= m.count() {
            return Err(Error::NotFound);
        }
        let mut f = fs::File::open(self.path(id))?;
        f.seek(SeekFrom::Start(start + (i * (PIECE + SEALED_EXTRA)) as u64))?;
        let mut sealed = vec![0u8; m.piece_len(i) + SEALED_EXTRA];
        f.read_exact(&mut sealed)?;
        let data = crypto::open(&self.key, &piece_aad(id, i), &sealed)?;
        if !m.check(i, &data) {
            return Err(Error::Corrupted);
        }
        Ok(data)
    }

    /// Returns the stored name and contents, after checking they match the id.
    pub fn get(&self, id: FileId) -> Result<(String, Vec<u8>)> {
        let (m, start) = self.header(id)?;
        let mut data = Vec::with_capacity(m.size as usize);
        for i in 0..m.count() {
            data.extend_from_slice(&self.read_piece(id, &m, start, i)?);
        }
        if FileId::of(&data) != id {
            return Err(Error::Corrupted);
        }
        Ok((m.name, data))
    }

    pub fn contains(&self, id: FileId) -> bool {
        self.path(id).exists()
    }

    /// Deletes a stored file and any half-downloaded copy; one that isn't
    /// there is fine.
    pub fn remove(&self, id: FileId) -> Result<()> {
        self.discard_partial(id)?;
        match fs::remove_file(self.path(id)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Writes the file into `dest_dir` under a safe, non-clashing name, a
    /// piece at a time, checking the whole file's id as it goes.
    pub fn export(&self, id: FileId, dest_dir: &Path) -> Result<Exported> {
        let (m, start) = self.header(id)?;
        let path = unique_path(dest_dir, &m.name);
        let result = (|| {
            let mut out = io::BufWriter::new(
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)?,
            );
            let mut whole = blake3::Hasher::new();
            for i in 0..m.count() {
                let data = self.read_piece(id, &m, start, i)?;
                whole.update(&data);
                out.write_all(&data)?;
            }
            out.flush()?;
            if *whole.finalize().as_bytes() != id.0 {
                return Err(Error::Corrupted);
            }
            Ok(())
        })();
        if let Err(e) = result {
            let _ = fs::remove_file(&path);
            return Err(e);
        }
        mark_downloaded(&path)?;
        Ok(Exported {
            risky: is_risky(&m.name),
            path,
        })
    }

    // ---- downloads in progress ----------------------------------------

    fn partial_dir(&self, id: FileId) -> PathBuf {
        self.dir.join("partial").join(id.file_name())
    }

    /// Remembers a download's piece list, so it can resume after a restart.
    pub fn start_partial(&self, id: FileId, m: &Manifest) -> Result<()> {
        let dir = self.partial_dir(id);
        fs::create_dir_all(&dir)?;
        let plain = postcard::to_allocvec(m).map_err(|_| Error::Corrupted)?;
        let sealed = crypto::seal(&self.key, &id.0, &plain)?;
        let tmp = dir.join("manifest.part");
        fs::write(&tmp, sealed)?;
        fs::rename(tmp, dir.join("manifest"))?;
        Ok(())
    }

    /// The piece list of a download already under way.
    pub fn partial_manifest(&self, id: FileId) -> Option<Manifest> {
        let sealed = fs::read(self.partial_dir(id).join("manifest")).ok()?;
        let plain = crypto::open(&self.key, &id.0, &sealed).ok()?;
        postcard::from_bytes(&plain).ok()
    }

    /// Keeps a downloaded piece (already checked against the manifest).
    pub fn put_piece(&self, id: FileId, i: usize, data: &[u8]) -> Result<()> {
        let dir = self.partial_dir(id);
        let sealed = crypto::seal(&self.key, &piece_aad(id, i), data)?;
        let tmp = dir.join(format!("{i}.part"));
        fs::write(&tmp, sealed)?;
        fs::rename(tmp, dir.join(i.to_string()))?;
        Ok(())
    }

    /// Which pieces of a download we already have.
    pub fn have(&self, id: FileId, m: &Manifest) -> Vec<bool> {
        let dir = self.partial_dir(id);
        (0..m.count())
            .map(|i| {
                fs::metadata(dir.join(i.to_string()))
                    .is_ok_and(|md| md.len() as usize == m.piece_len(i) + SEALED_EXTRA)
            })
            .collect()
    }

    /// Joins a download's pieces into a stored file and checks the whole
    /// file against its id. If it doesn't match, the piece list was wrong:
    /// the download is thrown away.
    pub fn finish_partial(&self, id: FileId) -> Result<()> {
        let m = self.partial_manifest(id).ok_or(Error::NotFound)?;
        let dir = self.partial_dir(id);
        let mut whole = blake3::Hasher::new();
        for i in 0..m.count() {
            let sealed = fs::read(dir.join(i.to_string()))?;
            let data = crypto::open(&self.key, &piece_aad(id, i), &sealed)?;
            if !m.check(i, &data) {
                let _ = fs::remove_file(dir.join(i.to_string()));
                return Err(Error::Corrupted);
            }
            whole.update(&data);
        }
        if *whole.finalize().as_bytes() != id.0 {
            self.discard_partial(id)?;
            return Err(Error::Corrupted);
        }
        // Pieces are sealed the same way in both places: copy them as is.
        self.write_file(id, &m, |i| Ok(fs::read(dir.join(i.to_string()))?))?;
        self.discard_partial(id)
    }

    pub fn discard_partial(&self, id: FileId) -> Result<()> {
        match fs::remove_dir_all(self.partial_dir(id)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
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

    fn big(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 31 % 251) as u8).collect()
    }

    #[test]
    fn pieces_round_trip_and_check() {
        let (_d, v) = vault();
        let data = big(PIECE * 2 + 1234);
        let id = v.put("big.bin", &data).unwrap();
        assert_eq!(id, FileId::of(&data));
        let m = v.manifest(id).unwrap();
        assert_eq!((m.count(), m.size), (3, data.len() as u64));
        assert_eq!(v.piece(id, 1).unwrap(), &data[PIECE..PIECE * 2]);
        assert_eq!(v.piece(id, 2).unwrap(), &data[PIECE * 2..]);
        assert!(v.piece(id, 3).is_err());
        assert_eq!(v.get(id).unwrap().1, data);
    }

    #[test]
    fn put_path_matches_put() {
        let (d, v) = vault();
        let data = big(PIECE + 7);
        let path = d.path().join("in.bin");
        fs::write(&path, &data).unwrap();
        let id = v.put_path("in.bin", &path).unwrap();
        assert_eq!(id, FileId::of(&data));
        assert_eq!(v.get(id).unwrap(), ("in.bin".into(), data));
    }

    #[test]
    fn empty_file_is_one_empty_piece() {
        let (_d, v) = vault();
        let id = v.put("empty", b"").unwrap();
        assert_eq!(v.manifest(id).unwrap().count(), 1);
        assert_eq!(v.get(id).unwrap().1, b"");
    }

    #[test]
    fn old_whole_files_are_converted() {
        let (_d, v) = vault();
        let data = big(PIECE + 10);
        let id = FileId::of(&data);
        let plain = postcard::to_allocvec(&Stored {
            name: "old.bin".into(),
            data: data.clone(),
        })
        .unwrap();
        fs::write(v.path(id), crypto::seal(&v.key, &id.0, &plain).unwrap()).unwrap();
        assert_eq!(v.piece(id, 1).unwrap(), &data[PIECE..]);
        assert_eq!(v.get(id).unwrap(), ("old.bin".into(), data));
        assert_eq!(&fs::read(v.path(id)).unwrap()[..4], MAGIC);
    }

    #[test]
    fn download_resumes_and_checks_the_whole() {
        let (_d, seeder) = vault();
        let (_e, v) = vault();
        let data = big(PIECE * 3 + 5);
        let id = seeder.put("f.bin", &data).unwrap();
        let m = seeder.manifest(id).unwrap();
        v.start_partial(id, &m).unwrap();
        // Two pieces, then a "restart": the download knows what it has.
        for i in [0, 2] {
            v.put_piece(id, i, &seeder.piece(id, i).unwrap()).unwrap();
        }
        let m2 = v.partial_manifest(id).unwrap();
        assert_eq!(v.have(id, &m2), vec![true, false, true, false]);
        assert!(!m2.check(1, &seeder.piece(id, 3).unwrap()));
        for i in [1, 3] {
            v.put_piece(id, i, &seeder.piece(id, i).unwrap()).unwrap();
        }
        v.finish_partial(id).unwrap();
        assert_eq!(v.get(id).unwrap().1, data);
        assert!(v.partial_manifest(id).is_none());
    }

    #[test]
    fn a_lying_piece_list_is_thrown_away() {
        let (_d, v) = vault();
        let data = big(100);
        let id = FileId::of(&data);
        let other = big(101);
        let liar = Manifest {
            name: "x".into(),
            size: 101,
            pieces: vec![*blake3::hash(&other).as_bytes()],
        };
        v.start_partial(id, &liar).unwrap();
        v.put_piece(id, 0, &other).unwrap();
        assert!(v.finish_partial(id).is_err());
        assert!(!v.contains(id));
        assert!(v.partial_manifest(id).is_none());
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
