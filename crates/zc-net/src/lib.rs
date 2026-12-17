//! P2P transport: an iroh QUIC endpoint keyed by the user's identity.
//! See docs/DESIGN.md §3.
//!
//! Two protocols:
//! - `MAIN_ALPN`: group traffic. Only peers on the allowlist get through.
//! - `JOIN_ALPN`: one bounded request/response, so someone holding an invite
//!   can ask to join without being on the allowlist yet.
//!
//! Every message is sent on its own QUIC stream, so one slow message never
//! blocks the next and the stream end marks the message end.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use iroh::endpoint::{Connection, presets};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, EndpointAddr, PublicKey, RelayMode, SecretKey};
use tokio::sync::{mpsc, oneshot};
use zc_core::PeerId;

pub const MAIN_ALPN: &[u8] = b"zerocukru/main/1";
pub const JOIN_ALPN: &[u8] = b"zerocukru/join/1";
/// Upper bound on one message; larger data (files) goes through blob transfer.
pub const MAX_MESSAGE: usize = 1024 * 1024;
const MAX_JOIN_MESSAGE: usize = 64 * 1024;
const JOIN_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("network: {0}")]
    Net(String),
    #[error("peer is not on the allowlist")]
    NotAllowed,
    #[error("bad address")]
    BadAddress,
    #[error("the node has shut down")]
    Closed,
}

pub type Result<T> = std::result::Result<T, Error>;

fn net(e: impl std::fmt::Display) -> Error {
    Error::Net(e.to_string())
}

pub enum Event {
    Message {
        from: PeerId,
        data: Vec<u8>,
    },
    /// A stranger asks to join. Answer through `reply`; dropping it refuses.
    JoinRequest {
        from: PeerId,
        data: Vec<u8>,
        reply: oneshot::Sender<Vec<u8>>,
    },
}

pub struct Config {
    /// Use public relays and address lookup. Off for local tests, which then
    /// connect over direct addresses only.
    pub use_relays: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self { use_relays: true }
    }
}

#[derive(Default)]
struct Shared {
    allow: RwLock<HashSet<PeerId>>,
    conns: Mutex<HashMap<PeerId, Connection>>,
}

#[derive(Clone)]
pub struct Node {
    router: Router,
    shared: Arc<Shared>,
    events: mpsc::Sender<Event>,
}

fn peer_of(key: PublicKey) -> PeerId {
    PeerId(*key.as_bytes())
}

fn key_of(peer: PeerId) -> Result<PublicKey> {
    PublicKey::from_bytes(&peer.0).map_err(|_| Error::BadAddress)
}

