//! End-to-end encrypted groups using MLS (RFC 9420). See DESIGN §5.1.
//!
//! The MLS signature key is the identity key itself, and the credential holds
//! the same public key, so a group member's leaf proves which [`PeerId`] it is.

use std::collections::HashMap;

use openmls::prelude::tls_codec::Deserialize as _;
use openmls::prelude::{
    BasicCredential, Ciphersuite, CredentialWithKey, GroupId as MlsGroupId, KeyPackage, MlsGroup,
    MlsGroupCreateConfig, MlsGroupJoinConfig, MlsMessageBodyIn, MlsMessageIn, MlsMessageOut,
    ProcessedMessageContent, ProtocolVersion, Sender, SenderRatchetConfiguration, StagedWelcome,
};
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::{MemoryStorage, RustCrypto};
use openmls_traits::{OpenMlsProvider, types::SignatureScheme};
use serde::{Deserialize, Serialize};

use crate::crypto::{self, KEY_LEN, random_bytes};
use crate::{Error, Identity, PeerId, Result};

/// Messages from a few epochs back still decrypt, so a message that arrives
/// just after a membership change isn't lost. Older keys are deleted.
const MAX_PAST_EPOCHS: usize = 3;

/// How far a message may fall behind later ones and still be read. Each
/// travels on its own, so one lost packet lets dozens past; OpenMLS allows 5.
/// The keys of the ones still missing are kept that long.
const MAX_BEHIND: u32 = 256;
const MAX_AHEAD: u32 = 1000;

const CIPHERSUITE: Ciphersuite = Ciphersuite::MLS_128_DHKEMX25519_CHACHA20POLY1305_SHA256_Ed25519;

/// Identifies one group (a set of channels, or a 1-on-1 mail conversation).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub struct GroupId(pub [u8; 16]);

impl GroupId {
    fn to_mls(self) -> MlsGroupId {
        MlsGroupId::from_slice(&self.0)
    }
    fn from_mls(id: &MlsGroupId) -> Result<Self> {
        Ok(GroupId(
            id.as_slice().try_into().map_err(|_| Error::Format)?,
        ))
    }
}

/// What an incoming group message turned out to be.
#[derive(Debug, PartialEq, Eq)]
pub enum Incoming {
    /// Decrypted application data from a verified member.
    Message { sender: PeerId, data: Vec<u8> },
    /// A commit changed the member list or keys; it has been applied.
    MembershipChanged,
    /// A commit removed us from the group.
    Removed,
}

#[derive(Default)]
struct Provider {
    crypto: RustCrypto,
    storage: MemoryStorage,
}

impl OpenMlsProvider for Provider {
    type CryptoProvider = RustCrypto;
    type RandProvider = RustCrypto;
    type StorageProvider = MemoryStorage;
    fn storage(&self) -> &MemoryStorage {
        &self.storage
    }
    fn crypto(&self) -> &RustCrypto {
        &self.crypto
    }
    fn rand(&self) -> &RustCrypto {
        &self.crypto
    }
}

/// Holds this peer's MLS state for all groups it belongs to.
pub struct MlsClient {
    peer: PeerId,
    provider: Provider,
    signer: SignatureKeyPair,
    credential: CredentialWithKey,
    groups: HashMap<GroupId, MlsGroup>,
}

fn mls_err(e: impl std::fmt::Display) -> Error {
    Error::Mls(e.to_string())
}

/// Accept a credential only if it names the same key that signs for it, so a
/// member cannot claim another peer's identity.
fn peer_from_credential(credential: &[u8], signature_key: &[u8]) -> Result<PeerId> {
    if credential != signature_key {
        return Err(Error::Mls("credential does not match signature key".into()));
    }
    Ok(PeerId(credential.try_into().map_err(|_| Error::Format)?))
}

fn create_config() -> MlsGroupCreateConfig {
    MlsGroupCreateConfig::builder()
        .ciphersuite(CIPHERSUITE)
        .use_ratchet_tree_extension(true)
        .max_past_epochs(MAX_PAST_EPOCHS)
        .sender_ratchet_configuration(SenderRatchetConfiguration::new(MAX_BEHIND, MAX_AHEAD))
        .build()
}

fn join_config() -> MlsGroupJoinConfig {
    MlsGroupJoinConfig::builder()
        .use_ratchet_tree_extension(true)
        .max_past_epochs(MAX_PAST_EPOCHS)
        .sender_ratchet_configuration(SenderRatchetConfiguration::new(MAX_BEHIND, MAX_AHEAD))
        .build()
}

