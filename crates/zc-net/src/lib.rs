//! P2P transport: an iroh QUIC endpoint keyed by the user's identity.
//! See docs/DESIGN.md §3.
//!
//! Two protocols:
//! - `MAIN_ALPN`: group traffic. Only peers on the allowlist get through.
//! - `JOIN_ALPN`: one bounded request/response, so someone holding an invite
//!   can ask to join without being on the allowlist yet.
//!
//! Every message is sent on its own QUIC stream, so one slow message never
//! blocks the next and the stream end marks the message end. The first byte
//! of a stream says what it carries (see [`StreamKind`]).
//!
//! Media (voice, radio, video, files) goes straight between the two members
//! over the same connection, so the QUIC/TLS keys bound to their identities
//! make it end-to-end encrypted. Voice and radio use unreliable datagrams.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::PoisonError;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

pub use bytes::Bytes;
pub mod around;

use iroh::address_lookup::pkarr::{
    N0_DNS_PKARR_RELAY_PROD, PkarrPublisher, PkarrRelayClient, PkarrResolver,
};
use iroh::address_lookup::{EndpointData, EndpointInfo};
use iroh::endpoint::{Connection, presets};
pub use iroh::endpoint::{RecvStream, SendStream};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, EndpointAddr, PublicKey, RelayMode, SecretKey};
use tokio::sync::{mpsc, oneshot};
use zc_core::PeerId;

/// The protocol's name, checked in the QUIC handshake: a peer with another
/// name is refused before any data flows. It is fixed at 1.1.0's name, so
/// 1.1.0 and every later release talk to each other; what a later release
/// adds, earlier ones skip (new messages go at the end of their enums).
/// Releases up to 1.0.11 put their own version here and stay cut off
/// (1.0.1 and 1.0.2 used `/2`; 1.0.0 and older `/1`).
pub const MAIN_ALPN: &[u8] = b"zerocukru/main/1.1.0";
pub const JOIN_ALPN: &[u8] = b"zerocukru/join/1.1.0";
/// The version peers must run, as people read it.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Upper bound on one message; larger data (files) goes through blob transfer.
pub const MAX_MESSAGE: usize = 1024 * 1024;
/// Upper bound on one reliable media frame (a compressed video frame).
pub const MAX_FRAME: usize = 4 * 1024 * 1024;
const MAX_JOIN_MESSAGE: usize = 64 * 1024;
/// Media waiting for the app; when full, new media is dropped rather than
/// delaying chat.
const MEDIA_QUEUE: usize = 1024;

#[repr(u8)]
enum StreamKind {
    Message = 0,
    Frame = 1,
    File = 2,
}
const JOIN_TIMEOUT: Duration = Duration::from_secs(30);
/// For one answer of a lookup service.
const NOTE_TIMEOUT: Duration = Duration::from_secs(5);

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

/// Like [`net`], but explains the one refusal people can fix themselves.
fn connect_err(e: impl std::fmt::Display) -> Error {
    let text = e.to_string();
    // TLS alert 120: they don't speak our protocol number (see MAIN_ALPN).
    if text.contains("error 120") || text.contains("known protocol") {
        Error::Net(format!(
            "they run a ZeroCukru older than 1.1.0; versions from 1.1.0 on talk to each \
             other, so they need to update (you run {VERSION})"
        ))
    } else {
        Error::Net(text)
    }
}

pub enum Event {
    /// There is a new connection to this peer: they may have missed
    /// something, and so may we.
    Connected {
        peer: PeerId,
    },
    /// The last connection to this peer is gone.
    Disconnected {
        peer: PeerId,
    },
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

/// Real-time traffic, kept apart from [`Event`] so it never waits behind
/// chat processing.
pub enum Media {
    /// Unreliable and small: voice and radio packets.
    Datagram { from: PeerId, data: Bytes },
    /// Reliable, up to [`MAX_FRAME`]: video frames.
    Frame { from: PeerId, data: Vec<u8> },
    /// A file someone is sending us; the receiver reads (or drops) it.
    File { from: PeerId, stream: RecvStream },
}

/// Resolves with how long the peer took to acknowledge a media frame, or
/// `None` if the stream was cut off first.
pub type Delivery =
    std::pin::Pin<Box<dyn std::future::Future<Output = Option<Duration>> + Send + 'static>>;

pub struct Config {
    /// Use public relays and address lookup. Off for local tests, which then
    /// connect over direct addresses only.
    pub use_relays: bool,
    /// UDP port to listen on, so friends who remember our address still
    /// find us after a restart; a random one if taken or `None`.
    pub port: Option<u16>,
    /// Send everything past a VPN, straight through the network card
    /// (see [`around`]).
    pub around_vpn: bool,
    /// For tests: listen on this one address only, so two nodes bound to
    /// different address families can reach each other only through a link
    /// emulator in between.
    #[doc(hidden)]
    pub bind_only: Option<std::net::SocketAddr>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            use_relays: true,
            port: None,
            around_vpn: false,
            bind_only: None,
        }
    }
}