impl Node {
    /// Starts the endpoint. The secret is the identity secret, so our network
    /// id equals our [`PeerId`].
    pub async fn spawn(secret: &[u8; 32], config: Config) -> Result<(Node, mpsc::Receiver<Event>)> {
        let builder = if config.use_relays {
            Endpoint::builder(presets::N0)
        } else {
            Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled)
        };
        let endpoint = builder
            .secret_key(SecretKey::from_bytes(secret))
            .bind()
            .await
            .map_err(net)?;
        let (tx, rx) = mpsc::channel(256);
        let shared = Arc::new(Shared::default());
        let router = Router::builder(endpoint)
            .accept(
                MAIN_ALPN,
                MainProtocol {
                    shared: shared.clone(),
                    events: tx.clone(),
                },
            )
            .accept(JOIN_ALPN, JoinProtocol { events: tx.clone() })
            .spawn();
        Ok((
            Node {
                router,
                shared,
                events: tx,
            },
            rx,
        ))
    }

    pub fn peer_id(&self) -> PeerId {
        peer_of(self.router.endpoint().id())
    }

    /// Waits until a relay is reachable (no-op without relays).
    pub async fn online(&self) {
        self.router.endpoint().online().await
    }

    /// Our current address, serialized for invites.
    pub fn addr_bytes(&self) -> Vec<u8> {
        postcard::to_allocvec(&self.router.endpoint().addr()).expect("address always serializes")
    }

    pub fn allow(&self, peer: PeerId) {
        self.shared.allow.write().unwrap().insert(peer);
    }

    /// Removes a peer and drops any open connection to it.
    pub fn disallow(&self, peer: PeerId) {
        self.shared.allow.write().unwrap().remove(&peer);
        if let Some(conn) = self.shared.conns.lock().unwrap().remove(&peer) {
            conn.close(1u32.into(), b"removed");
        }
    }

    pub fn is_allowed(&self, peer: &PeerId) -> bool {
        self.shared.allow.read().unwrap().contains(peer)
    }

    async fn connection(&self, peer: PeerId, addr: Option<EndpointAddr>) -> Result<Connection> {
        if !self.is_allowed(&peer) {
            return Err(Error::NotAllowed);
        }
        if let Some(c) = self.shared.conns.lock().unwrap().get(&peer)
            && c.close_reason().is_none()
        {
            return Ok(c.clone());
        }
        let addr = addr.unwrap_or_else(|| {
            EndpointAddr::new(key_of(peer).expect("allowed peers have valid keys"))
        });
        let conn = self
            .router
            .endpoint()
            .connect(addr, MAIN_ALPN)
            .await
            .map_err(net)?;
        self.shared.conns.lock().unwrap().insert(peer, conn.clone());
        tokio::spawn(read_loop(conn.clone(), peer, self.events.clone()));
        Ok(conn)
    }

    /// Sends one message. Connects first if needed, by address if given,
    /// otherwise by peer id through address lookup.
    pub async fn send(&self, peer: PeerId, data: &[u8]) -> Result<()> {
        self.send_via(peer, None, data).await
    }

    pub async fn send_via(&self, peer: PeerId, addr: Option<&[u8]>, data: &[u8]) -> Result<()> {
        if data.len() > MAX_MESSAGE {
            return Err(Error::Net("message too large".into()));
        }
        let addr = addr.map(decode_addr).transpose()?;
        let conn = self.connection(peer, addr).await?;
        let mut send = conn.open_uni().await.map_err(net)?;
        send.write_all(data).await.map_err(net)?;
        send.finish().map_err(net)?;
        Ok(())
    }

    /// Sends a join request to the peer at `addr` and waits for the answer.
    pub async fn request_join(&self, addr: &[u8], data: &[u8]) -> Result<Vec<u8>> {
        let addr = decode_addr(addr)?;
        let fut = async {
            let conn = self
                .router
                .endpoint()
                .connect(addr, JOIN_ALPN)
                .await
                .map_err(net)?;
            let (mut send, mut recv) = conn.open_bi().await.map_err(net)?;
            send.write_all(data).await.map_err(net)?;
            send.finish().map_err(net)?;
            let reply = recv.read_to_end(MAX_JOIN_MESSAGE).await.map_err(net)?;
            conn.close(0u32.into(), b"done");
            Ok(reply)
        };
        tokio::time::timeout(JOIN_TIMEOUT, fut)
            .await
            .map_err(|_| Error::Net("join timed out".into()))?
    }

    pub async fn shutdown(&self) {
        let _ = self.router.shutdown().await;
    }
}

fn decode_addr(bytes: &[u8]) -> Result<EndpointAddr> {
    postcard::from_bytes(bytes).map_err(|_| Error::BadAddress)
}

async fn read_loop(conn: Connection, peer: PeerId, events: mpsc::Sender<Event>) {
    while let Ok(mut recv) = conn.accept_uni().await {
        let events = events.clone();
        tokio::spawn(async move {
            match recv.read_to_end(MAX_MESSAGE).await {
                Ok(data) => {
                    let _ = events.send(Event::Message { from: peer, data }).await;
                }
                Err(e) => tracing::debug!("dropped message from {peer:?}: {e}"),
            }
        });
    }
}

