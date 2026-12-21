//! Old chat, moved out of the live history: messages older than three
//! months go into one file per group, in chunks that are compressed and
//! then sealed with the profile's storage key. The live history (and what
//! is synced to others) stays small; the archive can still be read here.

use std::io::Write;
use std::path::{Path, PathBuf};

use zc_chat::Message;
use zc_core::GroupId;
use zc_core::crypto;

use crate::AppResult;

/// Messages older than this leave the live history for the archive.
pub const ARCHIVE_AFTER_SECS: u64 = 90 * 24 * 3600;
const AAD: &[u8] = b"zc-archive-v1";
/// Biggest chunk we'll read back, so a damaged file can't eat all memory.
const MAX_CHUNK: usize = 256 * 1024 * 1024;

pub fn path(dir: &Path, g: GroupId) -> PathBuf {
    let hex: String = g.0.iter().map(|b| format!("{b:02x}")).collect();
    dir.join("archive").join(format!("{hex}.zca"))
}

/// Appends one chunk: [length u32 LE][sealed(deflate(postcard(messages)))].
pub fn append(dir: &Path, key: &[u8; 32], g: GroupId, messages: &[Message]) -> AppResult<()> {
    if messages.is_empty() {
        return Ok(());
    }
    let plain = postcard::to_allocvec(messages)?;
    let packed = miniz_oxide::deflate::compress_to_vec(&plain, 8);
    let sealed = crypto::seal(key, AAD, &packed)?;
    let path = path(dir, g);
    std::fs::create_dir_all(path.parent().ok_or("no archive folder")?)?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    let mut buf = (sealed.len() as u32).to_le_bytes().to_vec();
    buf.extend_from_slice(&sealed);
    f.write_all(&buf)?;
    f.sync_all()?;
    Ok(())
}

/// Everything archived for a group, oldest chunk first. A damaged tail
/// (say, from a crash mid-write) is skipped; what came before still reads.
pub fn read(dir: &Path, key: &[u8; 32], g: GroupId) -> AppResult<Vec<Message>> {
    let bytes = match std::fs::read(path(dir, g)) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    let mut rest = &bytes[..];
    while rest.len() >= 4 {
        let len = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
        if len > MAX_CHUNK || rest.len() < 4 + len {
            break;
        }
        let Ok(packed) = crypto::open(key, AAD, &rest[4..4 + len]) else {
            break;
        };
        let plain = miniz_oxide::inflate::decompress_to_vec_with_limit(&packed, MAX_CHUNK)
            .map_err(|_| "archive chunk won't unpack")?;
        out.extend(postcard::from_bytes::<Vec<Message>>(&plain)?);
        rest = &rest[4 + len..];
    }
    Ok(out)
}

pub fn remove(dir: &Path, g: GroupId) {
    let _ = std::fs::remove_file(path(dir, g));
}

#[cfg(test)]
mod tests {
    use super::*;
    use zc_chat::{ChannelLog, Content};
    use zc_core::Identity;

    #[test]
    fn archives_round_trip_compressed_and_sealed() {
        let dir = tempfile::tempdir().unwrap();
        let key = [7u8; 32];
        let g = GroupId([1; 16]);
        let me = Identity::generate().unwrap();
        let mut log = ChannelLog::new([2; 16]);
        let msgs: Vec<Message> = (0..50)
            .map(|i| {
                log.compose(&me, Content::Text(format!("hello hello hello {i}")), 1000)
                    .unwrap()
            })
            .collect();
        append(dir.path(), &key, g, &msgs[..30]).unwrap();
        append(dir.path(), &key, g, &msgs[30..]).unwrap();
        assert_eq!(read(dir.path(), &key, g).unwrap(), msgs);
        let raw = std::fs::read(path(dir.path(), g)).unwrap();
        // Sealed: no plain text inside; compressed: smaller than postcard.
        assert!(!raw.windows(5).any(|w| w == b"hello"));
        assert!(raw.len() < postcard::to_allocvec(&msgs).unwrap().len());
        // The wrong key reads nothing rather than garbage.
        assert!(read(dir.path(), &[8u8; 32], g).unwrap().is_empty());
        // A torn last chunk is skipped.
        let mut torn = raw.clone();
        torn.truncate(raw.len() - 3);
        std::fs::write(path(dir.path(), g), torn).unwrap();
        assert_eq!(read(dir.path(), &key, g).unwrap(), msgs[..30]);
    }
}
