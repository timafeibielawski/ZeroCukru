//! LAN play during calls: carries the packets of the virtual network card
//! (see `zc_lan`) to and from the people in the call, over the same
//! encrypted connections as their voices.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::PoisonError;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use zc_core::{GroupId, PeerId};
use zc_net::{Bytes, Node};

/// Everyone tells the others this often that they are on the LAN.
const HERE_EVERY: Duration = Duration::from_secs(3);
const GONE_AFTER: Duration = Duration::from_secs(10);
#[cfg(windows)]
const RETRY: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum State {
    /// Not in a call, or turned off.
    #[default]
    Off,
    /// Windows has to be asked once, and wasn't or said no.
    NeedsSetup,
    /// Windows is asking.
    SettingUp,
    Starting,
    On,
    Failed(String),
}

/// For the window: how it goes, our address, and everyone reachable.
#[derive(Clone, Debug, Default)]
pub struct View {
    pub state: State,
    pub me: Option<Ipv4Addr>,
    pub friends: HashMap<[u8; 32], Ipv4Addr>,
}

pub struct Lan {
    node: Node,
    rt: tokio::runtime::Handle,
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    /// Remembers that Windows was asked already, so a no stays a no. The
    /// switch in Settings; `None` until the window has allowed it at all.
    asked: Option<PathBuf>,
    call: Option<Call>,
    state: State,
    /// Packets for this PC, while the card is up.
    to_card: Option<mpsc::Sender<Vec<u8>>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

struct Call {
    group: GroupId,
    me: Ipv4Addr,
    /// Everyone else in the call.
    peers: HashMap<PeerId, Ipv4Addr>,
    /// When we last heard from each on the LAN.
    seen: HashMap<PeerId, Instant>,
}

impl Lan {
    pub(crate) fn new(node: Node) -> Arc<Self> {
        Arc::new(Self {
            node,
            rt: tokio::runtime::Handle::current(),
            inner: Mutex::default(),
        })
    }

    /// Turns LAN play on (with where to remember having asked) or off. Off
    /// until told otherwise: tests and the terminal client never touch the
    /// network settings of the PC.
    pub fn allow(self: &Arc<Self>, asked: Option<PathBuf>) {
        let mut i = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if i.asked == asked {
            return;
        }
        i.asked = asked;
        i.stop();
        self.start(&mut i);
    }

    /// We are in voice in `group` with `peers`. `members`: the whole group,
    /// for the addresses.
    pub(crate) fn sync(
        self: &Arc<Self>,
        group: GroupId,
        me: PeerId,
        members: &[PeerId],
        peers: &[PeerId],
    ) {
        let ids: Vec<[u8; 32]> = members.iter().map(|p| p.0).collect();
        let all = zc_lan::addresses(&ids);
        let Some(mine) = all.get(&me.0).copied() else {
            return;
        };
        let peers = peers
            .iter()
            .filter_map(|p| Some((*p, *all.get(&p.0)?)))
            .collect();
        let mut i = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut i.call {
            Some(c) if c.group == group && c.me == mine => c.peers = peers,
            _ => {
                i.stop();
                i.call = Some(Call {
                    group,
                    me: mine,
                    peers,
                    seen: HashMap::new(),
                });
                self.start(&mut i);
            }
        }
    }

    pub(crate) fn leave(&self) {
        let mut i = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        i.stop();
        i.call = None;
    }

    pub fn view(&self) -> View {
        let i = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(c) = &i.call else {
            return View::default();
        };
        let there = |p: &PeerId| c.seen.get(p).is_some_and(|t| t.elapsed() < GONE_AFTER);
        View {
            state: i.state.clone(),
            me: (i.state == State::On).then_some(c.me),
            friends: c
                .peers
                .iter()
                .filter(|(p, _)| there(p))
                .map(|(p, ip)| (p.0, *ip))
                .collect(),
        }
    }

    fn start(self: &Arc<Self>, i: &mut Inner) {
        let (Some(asked), Some(c)) = (i.asked.clone(), &i.call) else {
            return;
        };
        i.state = State::Starting;
        i.task = Some(self.rt.spawn(self.clone().run(asked, c.me)));
    }

    fn set(&self, state: State) {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .state = state;
    }

    #[cfg(not(windows))]
    async fn run(self: Arc<Self>, _: PathBuf, _: Ipv4Addr) {
        self.set(State::Failed("only built for Windows".into()));
    }

