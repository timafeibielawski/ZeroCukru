//! Short invite codes such as `K7QM-2XPD-9RTA` (DESIGN §4.3). The code itself
//! holds no invite: it opens one, published sealed under a key only the code
//! gives.

use argon2::{Algorithm, Argon2, Params, Version};
use base64ct::{Base64UrlUnpadded, Encoding};
use zeroize::Zeroizing;

use crate::crypto::{self, SymmetricKey};
use crate::invite::{Invite, InviteBody};
use crate::{Error, GroupId, PeerId, Result};

/// No I, L, O or U: they read as other characters (Crockford's base 32).
const LETTERS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// The last one checks the others.
const LEN: usize = 12;
/// The same for everyone, as the code is all the other side has. Codes are
/// random, so there is no table of likely ones to prepare.
const SALT: &[u8] = b"zerocukru-invite-code-1";
const AAD: &[u8] = b"zc-invite-code-1";
const PACKED: usize = 16 + 16 + 8 + 32 + 64;

fn check(first: &[u8]) -> u8 {
    LETTERS[usize::from(blake3::hash(first).as_bytes()[0] % 32)]
}

fn dashed(c: &[u8]) -> String {
    let parts: Vec<_> = c.chunks(4).map(String::from_utf8_lossy).collect();
    parts.join("-")
}

/// A new random code: 55 bits, and a check character.
pub fn generate() -> Result<String> {
    let random: [u8; LEN - 1] = crypto::random_bytes()?;
    let mut c = random.map(|b| LETTERS[usize::from(b % 32)]).to_vec();
    c.push(check(&c));
    Ok(dashed(&c))
}

/// The code `text` is, however it was typed: small letters, no dashes, O for
/// zero. None if it is none, or has a typo.
pub fn parse(text: &str) -> Option<String> {
    let mut c = Vec::with_capacity(LEN);
    for ch in text.trim().chars().filter(|c| !matches!(c, '-' | ' ')) {
        let ch = match ch.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            ch => ch,
        };
        let b = u8::try_from(ch).ok().filter(|b| LETTERS.contains(b))?;
        if c.len() == LEN {
            return None;
        }
        c.push(b);
    }
    (c.len() == LEN && check(&c[..LEN - 1]) == c[LEN - 1]).then(|| dashed(&c))
}

/// What a code opens.
pub struct Keys {
    /// Signs the record the invite lies in, and so says where it is.
    pub place: SymmetricKey,
    seal: SymmetricKey,
}

/// Slow on purpose (as for passwords), so that nobody who sees the records
/// can try codes until one fits.
pub fn keys(code: &str) -> Result<Keys> {
    let code = parse(code).ok_or(Error::Format)?;
    let params = Params::new(64 * 1024, 3, 1, Some(32)).map_err(|_| Error::Format)?;
    let mut root = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(code.as_bytes(), SALT, root.as_mut())
        .map_err(|_| Error::Format)?;
    let derive = |what| Zeroizing::new(blake3::derive_key(what, root.as_ref()));
    Ok(Keys {
        place: derive("zerocukru 2026 invite code place"),
        seal: derive("zerocukru 2026 invite code seal"),
    })
}

/// `invite` as sealed text of 235 characters. It has to fit a record of 245,
/// so the inviter's address stays out: their key is enough to find them.
pub fn seal(keys: &Keys, invite: &Invite) -> Result<String> {
    let mut out = Zeroizing::new(Vec::with_capacity(PACKED));
    out.extend_from_slice(&invite.body.group.0);
    out.extend_from_slice(&invite.body.token);
    out.extend_from_slice(&invite.body.expires_unix.to_be_bytes());
    out.extend_from_slice(&invite.author.0);
    out.extend_from_slice(&invite.signature);
    let sealed = crypto::seal(&keys.seal, AAD, &out)?;
    Ok(Base64UrlUnpadded::encode_string(&sealed))
}

/// Opens what [`seal`] made. `addr` gives the address the invite was signed
/// with, from its author. The signature is for [`crate::invite::decode`].
pub fn open(keys: &Keys, text: &str, addr: impl Fn(PeerId) -> Vec<u8>) -> Result<Invite> {
    let sealed = Base64UrlUnpadded::decode_vec(text).map_err(|_| Error::Format)?;
    let plain = crypto::open(&keys.seal, AAD, &sealed)?;
    if plain.len() != PACKED {
        return Err(Error::Format);
    }
    fn take<const N: usize>(rest: &mut &[u8]) -> Result<[u8; N]> {
        let (first, others) = rest.split_first_chunk().ok_or(Error::Format)?;
        *rest = others;
        Ok(*first)
    }
    let mut rest = plain.as_slice();
    let group = GroupId(take(&mut rest)?);
    let token = take(&mut rest)?;
    let expires_unix = u64::from_be_bytes(take(&mut rest)?);
    let author = PeerId(take(&mut rest)?);
    Ok(Invite {
        body: InviteBody {
            group,
            token,
            expires_unix,
            addr: addr(author),
        },
        author,
        signature: take(&mut rest)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Identity, invite};

    #[test]
    fn codes_are_read_however_they_are_typed() {
        for _ in 0..200 {
            let code = generate().unwrap();
            assert_eq!(code.len(), 14);
            assert_eq!(parse(&code).as_ref(), Some(&code));
            let typed = code.to_lowercase().replace('-', " ").replace('0', "o");
            assert_eq!(parse(&typed).as_ref(), Some(&code), "{typed}");
            assert!(parse(&code[..13]).is_none());
            assert!(parse(&format!("{code}7")).is_none());
        }
        for no in ["", "zc1abc", "hello there", "ÄÖÜÄÖÜÄÖÜÄÖÜ"] {
            assert!(parse(no).is_none(), "{no}");
        }
        // Most typos are caught by the check character.
        let code = generate().unwrap().replace('-', "");
        let caught = LETTERS
            .iter()
            .filter(|l| **l != code.as_bytes()[0])
            .filter(|l| parse(&format!("{}{}", **l as char, &code[1..])).is_none())
            .count();
        assert!(caught > 22, "{caught} of 31");
    }

    #[test]
    fn a_code_opens_its_invite_and_no_other() {
        let id = Identity::generate().unwrap();
        let addr = |p: PeerId| p.0.to_vec();
        let inv = invite::create(&id, GroupId([7; 16]), [1; 16], 100, addr(id.peer_id())).unwrap();
        let k = keys(&generate().unwrap()).unwrap();
        let text = seal(&k, &inv).unwrap();
        assert_eq!(text.len(), 235);
        let back = open(&k, &text, addr).unwrap();
        assert_eq!(back, inv);
        // Still a whole, signed invite, also in its long form.
        assert_eq!(
            invite::decode(&invite::encode(&back).unwrap(), 50).unwrap(),
            inv
        );
        let other = keys(&generate().unwrap()).unwrap();
        assert!(open(&other, &text, addr).is_err());
        assert!(open(&k, &text[..200], addr).is_err());
        assert_ne!(*k.place, *other.place);
    }
}