#[derive(Default)]
struct Shared {
    allow: RwLock<HashSet<PeerId>>,
    conns: Mutex<HashMap<PeerId, Connection>>,
    /// Last known address per peer, used when connecting later.
    addrs: Mutex<HashMap<PeerId, EndpointAddr>>,
    /// Peers we are connecting to in the background.
    dialing: Mutex<HashSet<PeerId>>,
    /// Held while connecting to a peer.
    gates: Mutex<HashMap<PeerId, Arc<tokio::sync::Mutex<()>>>>,
    /// Told of every new connection.
    arrived: tokio::sync::Notify,
    /// Messages on their way out, in order. A peer is in here for as long as
    /// a task works through theirs.
    outbox: Mutex<HashMap<PeerId, VecDeque<Vec<u8>>>>,
    /// Takes voice and video as they arrive, instead of the media queue.
    sink: RwLock<Option<Arc<dyn MediaSink>>>,
    /// Handed out instead of our real address (see [`Node::advertise_instead`]).
    advertised: Mutex<Option<Vec<u8>>>,
}

/// Real-time media handed over on the network task itself, so it never
/// waits in a queue behind slower work. Must return quickly.
pub trait MediaSink: Send + Sync {
    fn datagram(&self, from: PeerId, data: &[u8]);
    fn frame(&self, from: PeerId, data: Vec<u8>);
}

#[derive(Clone)]
pub struct Node {
    router: Router,
    /// Whether the public lookup services may be used.
    lookups: bool,
    around: Option<std::net::Ipv4Addr>,
    shared: Arc<Shared>,
    events: mpsc::Sender<Event>,
    media: mpsc::Sender<Media>,
    /// Lets audio and capture threads (outside tokio) send datagrams.
    rt: tokio::runtime::Handle,
}

/// What [`Node::spawn`] hands back.
pub struct Spawned {
    pub node: Node,
    pub events: mpsc::Receiver<Event>,
    pub media: mpsc::Receiver<Media>,
}

fn peer_of(key: PublicKey) -> PeerId {
    PeerId(*key.as_bytes())
}

/// How often an idle connection sends a keep-alive packet. iroh's default
/// is 5 s; 30 s is about the longest that still keeps most routers from
/// dropping the UDP mapping (some forget idle ones after ~30 s). If a direct
/// path does drop, iroh falls back to the relay and punches a new one.
const KEEP_ALIVE: Duration = Duration::from_secs(30);
/// A silent connection is closed after this long. It must be well above
/// [`KEEP_ALIVE`] so a few lost keep-alives don't end a healthy link.
const IDLE_TIMEOUT: Duration = Duration::from_secs(90);

/// Congestion control stays iroh's own (Cubic); only the idle timers change.
fn transport() -> iroh::endpoint::QuicTransportConfig {
    let mut b = iroh::endpoint::QuicTransportConfig::builder().keep_alive_interval(KEEP_ALIVE);
    if let Ok(idle) = IDLE_TIMEOUT.try_into() {
        b = b.max_idle_timeout(Some(idle));
    }
    b.build()
}

fn key_of(peer: PeerId) -> Result<PublicKey> {
    PublicKey::from_bytes(&peer.0).map_err(|_| Error::BadAddress)
}

/// Our own address lookup (a Cloudflare Worker), in the same signed format
/// as n0's. It stores only each key's relay, never an IP.
pub const OWN_LOOKUP: &str = "https://zerocukru-net.timafei-bielawski.workers.dev/pkarr";

type Url = <iroh::RelayUrl as std::ops::Deref>::Target;

/// The lookup services notes go to. A `RelayUrl` ends its path with a slash,
/// and n0's service does not know `pkarr//key`.
fn note_services() -> Result<Vec<Url>> {
    let service = |text: &str| {
        let url: iroh::RelayUrl = text.parse().map_err(|_| Error::BadAddress)?;
        let mut url = Url::from(url);
        url.path_segments_mut()
            .map_err(|()| Error::BadAddress)?
            .pop_if_empty();
        Ok(url)
    };
    [OWN_LOOKUP, N0_DNS_PKARR_RELAY_PROD]
        .into_iter()
        .map(service)
        .collect()
}

/// A short text kept in the lookup services for as long as this lives.
pub struct Note {
    _publishers: Vec<PkarrPublisher>,
}

/// The address of someone known only by their key, serialized as in invites:
/// the lookups find the rest.
pub fn bare_addr(peer: PeerId) -> Result<Vec<u8>> {
    postcard::to_allocvec(&EndpointAddr::new(key_of(peer)?)).map_err(|_| Error::BadAddress)
}