impl MlsClient {
    pub fn new(identity: &Identity) -> Result<Self> {
        Self::with_storage(identity, MemoryStorage::default())
    }

    fn with_storage(identity: &Identity, storage: MemoryStorage) -> Result<Self> {
        let peer = identity.peer_id();
        let signer = SignatureKeyPair::from_raw(
            SignatureScheme::ED25519,
            identity.secret().to_vec(),
            peer.0.to_vec(),
        );
        let credential = CredentialWithKey {
            credential: BasicCredential::new(peer.0.to_vec()).into(),
            signature_key: peer.0.to_vec().into(),
        };
        let provider = Provider {
            crypto: RustCrypto::default(),
            storage,
        };
        signer.store(provider.storage()).map_err(mls_err)?;
        Ok(Self {
            peer,
            provider,
            signer,
            credential,
            groups: HashMap::new(),
        })
    }

    pub fn peer_id(&self) -> PeerId {
        self.peer
    }

    /// A single-use key package that lets someone add us to a group.
    pub fn key_package(&self) -> Result<Vec<u8>> {
        let bundle = KeyPackage::builder()
            .build(
                CIPHERSUITE,
                &self.provider,
                &self.signer,
                self.credential.clone(),
            )
            .map_err(mls_err)?;
        MlsMessageOut::from(bundle.key_package().clone())
            .to_bytes()
            .map_err(mls_err)
    }

    pub fn create_group(&mut self) -> Result<GroupId> {
        let id = GroupId(random_bytes()?);
        let group = MlsGroup::new_with_group_id(
            &self.provider,
            &self.signer,
            &create_config(),
            id.to_mls(),
            self.credential.clone(),
        )
        .map_err(mls_err)?;
        self.groups.insert(id, group);
        Ok(id)
    }

