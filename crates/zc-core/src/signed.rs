//! Signed envelopes: a value plus the author's signature over its encoding.

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{Error, Identity, PeerId, Result};

/// `body` signed by `author`. The signature covers a domain label too, so a
/// signature made for one kind of message can't be replayed as another.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signed<T> {
    pub body: T,
    pub author: PeerId,
    #[serde(with = "sig_bytes")]
    pub signature: [u8; 64],
}

fn signing_bytes<T: Serialize>(domain: &str, body: &T) -> Result<Vec<u8>> {
    let mut out = domain.as_bytes().to_vec();
    out.push(0);
    postcard::to_extend(body, out).map_err(|_| Error::Format)
}

impl<T: Serialize + DeserializeOwned> Signed<T> {
    pub fn sign(identity: &Identity, domain: &str, body: T) -> Result<Self> {
        let signature = identity.sign(&signing_bytes(domain, &body)?);
        Ok(Self {
            body,
            author: identity.peer_id(),
            signature,
        })
    }

    pub fn verify(&self, domain: &str) -> Result<&T> {
        self.author
            .verify(&signing_bytes(domain, &self.body)?, &self.signature)?;
        Ok(&self.body)
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        postcard::to_allocvec(self).map_err(|_| Error::Format)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        postcard::from_bytes(bytes).map_err(|_| Error::Format)
    }
}

mod sig_bytes {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(sig: &[u8; 64], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(sig)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 64], D::Error> {
        let bytes: &[u8] = Deserialize::deserialize(d)?;
        bytes.try_into().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_checks_author_body_and_domain() {
        let id = Identity::generate().unwrap();
        let signed = Signed::sign(&id, "test", 42u32).unwrap();
        assert_eq!(*signed.verify("test").unwrap(), 42);
        assert!(signed.verify("other").is_err());

        let mut forged = signed.clone();
        forged.body = 43;
        assert!(forged.verify("test").is_err());

        let roundtrip = Signed::<u32>::from_bytes(&signed.to_bytes().unwrap()).unwrap();
        assert_eq!(roundtrip, signed);
    }
}