#[derive(Debug, Clone)]
struct MainProtocol {
    shared: Arc<Shared>,
    events: mpsc::Sender<Event>,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Shared")
    }
}

impl ProtocolHandler for MainProtocol {
    async fn accept(&self, conn: Connection) -> std::result::Result<(), AcceptError> {
        let peer = peer_of(conn.remote_id());
        if !self.shared.allow.read().unwrap().contains(&peer) {
            conn.close(2u32.into(), b"not allowed");
            return Ok(());
        }
        self.shared.conns.lock().unwrap().insert(peer, conn.clone());
        read_loop(conn, peer, self.events.clone()).await;
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct JoinProtocol {
    events: mpsc::Sender<Event>,
}

impl ProtocolHandler for JoinProtocol {
    async fn accept(&self, conn: Connection) -> std::result::Result<(), AcceptError> {
        let from = peer_of(conn.remote_id());
        let (mut send, mut recv) = conn.accept_bi().await?;
        let Ok(data) = recv.read_to_end(MAX_JOIN_MESSAGE).await else {
            return Ok(());
        };
        let (reply, answer) = oneshot::channel();
        if self
            .events
            .send(Event::JoinRequest { from, data, reply })
            .await
            .is_err()
        {
            return Ok(());
        }
        if let Ok(Ok(bytes)) = tokio::time::timeout(JOIN_TIMEOUT, answer).await
            && send.write_all(&bytes).await.is_ok()
            && send.finish().is_ok()
        {
            conn.closed().await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zc_core::Identity;

    async fn node() -> (Identity, Node, mpsc::Receiver<Event>) {
        let id = Identity::generate().unwrap();
        let (n, rx) = Node::spawn(&id.secret(), Config { use_relays: false })
            .await
            .unwrap();
        (id, n, rx)
    }

    #[tokio::test]
    async fn allowed_peers_exchange_messages() {
        let (a_id, a, _arx) = node().await;
        let (b_id, b, mut brx) = node().await;
        assert_eq!(a.peer_id(), a_id.peer_id());
        a.allow(b_id.peer_id());
        b.allow(a_id.peer_id());

        a.send_via(b.peer_id(), Some(&b.addr_bytes()), b"hello")
            .await
            .unwrap();
        a.send(b.peer_id(), b"again").await.unwrap();
        for expected in [&b"hello"[..], b"again"] {
            let Some(Event::Message { from, data }) = brx.recv().await else {
                panic!()
            };
            assert_eq!(from, a.peer_id());
            assert_eq!(data, expected);
        }
        a.shutdown().await;
        b.shutdown().await;
    }

    #[tokio::test]
    async fn strangers_are_refused_but_can_ask_to_join() {
        let (_, host, mut hrx) = node().await;
        let (_, stranger, _srx) = node().await;
        stranger.allow(host.peer_id()); // the stranger trusts the host, not the reverse

        let sent = stranger
            .send_via(host.peer_id(), Some(&host.addr_bytes()), b"spam")
            .await;
        let got = tokio::time::timeout(Duration::from_millis(500), hrx.recv()).await;
        assert!(
            sent.is_err() || got.is_err(),
            "host must not deliver messages from strangers"
        );

        let host_addr = host.addr_bytes();
        let ask = tokio::spawn({
            let stranger = stranger.clone();
            async move { stranger.request_join(&host_addr, b"let me in").await }
        });
        let Event::JoinRequest { from, data, reply } = hrx.recv().await.unwrap() else {
            panic!("stranger message delivered");
        };
        assert_eq!(from, stranger.peer_id());
        assert_eq!(data, b"let me in");
        reply.send(b"welcome".to_vec()).unwrap();
        assert_eq!(ask.await.unwrap().unwrap(), b"welcome");
        host.shutdown().await;
        stranger.shutdown().await;
    }
}
