//! Invite tickets (DESIGN §5.4). A ticket is a signed, expiring token that a
//! group vote has approved. The joiner presents it to any online member.

use base64ct::{Base64UrlUnpadded, Encoding};
use serde::{Deserialize, Serialize};

use crate::signed::Signed;
use crate::{Error, GroupId, Identity, Result};

const DOMAIN: &str = "zc-invite-v1";
const PREFIX: &str = "zc1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteBody {
    pub group: GroupId,
    pub token: [u8; 16],
    pub expires_unix: u64,
    /// How to reach the inviter, filled in by the network layer.
    pub addr: Vec<u8>,
}

pub type Invite = Signed<InviteBody>;

pub fn create(
    identity: &Identity,
    group: GroupId,
    token: [u8; 16],
    expires_unix: u64,
    addr: Vec<u8>,
) -> Result<Invite> {
    Signed::sign(
        identity,
        DOMAIN,
        InviteBody {
            group,
            token,
            expires_unix,
            addr,
        },
    )
}

/// Text form to paste into chat or a QR code: `zc1<base64url>`.
pub fn encode(invite: &Invite) -> Result<String> {
    Ok(format!(
        "{PREFIX}{}",
        Base64UrlUnpadded::encode_string(&invite.to_bytes()?)
    ))
}

/// The ticket in `text`, which may have words around it.
pub fn find(text: &str) -> Option<String> {
    let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    text.split(|c| !part(c))
        .find(|w| w.starts_with(PREFIX) && w.len() > 100)
        .map(str::to_string)
}

/// Parses and verifies a ticket. Checking the token was approved by vote is
/// up to the member who receives it.
pub fn decode(text: &str, now: u64) -> Result<Invite> {
    let b64 = text.trim().strip_prefix(PREFIX).ok_or(Error::Format)?;
    let bytes = Base64UrlUnpadded::decode_vec(b64).map_err(|_| Error::Format)?;
    let invite = Invite::from_bytes(&bytes)?;
    let body = invite.verify(DOMAIN)?;
    if now > body.expires_unix {
        return Err(Error::Expired);
    }
    Ok(invite)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_expiry() {
        let id = Identity::generate().unwrap();
        let inv = create(&id, GroupId([7; 16]), [1; 16], 100, b"addr".to_vec()).unwrap();
        let text = encode(&inv).unwrap();
        assert!(text.starts_with("zc1"));
        assert_eq!(decode(&text, 50).unwrap(), inv);
        assert!(matches!(decode(&text, 101), Err(Error::Expired)));
        assert!(decode("zc1garbage", 0).is_err());
    }
}