impl Node {
    /// Starts the endpoint. The secret is the identity secret, so our network
    /// id equals our [`PeerId`].
    pub async fn spawn(secret: &[u8; 32], config: Config) -> Result<Spawned> {
        // Without a card (no network yet) it starts the normal way; the app
        // opens again once there is one.
        let around = around::address().filter(|_| config.around_vpn && config.use_relays);
        let tunnel = match around {
            Some(from) => {
                let mut hosts = vec!["iroh.link".to_string()];
                let own: iroh::RelayUrl = OWN_LOOKUP.parse().map_err(|_| Error::BadAddress)?;
                hosts.extend(own.host_str().map(str::to_string));
                let at = around::tunnel(from, hosts).await.map_err(net)?;
                Some(format!("http://{at}").parse::<Url>().map_err(net)?)
            }
            None => None,
        };
        let builder = |port: Option<u16>| -> Result<_> {
            let b = if config.use_relays {
                // The pipeline from before 1.1.0: n0's DNS lookup, iroh's
                // own congestion control (Cubic). 1.1.0 tried BBR and the
                // DHT alone and lost more packets. The DHT stays as a second
                // lookup, because 1.1.0 copies publish only there.
                // Since 1.2.0 our own lookup too: all three are asked at
                // once, so n0 and the DHT are the backup if it is down.
                let own = || -> Result<iroh::RelayUrl> {
                    OWN_LOOKUP.parse().map_err(|_| Error::BadAddress)
                };
                Endpoint::builder(presets::N0)
                    .address_lookup(iroh_mainline_address_lookup::DhtAddressLookup::builder())
                    // Every 15 minutes rather than iroh's 5 (a new address is
                    // still saved at once): three times as many people fit in
                    // the free plan's 100,000 requests a day.
                    .address_lookup(
                        PkarrPublisher::builder(own()?.into())
                            .republish_interval(Duration::from_secs(15 * 60)),
                    )
                    .address_lookup(PkarrResolver::builder(own()?.into()))
            } else {
                Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled)
            };
            let b = b
                .secret_key(SecretKey::from_bytes(secret))
                .transport_config(transport());
            if let Some(only) = config.bind_only {
                return b
                    .clear_ip_transports()
                    .bind_addr(only.to_string().as_str())
                    .map_err(net);
            }
            if let Some(from) = around {
                // IPv4 only: a card's IPv6 addresses change every day, and a
                // socket can't follow.
                let b = match &tunnel {
                    Some(url) => b.proxy_url(url.clone()),
                    None => b,
                };
                return b
                    .clear_ip_transports()
                    .bind_addr(std::net::SocketAddr::from((from, port.unwrap_or(0))))
                    .map_err(net);
            }
            Ok(match port {
                Some(p) => b
                    .clear_ip_transports()
                    .bind_addr(format!("0.0.0.0:{p}").as_str())
                    .map_err(net)?
                    .bind_addr("[::]:0")
                    .map_err(net)?,
                None => b,
            })
        };
        let endpoint = match config.port {
            Some(p) => match builder(Some(p))?.bind().await {
                Ok(e) => e,
                // Taken (another app, or a second copy of ours): any port.
                Err(e) => {
                    tracing::debug!("port {p} unavailable: {e}");
                    builder(None)?.bind().await.map_err(net)?
                }
            },
            None => builder(None)?.bind().await.map_err(net)?,
        };
        let (tx, rx) = mpsc::channel(256);
        let (media_tx, media_rx) = mpsc::channel(MEDIA_QUEUE);
        let shared = Arc::new(Shared::default());
        let router = Router::builder(endpoint)
            .accept(
                MAIN_ALPN,
                MainProtocol {
                    shared: shared.clone(),
                    events: tx.clone(),
                    media: media_tx.clone(),
                },
            )
            .accept(JOIN_ALPN, JoinProtocol { events: tx.clone() })
            .spawn();
        Ok(Spawned {
            node: Node {
                router,
                lookups: config.use_relays,
                around,
                shared,
                events: tx,
                media: media_tx,
                rt: tokio::runtime::Handle::current(),
            },
            events: rx,
            media: media_rx,
        })
    }

    /// The UDP port we listen on (IPv4).
    pub fn port(&self) -> Option<u16> {
        self.router
            .endpoint()
            .bound_sockets()
            .into_iter()
            .find(|a| a.is_ipv4())
            .map(|a| a.port())
    }

    /// The addresses the endpoint listens on.
    #[doc(hidden)]
    pub fn bound(&self) -> Vec<std::net::SocketAddr> {
        self.router.endpoint().bound_sockets()
    }

    /// Publishes `text` (up to 245 bytes) under the key `place`, for whoever
    /// has that key too. None without lookups.
    pub fn publish_note(&self, place: &[u8; 32], text: &str) -> Result<Option<Note>> {
        if !self.lookups {
            return Ok(None);
        }
        let ep = self.router.endpoint();
        let dns = ep.dns_resolver().map_err(net)?;
        let mut data = EndpointData::default();
        data.set_user_data(Some(text.parse().map_err(net)?));
        let mut publishers = vec![];
        for service in note_services()? {
            let p = PkarrPublisher::builder(service)
                .dns_resolver(dns.clone())
                // Both services keep a record for days.
                .republish_interval(Duration::from_secs(6 * 3600))
                .build(SecretKey::from_bytes(place), ep.tls_config().clone());
            p.update_endpoint_data(&data);
            publishers.push(p);
        }
        Ok(Some(Note {
            _publishers: publishers,
        }))
    }

    /// The text [`Node::publish_note`] put under `place`, if there is one.
    pub async fn find_note(&self, place: &[u8; 32]) -> Option<String> {
        if !self.lookups {
            return None;
        }
        let id = SecretKey::from_bytes(place).public();
        let ep = self.router.endpoint();
        let ask = |service: Url| {
            let dns = ep.dns_resolver().ok().cloned();
            let tls = ep.tls_config().clone();
            async move {
                let client = PkarrRelayClient::new(service, tls, dns?);
                // Again once: it may have been published this very moment.
                for wait in [0, 2] {
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                    let asked = client.resolve(id);
                    let Ok(Ok(packet)) = tokio::time::timeout(NOTE_TIMEOUT, asked).await else {
                        continue;
                    };
                    let info = EndpointInfo::from_pkarr_signed_packet(&packet).ok();
                    if let Some(text) = info.as_ref().and_then(|i| i.user_data()) {
                        return Some(text.to_string());
                    }
                }
                None
            }
        };
        // Whichever has it first.
        let mut asked = tokio::task::JoinSet::new();
        for service in note_services().ok()? {
            asked.spawn(ask(service));
        }
        while let Some(answer) = asked.join_next().await {
            if let Ok(Some(text)) = answer {
                return Some(text);
            }
        }
        None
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
        if let Some(a) = self
            .shared
            .advertised
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
        {
            return a;
        }
        postcard::to_allocvec(&self.router.endpoint().addr()).expect("address always serializes")
    }

    /// For tests: invites and join requests carry `addr` (see [`direct_addr`])
    /// instead of our own, so a link emulator can sit between two nodes.
    #[doc(hidden)]
    pub fn advertise_instead(&self, addr: Option<Vec<u8>>) {
        *self
            .shared
            .advertised
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = addr;
    }

    /// Voice and video go to `sink` from now on, not to the media queue.
    pub fn set_media_sink(&self, sink: Arc<dyn MediaSink>) {
        *self
            .shared
            .sink
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(sink);
    }

    pub fn allow(&self, peer: PeerId) {
        self.shared
            .allow
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(peer);
    }

    /// Removes a peer and drops any open connection to it.
    pub fn disallow(&self, peer: PeerId) {
        self.shared
            .allow
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&peer);
        if let Some(conn) = self
            .shared
            .conns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&peer)
        {
            conn.close(1u32.into(), b"removed");
        }
    }

    pub fn is_allowed(&self, peer: &PeerId) -> bool {
        self.shared
            .allow
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(peer)
    }

    async fn connection(&self, peer: PeerId, addr: Option<EndpointAddr>) -> Result<Connection> {
        if !self.is_allowed(&peer) {
            return Err(Error::NotAllowed);
        }
        if let Some(c) = self
            .shared
            .conns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&peer)
            && c.close_reason().is_none()
        {
            return Ok(c.clone());
        }
        if let Some(a) = addr {
            self.shared
                .addrs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(peer, a);
        }
        // One attempt at a time: whoever else has something for them waits
        // for it instead of connecting once more.
        let gate = self
            .shared
            .gates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(peer)
            .or_default()
            .clone();
        let _one = gate.lock().await;
        if let Some(c) = self.open_connection(&peer) {
            return Ok(c);
        }
        let addr = self
            .shared
            .addrs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&peer)
            .cloned()
            .unwrap_or_else(|| {
                EndpointAddr::new(key_of(peer).expect("allowed peers have valid keys"))
            });
        let node = self.clone();
        let mut dial = self.rt.spawn(async move {
            let conn = node
                .router
                .endpoint()
                .connect(addr, MAIN_ALPN)
                .await
                .map_err(connect_err)?;
            node.adopt(peer, conn.clone());
            Ok(conn)
        });
        loop {
            let arrived = self.shared.arrived.notified();
            tokio::pin!(arrived);
            arrived.as_mut().enable();
            // They may reach us first, while we still try an address they
            // no longer have. Our attempt is left to finish: they may
            // already be using it.
            if let Some(c) = self.open_connection(&peer) {
                return Ok(c);
            }
            tokio::select! {
                r = &mut dial => return r.map_err(net)?,
                () = arrived => {}
            }
        }
    }

    /// Takes a connection we made into use.
    fn adopt(&self, peer: PeerId, conn: Connection) {
        self.shared
            .conns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(peer, conn.clone());
        self.shared.arrived.notify_waiters();
        tokio::spawn(datagram_loop(
            conn.clone(),
            peer,
            self.media.clone(),
            self.shared.clone(),
        ));
        tokio::spawn(read_loop(
            conn,
            peer,
            self.events.clone(),
            self.media.clone(),
            self.shared.clone(),
        ));
    }

    /// Remembers where a peer can be reached, for later connections.
    pub fn remember_addr(&self, peer: PeerId, addr: &[u8]) {
        if let Ok(a) = decode_addr(addr) {
            self.shared
                .addrs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(peer, a);
        }
    }

    /// The network card's address we go around a VPN with, if we do.
    pub fn around(&self) -> Option<std::net::Ipv4Addr> {
        self.around
    }

    pub fn connected(&self, peer: &PeerId) -> bool {
        self.open_connection(peer).is_some()
    }

    /// How we currently reach a peer, if connected.
    pub fn link(&self, peer: &PeerId) -> Option<LinkInfo> {
        let conn = self.open_connection(peer)?;
        let paths = conn.paths();
        let path = paths.iter().find(|p| p.is_selected())?;
        let relay = match path.remote_addr() {
            iroh::TransportAddr::Relay(url) => Some(url.host_str().unwrap_or("relay").to_string()),
            _ => None,
        };
        Some(LinkInfo {
            rtt: path.rtt(),
            direct: path.is_ip(),
            relay,
        })
    }

    /// Bytes sent and received on each open connection so far (UDP level,
    /// headers included). Totals restart when a connection does.
    pub fn traffic(&self) -> Vec<(PeerId, u64, u64)> {
        let conns = self
            .shared
            .conns
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        conns
            .iter()
            .filter(|(_, c)| c.close_reason().is_none())
            .map(|(p, c)| {
                let s = c.stats();
                (*p, s.udp_tx.bytes, s.udp_rx.bytes)
            })
            .collect()
    }

    /// Where a connected peer is right now, merged into what we had saved
    /// for them (`stored`). `Some` only when it differs, so callers save
    /// only real changes. Keeps friends reachable after their address or
    /// port changes, without relays or lookups.
    pub fn refreshed_addr(&self, peer: &PeerId, stored: Option<&[u8]>) -> Option<Vec<u8>> {
        let conn = self.open_connection(peer)?;
        let paths = conn.paths();
        let ips: Vec<iroh::TransportAddr> = paths
            .iter()
            .map(|p| p.remote_addr().clone())
            .filter(|a| a.is_ip())
            .collect();
        if ips.is_empty() {
            return None;
        }
        let old = stored.and_then(|b| decode_addr(b).ok());
        // Fresh direct addresses replace the old ones; relays are kept.
        let relays = old
            .iter()
            .flat_map(|a| a.addrs.iter().filter(|t| t.is_relay()).cloned())
            .chain(
                paths
                    .iter()
                    .map(|p| p.remote_addr().clone())
                    .filter(|a| a.is_relay()),
            );
        let new = EndpointAddr::from_parts(
            PublicKey::from_bytes(&peer.0).ok()?,
            ips.into_iter().chain(relays),
        );
        if old.as_ref() == Some(&new) {
            return None;
        }
        postcard::to_allocvec(&new).ok()
    }

    fn open_connection(&self, peer: &PeerId) -> Option<Connection> {
        self.shared
            .conns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(peer)
            .filter(|c| c.close_reason().is_none())
            .cloned()
    }

    /// Connects in the background if there is no open connection yet.
    pub fn warm_up(&self, peer: PeerId) {
        if self.open_connection(&peer).is_some() || !self.is_allowed(&peer) {
            return;
        }
        if !self
            .shared
            .dialing
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(peer)
        {
            return;
        }
        let node = self.clone();
        self.rt.spawn(async move {
            let _ = node.connection(peer, None).await;
            node.shared
                .dialing
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&peer);
        });
    }

    /// Sends an unreliable datagram without waiting; callable from any
    /// thread. With no open connection yet it starts one and drops this
    /// packet, which real-time audio tolerates.
    pub fn send_datagram(&self, peer: PeerId, data: Bytes) {
        match self.open_connection(&peer) {
            Some(c) => {
                let _ = c.send_datagram(data);
            }
            None => self.warm_up(peer),
        }
    }

    /// The same for traffic that must never hold up a voice: dropped when
    /// more than a little is waiting to go out already. Never connects.
    pub fn send_spare_datagram(&self, peer: PeerId, data: Bytes) {
        /// What QUIC lets wait by default, and how much of it we may fill.
        const ROOM: usize = 1024 * 1024;
        const SHARE: usize = 64 * 1024;
        if let Some(c) = self.open_connection(&peer)
            && c.datagram_send_buffer_space() + SHARE >= ROOM
        {
            let _ = c.send_datagram(data);
        }
    }

    /// Sends one reliable media frame on its own stream. Returning only
    /// means the connection took the bytes: its send buffer is large, so a
    /// slow link hides there for seconds. The [`Delivery`] resolves when the
    /// peer has acknowledged the frame, and says how long that took.
    pub async fn send_frame(&self, peer: PeerId, data: &[u8]) -> Result<Delivery> {
        if data.len() > MAX_FRAME {
            return Err(Error::Net("frame too large".into()));
        }
        let started = std::time::Instant::now();
        let conn = self.connection(peer, None).await?;
        let mut send = conn.open_uni().await.map_err(net)?;
        send.write_all(&[StreamKind::Frame as u8])
            .await
            .map_err(net)?;
        send.write_all(data).await.map_err(net)?;
        send.finish().map_err(net)?;
        let stopped = send.stopped();
        Ok(Box::pin(async move {
            // Keep the stream until the peer has it.
            let _send = send;
            match stopped.await {
                Ok(None) => Some(started.elapsed()),
                _ => None,
            }
        }))
    }

    /// Opens a stream for sending a file; the caller writes and finishes it.
    pub async fn open_file(&self, peer: PeerId) -> Result<SendStream> {
        let conn = self.connection(peer, None).await?;
        let mut send = conn.open_uni().await.map_err(net)?;
        // Files fill whatever the link has left: a stream's frames and
        // messages go first.
        let _ = send.set_priority(-1);
        send.write_all(&[StreamKind::File as u8])
            .await
            .map_err(net)?;
        Ok(send)
    }

    async fn send_stream(&self, peer: PeerId, kind: StreamKind, data: &[u8]) -> Result<()> {
        let conn = self.connection(peer, None).await?;
        let mut send = conn.open_uni().await.map_err(net)?;
        send.write_all(&[kind as u8]).await.map_err(net)?;
        send.write_all(data).await.map_err(net)?;
        send.finish().map_err(net)?;
        Ok(())
    }

    /// Sends one message. Connects first if needed, by address if given,
    /// otherwise by peer id through address lookup.
    pub async fn send(&self, peer: PeerId, data: &[u8]) -> Result<()> {
        self.send_via(peer, None, data).await
    }

    /// Sends a message in the background, after the ones posted before it.
    /// When the peer can't be reached it is dropped, with those behind it:
    /// [`Event::Connected`] is the moment to ask what was missed.
    pub fn post(&self, peer: PeerId, data: Vec<u8>) {
        /// Far more than ever waits for someone we can reach.
        const MOST: usize = 4096;
        if data.len() > MAX_MESSAGE || !self.is_allowed(&peer) {
            return;
        }
        let mut outbox = self
            .shared
            .outbox
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(waiting) = outbox.get_mut(&peer) {
            if waiting.len() < MOST {
                waiting.push_back(data);
            }
            return;
        }
        outbox.insert(peer, VecDeque::from([data]));
        drop(outbox);
        let node = self.clone();
        self.rt.spawn(async move { node.empty_outbox(peer).await });
    }

    async fn empty_outbox(&self, peer: PeerId) {
        let outbox = || {
            self.shared
                .outbox
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        };
        loop {
            let data = {
                let mut all = outbox();
                match all.get_mut(&peer).and_then(VecDeque::pop_front) {
                    Some(d) => d,
                    None => {
                        all.remove(&peer);
                        return;
                    }
                }
            };
            // Again once, if the connection ended under it.
            for again in [true, false] {
                if self.connection(peer, None).await.is_err() {
                    outbox().remove(&peer);
                    return;
                }
                let sent = self.send_stream(peer, StreamKind::Message, &data).await;
                if sent.is_ok() || !again {
                    break;
                }
            }
        }
    }

    pub async fn send_via(&self, peer: PeerId, addr: Option<&[u8]>, data: &[u8]) -> Result<()> {
        if data.len() > MAX_MESSAGE {
            return Err(Error::Net("message too large".into()));
        }
        let addr = addr.map(decode_addr).transpose()?;
        self.connection(peer, addr).await?;
        self.send_stream(peer, StreamKind::Message, data).await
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
                .map_err(connect_err)?;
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

    /// For tests: closes every connection, as a lost network would.
    #[doc(hidden)]
    pub fn drop_links(&self) {
        let conns = self
            .shared
            .conns
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for c in conns.values() {
            c.close(3u32.into(), b"test");
        }
    }

    pub async fn shutdown(&self) {
        // The sink usually holds a clone of this node: let go of it, or the
        // endpoint (and its port) would never be freed.
        self.shared
            .sink
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let _ = self.router.shutdown().await;
    }
}