    pub fn groups(&self) -> impl Iterator<Item = GroupId> + '_ {
        self.groups.keys().copied()
    }

    /// Adds the owner of `key_package`, which must be `expected` (the peer we
    /// are actually talking to, so a key package can't be relayed by someone
    /// else). Returns the commit for existing members and the welcome for the
    /// new member.
    pub fn add_member(
        &mut self,
        id: GroupId,
        expected: PeerId,
        key_package: &[u8],
    ) -> Result<(Vec<u8>, Vec<u8>)> {
        let kp = match MlsMessageIn::tls_deserialize_exact(key_package)
            .map_err(mls_err)?
            .extract()
        {
            MlsMessageBodyIn::KeyPackage(kp) => kp
                .validate(self.provider.crypto(), ProtocolVersion::Mls10)
                .map_err(mls_err)?,
            _ => return Err(Error::Format),
        };
        let leaf = kp.leaf_node();
        let new_peer = peer_from_credential(
            leaf.credential().serialized_content(),
            leaf.signature_key().as_slice(),
        )?;
        if new_peer != expected {
            return Err(Error::Mls("key package belongs to a different peer".into()));
        }
        let (provider, signer) = (&self.provider, &self.signer);
        let group = self.groups.get_mut(&id).ok_or(Error::UnknownGroup)?;
        let (commit, welcome, _) = group
            .add_members(provider, signer, core::slice::from_ref(&kp))
            .map_err(mls_err)?;
        group.merge_pending_commit(provider).map_err(mls_err)?;
        Ok((
            commit.to_bytes().map_err(mls_err)?,
            welcome.to_bytes().map_err(mls_err)?,
        ))
    }

    pub fn join(&mut self, welcome: &[u8]) -> Result<GroupId> {
        let welcome = match MlsMessageIn::tls_deserialize_exact(welcome)
            .map_err(mls_err)?
            .extract()
        {
            MlsMessageBodyIn::Welcome(w) => w,
            _ => return Err(Error::Format),
        };
        let group = StagedWelcome::new_from_welcome(&self.provider, &join_config(), welcome, None)
            .map_err(mls_err)?
            .into_group(&self.provider)
            .map_err(mls_err)?;
        let id = GroupId::from_mls(group.group_id())?;
        self.groups.insert(id, group);
        Ok(id)
    }

    /// Removes `peer` and rotates the group keys. Returns the commit to send.
    pub fn remove_member(&mut self, id: GroupId, peer: PeerId) -> Result<Vec<u8>> {
        let (provider, signer) = (&self.provider, &self.signer);
        let group = self.groups.get_mut(&id).ok_or(Error::UnknownGroup)?;
        let index = group
            .members()
            .find(|m| m.credential.serialized_content() == peer.0)
            .map(|m| m.index)
            .ok_or(Error::NotAMember)?;
        let (commit, _, _) = group
            .remove_members(provider, signer, &[index])
            .map_err(mls_err)?;
        group.merge_pending_commit(provider).map_err(mls_err)?;
        commit.to_bytes().map_err(mls_err)
    }

    /// Deletes our keys of a group we are no longer in. Without this a new
    /// invite to it couldn't be used.
    pub fn forget(&mut self, id: GroupId) -> Result<()> {
        let storage = self.provider.storage();
        let group = match self.groups.remove(&id) {
            Some(g) => Some(g),
            // Kept by versions before 1.3.1.
            None => MlsGroup::load(storage, &id.to_mls()).map_err(mls_err)?,
        };
        if let Some(mut g) = group {
            g.delete(storage).map_err(mls_err)?;
        }
        Ok(())
    }

    pub fn encrypt(&mut self, id: GroupId, plaintext: &[u8]) -> Result<Vec<u8>> {
        let (provider, signer) = (&self.provider, &self.signer);
        let group = self.groups.get_mut(&id).ok_or(Error::UnknownGroup)?;
        group
            .create_message(provider, signer, plaintext)
            .map_err(mls_err)?
            .to_bytes()
            .map_err(mls_err)
    }

    /// Decrypts or applies a group message received from the network.
    pub fn process(&mut self, bytes: &[u8]) -> Result<(GroupId, Incoming)> {
        let protocol = MlsMessageIn::tls_deserialize_exact(bytes)
            .map_err(mls_err)?
            .try_into_protocol_message()
            .map_err(mls_err)?;
        let id = GroupId::from_mls(protocol.group_id())?;
        let provider = &self.provider;
        let group = self.groups.get_mut(&id).ok_or(Error::UnknownGroup)?;
        let processed = group.process_message(provider, protocol).map_err(mls_err)?;
        // By the credential that signed it, not by the place in the group:
        // a removed member can still write with the last few keys, and their
        // place may be someone else's by now.
        let sender = match processed.sender() {
            Sender::Member(_) => {
                let id = processed.credential().serialized_content();
                group
                    .members()
                    .any(|m| m.credential.serialized_content() == id)
                    .then(|| id.try_into().map(PeerId).map_err(|_| Error::Format))
                    .transpose()?
            }
            _ => None,
        };
        let incoming = match processed.into_content() {
            ProcessedMessageContent::ApplicationMessage(msg) => Incoming::Message {
                sender: sender.ok_or(Error::NotAMember)?,
                data: msg.into_bytes(),
            },
            ProcessedMessageContent::StagedCommitMessage(commit) => {
                let removed = commit.self_removed();
                group
                    .merge_staged_commit(provider, *commit)
                    .map_err(mls_err)?;
                if removed {
                    self.forget(id)?;
                    Incoming::Removed
                } else {
                    Incoming::MembershipChanged
                }
            }
            // Proposals are not used: changes are decided by vote and sent as commits.
            _ => return Err(Error::Mls("unexpected proposal".into())),
        };
        Ok((id, incoming))
    }

    /// Increases by one with every applied commit.
    pub fn epoch(&self, id: GroupId) -> Result<u64> {
        Ok(self
            .groups
            .get(&id)
            .ok_or(Error::UnknownGroup)?
            .epoch()
            .as_u64())
    }

    pub fn members(&self, id: GroupId) -> Result<Vec<PeerId>> {
        let group = self.groups.get(&id).ok_or(Error::UnknownGroup)?;
        group
            .members()
            .map(|m| {
                Ok(PeerId(
                    m.credential
                        .serialized_content()
                        .try_into()
                        .map_err(|_| Error::Format)?,
                ))
            })
            .collect()
    }

    /// Who created the group: the member at the first leaf, where MLS puts
    /// the creator. `None` once they have left (the slot stays empty).
    pub fn creator(&self, id: GroupId) -> Result<Option<PeerId>> {
        let group = self.groups.get(&id).ok_or(Error::UnknownGroup)?;
        group
            .members()
            .find(|m| m.index.u32() == 0)
            .map(|m| {
                Ok(PeerId(
                    m.credential
                        .serialized_content()
                        .try_into()
                        .map_err(|_| Error::Format)?,
                ))
            })
            .transpose()
    }

    /// A secret shared by all current members, for deriving media keys.
    pub fn export_secret(&mut self, id: GroupId, label: &str, len: usize) -> Result<Vec<u8>> {
        let crypto = self.provider.crypto();
        let group = self.groups.get(&id).ok_or(Error::UnknownGroup)?;
        group
            .export_secret(crypto, label, &[], len)
            .map_err(mls_err)
    }

    /// Encrypted snapshot of all MLS state, for storing on disk.
    pub fn save(&self, key: &[u8; KEY_LEN]) -> Result<Vec<u8>> {
        let values = self.provider.storage.values.read().map_err(mls_err)?;
        let snapshot = Snapshot {
            groups: self.groups.keys().copied().collect(),
            values: values.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        };
        let plain = zeroize::Zeroizing::new(postcard::to_allocvec(&snapshot).map_err(mls_err)?);
        crypto::seal(key, b"zc-mls-state", &plain)
    }

    pub fn load(identity: &Identity, key: &[u8; KEY_LEN], data: &[u8]) -> Result<Self> {
        let plain = zeroize::Zeroizing::new(crypto::open(key, b"zc-mls-state", data)?);
        let snapshot: Snapshot = postcard::from_bytes(&plain).map_err(|_| Error::Format)?;
        let storage = MemoryStorage::default();
        *storage.values.write().map_err(mls_err)? = snapshot.values.into_iter().collect();
        let mut client = Self::with_storage(identity, storage)?;
        for id in snapshot.groups {
            if let Some(mut group) =
                MlsGroup::load(client.provider.storage(), &id.to_mls()).map_err(mls_err)?
            {
                // Saved with the settings of the version that made it.
                group
                    .set_configuration(client.provider.storage(), &join_config())
                    .map_err(mls_err)?;
                client.groups.insert(id, group);
            }
        }
        Ok(client)
    }
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    groups: Vec<GroupId>,
    values: Vec<(Vec<u8>, Vec<u8>)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> MlsClient {
        MlsClient::new(&Identity::generate().unwrap()).unwrap()
    }

    #[test]
    fn create_add_message_remove() {
        let (mut alice, mut bob, mut carol) = (client(), client(), client());
        let g = alice.create_group().unwrap();

        let bob_kp = bob.key_package().unwrap();
        assert!(
            alice.add_member(g, carol.peer_id(), &bob_kp).is_err(),
            "relayed key package"
        );
        let (_commit, welcome) = alice.add_member(g, bob.peer_id(), &bob_kp).unwrap();
        assert_eq!(bob.join(&welcome).unwrap(), g);
        assert_eq!(alice.epoch(g).unwrap(), 1);

        let (commit, welcome) = alice
            .add_member(g, carol.peer_id(), &carol.key_package().unwrap())
            .unwrap();
        assert_eq!(
            bob.process(&commit).unwrap(),
            (g, Incoming::MembershipChanged)
        );
        carol.join(&welcome).unwrap();

        let msg = bob.encrypt(g, b"hi all").unwrap();
        for c in [&mut alice, &mut carol] {
            assert_eq!(
                c.process(&msg).unwrap().1,
                Incoming::Message {
                    sender: bob.peer_id(),
                    data: b"hi all".to_vec()
                }
            );
        }

        let commit = alice.remove_member(g, carol.peer_id()).unwrap();
        assert_eq!(carol.process(&commit).unwrap().1, Incoming::Removed);
        bob.process(&commit).unwrap();
        assert_eq!(alice.members(g).unwrap().len(), 2);

        // Carol no longer has the keys for new messages.
        let after = alice.encrypt(g, b"secret").unwrap();
        assert!(carol.process(&after).is_err());
        assert_eq!(
            alice.export_secret(g, "media", 32).unwrap(),
            bob.export_secret(g, "media", 32).unwrap()
        );
    }

    #[test]
    fn state_survives_save_and_load() {
        let alice_id = Identity::generate().unwrap();
        let mut alice = MlsClient::new(&alice_id).unwrap();
        let mut bob = client();
        let g = alice.create_group().unwrap();
        let (_, welcome) = alice
            .add_member(g, bob.peer_id(), &bob.key_package().unwrap())
            .unwrap();
        bob.join(&welcome).unwrap();

        let key = crypto::random_key().unwrap();
        let saved = alice.save(&key).unwrap();
        let mut alice = MlsClient::load(&alice_id, &key, &saved).unwrap();

        let msg = alice.encrypt(g, b"still here").unwrap();
        assert!(matches!(
            bob.process(&msg).unwrap().1,
            Incoming::Message { .. }
        ));
    }
}