    /// Keeps the card up for as long as the call lasts (then the task is
    /// ended, which closes the pipe, which takes the card away).
    #[cfg(windows)]
    async fn run(self: Arc<Self>, asked: PathBuf, me: Ipv4Addr) {
        use zc_lan::service;
        if !service::ready() {
            // Once per version of the service, all by itself; after that
            // only when somebody clicks "set up".
            let version = zc_lan::VERSION.to_string();
            let before = std::fs::read_to_string(&asked).unwrap_or_default();
            if before.trim() == version {
                self.set(State::NeedsSetup);
            } else {
                let _ = std::fs::write(&asked, version);
                self.set_up().await;
            }
            while !service::ready() {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        loop {
            self.set(State::Starting);
            let err = match service::connect(me).await {
                Ok(pipe) => {
                    self.carry(pipe).await;
                    "the network card went away".to_string()
                }
                Err(e) => e,
            };
            self.set(State::Failed(err));
            tokio::time::sleep(RETRY).await;
        }
    }

    #[cfg(windows)]
    async fn set_up(&self) {
        self.set(State::SettingUp);
        let done =
            tokio::task::spawn_blocking(|| zc_lan::service::ask(zc_lan::service::SETUP)).await;
        if !matches!(done, Ok(Ok(()))) {
            self.set(State::NeedsSetup);
        }
    }

    /// "Set up" was clicked: asks Windows again.
    #[cfg(windows)]
    pub fn set_up_now(self: &Arc<Self>) {
        let me = self.clone();
        self.rt.spawn(async move { me.set_up().await });
    }
    #[cfg(not(windows))]
    pub fn set_up_now(self: &Arc<Self>) {}

    /// Carries packets between the card at the other end of `card` and the
    /// people in the call, until the card is gone.
    pub(crate) async fn carry(&self, card: impl AsyncRead + AsyncWrite) {
        let (mut r, mut w) = tokio::io::split(card);
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(512);
        {
            let mut i = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            i.to_card = Some(tx);
            i.state = State::On;
        }
        let out = async {
            while let Ok((kind, p)) = zc_lan::read_frame(&mut r).await {
                if kind == zc_lan::PACKET {
                    self.send(&p);
                }
            }
        };
        let back = async {
            while let Some(p) = rx.recv().await {
                if zc_lan::write_frame(&mut w, zc_lan::PACKET, &p)
                    .await
                    .is_err()
                {
                    break;
                }
            }
        };
        let here = async {
            loop {
                let to = self.targets(|_| true);
                self.post(to, &[]);
                tokio::time::sleep(HERE_EVERY).await;
            }
        };
        tokio::select! {
            _ = out => {}
            _ = back => {}
            _ = here => {}
        }
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .to_card = None;
    }

    /// The group and those of its people in the call who are wanted.
    fn targets(&self, want: impl Fn(Ipv4Addr) -> bool) -> Option<(GroupId, Vec<PeerId>)> {
        let i = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let c = i.call.as_ref()?;
        let to = c.peers.iter().filter(|(_, ip)| want(**ip));
        Some((c.group, to.map(|(p, _)| *p).collect()))
    }

    fn post(&self, to: Option<(GroupId, Vec<PeerId>)>, packet: &[u8]) {
        let Some((g, peers)) = to.filter(|t| !t.1.is_empty()) else {
            return;
        };
        let b: Bytes = crate::media::lan_packet(g, packet);
        for p in peers {
            self.node.send_spare_datagram(p, b.clone());
        }
    }

    fn own_port(&self) -> [u16; 1] {
        [self.node.port().unwrap_or(0)]
    }

    /// A packet this PC sent into the LAN.
    fn send(&self, packet: &[u8]) {
        let Some((src, dst)) = zc_lan::check(packet, &self.own_port()) else {
            return;
        };
        let me = self
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .call
            .as_ref()
            .map(|c| c.me);
        if me == Some(src) {
            let all = zc_lan::for_everyone(dst);
            self.post(self.targets(|ip| all || ip == dst), packet);
        }
    }

    /// A packet from `from`, who is in the call with us. Empty: they are on
    /// the LAN.
    pub(crate) fn receive(&self, from: PeerId, packet: &[u8]) {
        let checked = zc_lan::check(packet, &self.own_port());
        let mut i = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(c) = &mut i.call else { return };
        let Some(theirs) = c.peers.get(&from).copied() else {
            return;
        };
        c.seen.insert(from, Instant::now());
        // Nobody speaks for somebody else.
        let ok = checked
            .is_some_and(|(src, dst)| src == theirs && (dst == c.me || zc_lan::for_everyone(dst)));
        if ok && let Some(card) = &i.to_card {
            let _ = card.try_send(packet.to_vec());
        }
    }
}

impl Inner {
    fn stop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
        }
        self.to_card = None;
        self.state = State::Off;
    }
}