/// For tests: the address of `peer` reached at `ip` only.
#[doc(hidden)]
pub fn direct_addr(peer: PeerId, ip: std::net::SocketAddr) -> Vec<u8> {
    let addr = EndpointAddr::new(key_of(peer).expect("valid peer key")).with_ip_addr(ip);
    postcard::to_allocvec(&addr).expect("address always serializes")
}

fn decode_addr(bytes: &[u8]) -> Result<EndpointAddr> {
    postcard::from_bytes(bytes).map_err(|_| Error::BadAddress)
}

fn sink_of(shared: &Shared) -> Option<Arc<dyn MediaSink>> {
    shared
        .sink
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

async fn datagram_loop(
    conn: Connection,
    peer: PeerId,
    media: mpsc::Sender<Media>,
    shared: Arc<Shared>,
) {
    while let Ok(data) = conn.read_datagram().await {
        match sink_of(&shared) {
            Some(s) => s.datagram(peer, &data),
            None => {
                let _ = media.try_send(Media::Datagram { from: peer, data });
            }
        }
    }
}

async fn read_loop(
    conn: Connection,
    peer: PeerId,
    events: mpsc::Sender<Event>,
    media: mpsc::Sender<Media>,
    shared: Arc<Shared>,
) {
    let _ = events.send(Event::Connected { peer }).await;
    while let Ok(mut recv) = conn.accept_uni().await {
        let events = events.clone();
        let media = media.clone();
        let shared = shared.clone();
        tokio::spawn(async move {
            let mut kind = [0u8];
            if recv.read_exact(&mut kind).await.is_err() {
                return;
            }
            match kind[0] {
                k if k == StreamKind::Message as u8 => match recv.read_to_end(MAX_MESSAGE).await {
                    Ok(data) => {
                        let _ = events.send(Event::Message { from: peer, data }).await;
                    }
                    Err(e) => tracing::debug!("dropped message from {peer:?}: {e}"),
                },
                k if k == StreamKind::Frame as u8 => {
                    if let Ok(data) = recv.read_to_end(MAX_FRAME).await {
                        match sink_of(&shared) {
                            Some(s) => s.frame(peer, data),
                            None => {
                                let _ = media.try_send(Media::Frame { from: peer, data });
                            }
                        }
                    }
                }
                k if k == StreamKind::File as u8 => {
                    let _ = media
                        .send(Media::File {
                            from: peer,
                            stream: recv,
                        })
                        .await;
                }
                _ => {}
            }
        });
    }
    let gone = shared
        .conns
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&peer)
        .is_none_or(|c| c.close_reason().is_some());
    if gone {
        let _ = events.send(Event::Disconnected { peer }).await;
    }
}

