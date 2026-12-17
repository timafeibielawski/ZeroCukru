//! Symmetric encryption helpers shared by identity backups and the file vault.
//!
//! Format of a sealed blob: `nonce (24) || ciphertext+tag`. Passphrase blobs add
//! a header `magic (4) || salt (16)` in front.

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce, aead::Aead};
use zeroize::Zeroizing;

use crate::{Error, Result};

pub const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 24;
const SALT_LEN: usize = 16;
const PASSPHRASE_MAGIC: &[u8; 4] = b"ZCP1";

/// A 256-bit symmetric key, wiped from memory on drop.
pub type SymmetricKey = Zeroizing<[u8; KEY_LEN]>;

pub fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0u8; N];
    getrandom::fill(&mut out).map_err(|_| Error::Random)?;
    Ok(out)
}

pub fn random_key() -> Result<SymmetricKey> {
    Ok(Zeroizing::new(random_bytes()?))
}

/// Encrypts with a fresh random nonce. `aad` is authenticated but not encrypted,
/// and binds the ciphertext to its context (e.g. a file hash).
pub fn seal(key: &[u8; KEY_LEN], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
    let cipher = XChaCha20Poly1305::new(&(*key).into());
    let nonce: [u8; NONCE_LEN] = random_bytes()?;
    let ct = cipher
        .encrypt(
            &XNonce::from(nonce),
            chacha20poly1305::aead::Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| Error::Decrypt)?;
    let mut out = Vec::with_capacity(NONCE_LEN + ct.len());
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ct);
    Ok(out)
}

pub fn open(key: &[u8; KEY_LEN], aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
    if sealed.len() < NONCE_LEN {
        return Err(Error::Format);
    }
    let (nonce, ct) = sealed.split_at(NONCE_LEN);
    let nonce: [u8; NONCE_LEN] = nonce.try_into().map_err(|_| Error::Format)?;
    XChaCha20Poly1305::new(&(*key).into())
        .decrypt(
            &XNonce::from(nonce),
            chacha20poly1305::aead::Payload { msg: ct, aad },
        )
        .map_err(|_| Error::Decrypt)
}

/// Argon2id with OWASP-recommended parameters (19 MiB, 2 passes): slow enough to
/// resist brute force of a stolen backup, fast enough to unlock interactively.
fn derive_key(passphrase: &str, salt: &[u8]) -> Result<SymmetricKey> {
    let params = Params::new(19 * 1024, 2, 1, Some(KEY_LEN)).map_err(|_| Error::Format)?;
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), salt, key.as_mut())
        .map_err(|_| Error::Format)?;
    Ok(key)
}

pub fn seal_with_passphrase(passphrase: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
    let salt: [u8; SALT_LEN] = random_bytes()?;
    let key = derive_key(passphrase, &salt)?;
    let mut out = Vec::new();
    out.extend_from_slice(PASSPHRASE_MAGIC);
    out.extend_from_slice(&salt);
    out.extend_from_slice(&seal(&key, PASSPHRASE_MAGIC, plaintext)?);
    Ok(out)
}

pub fn open_with_passphrase(passphrase: &str, data: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let header = PASSPHRASE_MAGIC.len() + SALT_LEN;
    if data.len() < header || &data[..4] != PASSPHRASE_MAGIC {
        return Err(Error::Format);
    }
    let key = derive_key(passphrase, &data[4..header])?;
    open(&key, PASSPHRASE_MAGIC, &data[header..]).map(Zeroizing::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_roundtrip_and_aad_binding() {
        let key = random_key().unwrap();
        let sealed = seal(&key, b"ctx", b"hello").unwrap();
        assert_eq!(open(&key, b"ctx", &sealed).unwrap(), b"hello");
        assert!(open(&key, b"other", &sealed).is_err());
    }

    #[test]
    fn tampering_is_detected() {
        let key = random_key().unwrap();
        let mut sealed = seal(&key, b"", b"hello").unwrap();
        *sealed.last_mut().unwrap() ^= 1;
        assert!(open(&key, b"", &sealed).is_err());
    }

    #[test]
    fn passphrase_roundtrip() {
        let sealed = seal_with_passphrase("correct horse", b"secret").unwrap();
        assert_eq!(
            &*open_with_passphrase("correct horse", &sealed).unwrap(),
            b"secret"
        );
        assert!(open_with_passphrase("wrong", &sealed).is_err());
    }
}