#[derive(Debug, Clone)]
struct MainProtocol {
    shared: Arc<Shared>,
    events: mpsc::Sender<Event>,
    media: mpsc::Sender<Media>,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Shared")
    }
}

impl ProtocolHandler for MainProtocol {
    async fn accept(&self, conn: Connection) -> std::result::Result<(), AcceptError> {
        let peer = peer_of(conn.remote_id());
        if !self
            .shared
            .allow
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&peer)
        {
            conn.close(2u32.into(), b"not allowed");
            return Ok(());
        }
        self.shared
            .conns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(peer, conn.clone());
        self.shared.arrived.notify_waiters();
        tokio::spawn(datagram_loop(
            conn.clone(),
            peer,
            self.media.clone(),
            self.shared.clone(),
        ));
        read_loop(
            conn,
            peer,
            self.events.clone(),
            self.media.clone(),
            self.shared.clone(),
        )
        .await;
        Ok(())
    }
}

/// The path a connection uses right now.
#[derive(Debug, Clone)]
pub struct LinkInfo {
    pub rtt: Duration,
    /// Straight to the peer (otherwise through a relay server).
    pub direct: bool,
    /// The relay server's host, when the path goes through one.
    pub relay: Option<String>,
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
        let (id, n, rx, _media) = node_with_media().await;
        (id, n, rx)
    }

    async fn node_with_media() -> (Identity, Node, mpsc::Receiver<Event>, mpsc::Receiver<Media>) {
        let id = Identity::generate().unwrap();
        let s = Node::spawn(
            &id.secret(),
            Config {
                use_relays: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        (id, s.node, s.events, s.media)
    }

    /// A peer speaking older releases' protocols, ready to accept.
    async fn old_peer() -> (Router, Arc<std::sync::atomic::AtomicBool>) {
        #[derive(Debug, Clone)]
        struct Old(Arc<std::sync::atomic::AtomicBool>);
        impl ProtocolHandler for Old {
            async fn accept(&self, _: Connection) -> std::result::Result<(), AcceptError> {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }
        }
        let reached = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ep = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .bind()
            .await
            .unwrap();
        let router = Router::builder(ep)
            .accept(b"zerocukru/main/1", Old(reached.clone()))
            .accept(b"zerocukru/join/1", Old(reached.clone()))
            .accept(b"zerocukru/main/2", Old(reached.clone()))
            .accept(b"zerocukru/join/2", Old(reached.clone()))
            .accept(b"zerocukru/main/1.0.2", Old(reached.clone()))
            .spawn();
        (router, reached)
    }

    /// Our own lookup alone is enough: A publishes only to it, B looks up
    /// only there, and B reaches A knowing nothing but A's id.
    /// `cargo test --release -p zc-net found_through_own_lookup -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn found_through_own_lookup() {
        #[derive(Debug, Clone)]
        struct Hi;
        impl ProtocolHandler for Hi {
            async fn accept(&self, c: Connection) -> std::result::Result<(), AcceptError> {
                c.closed().await;
                Ok(())
            }
        }
        let own = || -> iroh::RelayUrl { OWN_LOOKUP.parse().unwrap() };
        let a = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Default)
            .address_lookup(PkarrPublisher::builder(own().into()))
            .bind()
            .await
            .unwrap();
        a.online().await;
        let a_id = a.id();
        let _router = Router::builder(a).accept(b"zc-own-lookup", Hi).spawn();
        let b = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Default)
            .address_lookup(PkarrResolver::builder(own().into()))
            .bind()
            .await
            .unwrap();
        b.online().await;
        let t = std::time::Instant::now();
        loop {
            match tokio::time::timeout(Duration::from_secs(10), b.connect(a_id, b"zc-own-lookup"))
                .await
            {
                Ok(Ok(c)) => {
                    println!("connected through our own lookup in {:?}", t.elapsed());
                    c.close(0u32.into(), b"done");
                    break;
                }
                other => {
                    assert!(
                        t.elapsed() < Duration::from_secs(60),
                        "never found: {other:?}"
                    );
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        }
    }

    /// A note is found by its key alone, in each service by itself, and
    /// another key finds nothing.
    /// `cargo test --release -p zc-net a_note_is_found -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn a_note_is_found() {
        let id = Identity::generate().unwrap();
        let s = Node::spawn(&id.secret(), Config::default()).await.unwrap();
        let place = Identity::generate().unwrap().secret();
        let text = "a".repeat(235);
        let note = s.node.publish_note(&place, &text).unwrap();
        assert!(note.is_some());
        let t = std::time::Instant::now();
        assert_eq!(s.node.find_note(&place).await.as_ref(), Some(&text));
        println!("found after {:?}", t.elapsed());
        let ep = s.node.router.endpoint();
        for service in note_services().unwrap() {
            let dns = ep.dns_resolver().unwrap().clone();
            let client = PkarrRelayClient::new(service.clone(), ep.tls_config().clone(), dns);
            let mut tries = 0;
            let packet = loop {
                match client.resolve(SecretKey::from_bytes(&place).public()).await {
                    Ok(p) => break p,
                    Err(e) if tries == 30 => panic!("{service}: {e:?}"),
                    Err(_) => tries += 1,
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            };
            println!("{service} has it after {:?}", t.elapsed());
            let info = EndpointInfo::from_pkarr_signed_packet(&packet).unwrap();
            assert_eq!(info.user_data().unwrap().as_ref(), text, "{service}");
        }
        let other = Identity::generate().unwrap().secret();
        assert_eq!(s.node.find_note(&other).await, None);
        s.node.shutdown().await;
    }

    /// Two nodes on the real internet find each other by peer id alone,
    /// through n0's DNS or the DHT.
    /// `cargo test --release -p zc-net found_through_lookup -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn found_through_lookup() {
        found(false).await;
    }

    /// The same past a VPN (or just past nothing, without one).
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn found_through_lookup_around_a_vpn() {
        found(true).await;
    }

    /// The next event that isn't about the connection itself.
    async fn message(rx: &mut mpsc::Receiver<Event>) -> Option<Event> {
        loop {
            match rx.recv().await {
                Some(Event::Connected { .. } | Event::Disconnected { .. }) => {}
                e => return e,
            }
        }
    }

    /// What is posted at once arrives in order over one connection, also
    /// when there was none yet; an ended one is noticed.
    #[tokio::test]
    async fn posted_messages_share_one_connection() {
        let (_, a, mut arx) = node().await;
        let (_, b, mut brx) = node().await;
        a.allow(b.peer_id());
        b.allow(a.peer_id());
        a.remember_addr(b.peer_id(), &b.addr_bytes());
        for i in 0..50u8 {
            a.post(b.peer_id(), vec![i]);
        }
        let (mut connected, mut got) = (0, vec![]);
        while got.len() < 50 {
            match brx.recv().await.unwrap() {
                Event::Connected { .. } => connected += 1,
                Event::Message { data, .. } => got.push(data[0]),
                _ => panic!(),
            }
        }
        // Streams are read side by side, so neighbours may swap here.
        got.sort_unstable();
        assert_eq!(got, (0..50).collect::<Vec<u8>>());
        assert_eq!(connected, 1);
        assert!(matches!(arx.recv().await, Some(Event::Connected { .. })));
        b.drop_links();
        let gone = tokio::time::timeout(Duration::from_secs(5), arx.recv()).await;
        assert!(matches!(gone, Ok(Some(Event::Disconnected { .. }))));
        a.shutdown().await;
        b.shutdown().await;
    }

    async fn found(around_vpn: bool) {
        let spawn = || async {
            let id = Identity::generate().unwrap();
            let config = Config {
                around_vpn,
                ..Default::default()
            };
            let s = Node::spawn(&id.secret(), config).await.unwrap();
            assert_eq!(s.node.around().is_some(), around_vpn);
            (s.node, s.events)
        };
        let (a, _arx) = spawn().await;
        let (b, mut brx) = spawn().await;
        a.allow(b.peer_id());
        b.allow(a.peer_id());
        a.online().await;
        b.online().await;
        // Give B's record time to reach the DHT.
        tokio::time::sleep(Duration::from_secs(5)).await;
        let t = std::time::Instant::now();
        let mut sent = false;
        for _ in 0..12 {
            match tokio::time::timeout(Duration::from_secs(10), a.send(b.peer_id(), b"hi")).await {
                Ok(Ok(())) => {
                    sent = true;
                    break;
                }
                Ok(Err(e)) => println!("not yet: {e}"),
                Err(_) => println!("not yet: timed out"),
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        assert!(sent, "never found B");
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(10), message(&mut brx)).await,
            Ok(Some(Event::Message { .. }))
        ));
        println!("found and reached in {:.1}s", t.elapsed().as_secs_f64());
        tokio::time::sleep(Duration::from_secs(5)).await;
        println!("link: {:?}", a.link(&b.peer_id()));
        println!(
            "relays: {:?}",
            a.router.endpoint().addr().relay_urls().collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn other_versions_cannot_connect() {
        let (old, reached) = old_peer().await;
        let (_, new, _) = node().await;
        // New to old: refused, with a message that says why.
        let old_addr = postcard::to_allocvec(&old.endpoint().addr()).unwrap();
        let err = new.request_join(&old_addr, b"hi").await.unwrap_err();
        assert!(err.to_string().contains("older than 1.1.0"), "{err}");
        // Old to new, on every old protocol: refused too.
        for alpn in [
            &b"zerocukru/main/1"[..],
            b"zerocukru/join/1",
            b"zerocukru/main/2",
            b"zerocukru/join/2",
            b"zerocukru/main/1.0.2",
        ] {
            let res = old
                .endpoint()
                .connect(new.router.endpoint().addr(), alpn)
                .await;
            assert!(res.is_err(), "old build got through on {alpn:?}");
        }
        assert!(!reached.load(std::sync::atomic::Ordering::SeqCst));
        new.shutdown().await;
        old.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn keeps_its_port_after_a_restart() {
        let id = Identity::generate().unwrap();
        let config = |port| Config {
            use_relays: false,
            port,
            ..Default::default()
        };
        let s = Node::spawn(&id.secret(), config(None)).await.unwrap();
        let port = s.node.port().unwrap();
        s.node.shutdown().await;
        drop(s);
        let s = Node::spawn(&id.secret(), config(Some(port))).await.unwrap();
        assert_eq!(s.node.port(), Some(port));
        s.node.shutdown().await;
    }

    #[tokio::test]
    async fn media_datagrams_frames_and_files() {
        let (_, a, _arx, _amx) = node_with_media().await;
        let (_, b, mut brx, mut bmx) = node_with_media().await;
        a.allow(b.peer_id());
        b.allow(a.peer_id());
        // A message first, so the connection (and B's address) exists.
        a.send_via(b.peer_id(), Some(&b.addr_bytes()), b"hi")
            .await
            .unwrap();
        assert!(matches!(
            message(&mut brx).await,
            Some(Event::Message { .. })
        ));

        // Only the arrival matters here, not the delivery report.
        drop(a.send_frame(b.peer_id(), &[7u8; 200_000]).await.unwrap());
        let Some(Media::Frame { from, data }) = bmx.recv().await else {
            panic!()
        };
        assert_eq!((from, data.len()), (a.peer_id(), 200_000));

        let mut f = a.open_file(b.peer_id()).await.unwrap();
        f.write_all(b"file body").await.unwrap();
        f.finish().unwrap();
        let Some(Media::File { mut stream, .. }) = bmx.recv().await else {
            panic!()
        };
        assert_eq!(stream.read_to_end(1024).await.unwrap(), b"file body");

        // Datagrams are unreliable; on loopback a few tries are plenty.
        let mut got = None;
        for _ in 0..20 {
            a.send_datagram(b.peer_id(), Bytes::from_static(b"voice"));
            if let Ok(Some(m)) = tokio::time::timeout(Duration::from_millis(100), bmx.recv()).await
            {
                got = Some(m);
                break;
            }
        }
        let Some(Media::Datagram { data, .. }) = got else {
            panic!("no datagram")
        };
        assert_eq!(&data[..], b"voice");
        a.shutdown().await;
        b.shutdown().await;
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
            let Some(Event::Message { from, data }) = message(&mut brx).await else {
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
