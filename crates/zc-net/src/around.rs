//! Going around a VPN: finds the network card a VPN runs on top of, so our
//! traffic can leave through it directly. A VPN only becomes the default
//! route; Windows sends whatever is bound to another card's address out
//! through that card.
//!
//! UDP is simply bound to it. Relays and lookups are dialled by iroh, which
//! can't be told an address, but takes a proxy: [`tunnel`] is one on this PC.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpSocket, TcpStream};

/// A network card in use.
#[derive(Clone, Debug)]
struct Card {
    /// What the maker calls it.
    name: String,
    address: Option<Ipv4Addr>,
    /// It has a way out to the internet of its own.
    gateway: bool,
    /// Cable, Wi-Fi or mobile, as it says itself.
    physical_kind: bool,
    /// Windows sees a device behind it.
    hardware: bool,
    /// Lower is preferred by Windows.
    metric: u32,
}

/// Some VPN adapters pass for a cable.
fn sounds_like_a_vpn(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "vpn",
        "tap-",
        "wintun",
        "wireguard",
        "amnezia",
        "tunnel",
        "openvpn",
        "zerotier",
        "tailscale",
    ]
    .iter()
    .any(|w| name.contains(w))
}

/// The card the internet really comes through. Virtual ones count only
/// without a real one: with Hyper-V, a virtual switch holds the address.
fn pick(cards: &[Card]) -> Option<Ipv4Addr> {
    cards
        .iter()
        .filter(|c| c.gateway && c.physical_kind && !sounds_like_a_vpn(&c.name))
        .filter(|c| c.address.is_some())
        .min_by_key(|c| (!c.hardware, c.metric))?
        .address
}

/// Our address on the real network, or `None` while there is none.
pub fn address() -> Option<Ipv4Addr> {
    pick(&cards())
}

#[cfg(not(windows))]
fn cards() -> Vec<Card> {
    vec![]
}

#[cfg(windows)]
fn cards() -> Vec<Card> {
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER,
        GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, GetIfEntry2, IP_ADAPTER_ADDRESSES_LH,
        MIB_IF_ROW2,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

    /// Ethernet, Wi-Fi and the two mobile broadband kinds.
    const KINDS: [u32; 4] = [6, 71, 243, 244];
    let flags = GAA_FLAG_INCLUDE_GATEWAYS
        | GAA_FLAG_SKIP_ANYCAST
        | GAA_FLAG_SKIP_MULTICAST
        | GAA_FLAG_SKIP_DNS_SERVER;
    // u64s, as the structures need their alignment.
    let mut room: Vec<u64> = vec![0; 4096];
    let mut found = vec![];
    for _ in 0..3 {
        let mut size = (room.len() * 8) as u32;
        let first = room.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: the buffer is aligned and as large as we say.
        let r = unsafe {
            GetAdaptersAddresses(AF_INET as u32, flags, std::ptr::null(), first, &mut size)
        };
        if r == ERROR_BUFFER_OVERFLOW {
            room = vec![0; size as usize / 8 + 512];
            continue;
        }
        if r != NO_ERROR {
            return vec![];
        }
        let mut next = first.cast_const();
        // SAFETY: Windows filled a linked list that lies within `room`, with
        // null at its end; its texts end with a zero.
        while let Some(a) = unsafe { next.as_ref() } {
            next = a.Next;
            if a.OperStatus != IfOperStatusUp {
                continue;
            }
            let address = unsafe {
                a.FirstUnicastAddress
                    .as_ref()
                    .and_then(|u| u.Address.lpSockaddr.as_ref())
                    .filter(|s| s.sa_family == AF_INET)
                    .map(|s| {
                        let v4 = &*std::ptr::from_ref(s).cast::<SOCKADDR_IN>();
                        Ipv4Addr::from(u32::from_be(v4.sin_addr.S_un.S_addr))
                    })
            };
            let name = unsafe {
                let n = (0..256).take_while(|i| *a.Description.add(*i) != 0).count();
                String::from_utf16_lossy(std::slice::from_raw_parts(a.Description, n))
            };
            // SAFETY: a plain structure, filled for the card in InterfaceLuid.
            let hardware = unsafe {
                let mut row: MIB_IF_ROW2 = std::mem::zeroed();
                row.InterfaceLuid = a.Luid;
                GetIfEntry2(&mut row) == NO_ERROR
                    && row.InterfaceAndOperStatusFlags._bitfield & 1 != 0
            };
            found.push(Card {
                name,
                address: address.filter(|a| !a.is_link_local() && !a.is_loopback()),
                gateway: !a.FirstGatewayAddress.is_null(),
                physical_kind: KINDS.contains(&a.IfType),
                hardware,
                metric: a.Ipv4Metric,
            });
        }
        break;
    }
    found
}

/// A relay may take this long to answer around the VPN. After that the
/// normal way is tried: a VPN's kill switch may block the other.
const AROUND_WAIT: Duration = Duration::from_secs(4);
const DIAL_WAIT: Duration = Duration::from_secs(10);

/// Starts an HTTP proxy on this PC whose connections leave through `from`,
/// and gives its address. It only passes on what goes to `hosts` (or below
/// them) at the HTTPS port, so other programs gain nothing from it.
pub(crate) async fn tunnel(from: Ipv4Addr, hosts: Vec<String>) -> std::io::Result<SocketAddr> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let at = listener.local_addr()?;
    let hosts = std::sync::Arc::new(hosts);
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((client, _)) => {
                    let hosts = hosts.clone();
                    tokio::spawn(async move {
                        if let Err(e) = pass_on(client, from, &hosts).await {
                            tracing::debug!("tunnel: {e}");
                        }
                    });
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
            }
        }
    });
    Ok(at)
}

/// Where a request asks to go, if we go there.
fn target(request: &str, hosts: &[String]) -> Option<String> {
    let mut words = request.lines().next()?.split(' ');
    if words.next()? != "CONNECT" {
        return None;
    }
    let host = words.next()?.strip_suffix(":443")?;
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    hosts
        .iter()
        .any(|h| {
            host == *h
                || host
                    .strip_suffix(h.as_str())
                    .is_some_and(|s| s.ends_with('.'))
        })
        .then_some(host)
}

async fn pass_on(mut client: TcpStream, from: Ipv4Addr, hosts: &[String]) -> std::io::Result<()> {
    let mut request = Vec::new();
    let read = async {
        // Byte by byte: what follows the request is not ours to take.
        while !request.ends_with(b"\r\n\r\n") {
            if request.len() > 4096 {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            request.push(client.read_u8().await?);
        }
        Ok::<_, std::io::Error>(())
    };
    tokio::time::timeout(DIAL_WAIT, read).await??;
    let Some(host) = target(&String::from_utf8_lossy(&request), hosts) else {
        return client.write_all(b"HTTP/1.1 403 Forbidden\r\n\r\n").await;
    };
    let mut server = match dial(&host, 443, from).await {
        Ok(s) => s,
        Err(e) => {
            client
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n")
                .await?;
            return Err(e);
        }
    };
    let _ = client.set_nodelay(true);
    let _ = server.set_nodelay(true);
    client.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await?;
    copy_bidirectional(&mut client, &mut server).await?;
    Ok(())
}

async fn dial(host: &str, port: u16, from: Ipv4Addr) -> std::io::Result<TcpStream> {
    let around = async {
        let mut last = std::io::Error::from(std::io::ErrorKind::NotFound);
        for to in tokio::net::lookup_host((host, port)).await? {
            if !to.is_ipv4() {
                continue;
            }
            let socket = TcpSocket::new_v4()?;
            socket.bind(SocketAddrV4::new(from, 0).into())?;
            match socket.connect(to).await {
                Ok(s) => return Ok(s),
                Err(e) => last = e,
            }
        }
        Err(last)
    };
    match tokio::time::timeout(AROUND_WAIT, around).await {
        Ok(Ok(s)) => Ok(s),
        _ => tokio::time::timeout(DIAL_WAIT, TcpStream::connect((host, port))).await?,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(name: &str, last: u8, gateway: bool, hardware: bool, metric: u32) -> Card {
        Card {
            name: name.into(),
            address: Some(Ipv4Addr::new(10, 0, 0, last)),
            gateway,
            physical_kind: true,
            hardware,
            metric,
        }
    }

    #[test]
    fn the_real_card_wins_over_a_vpn() {
        let ip = |last| Some(Ipv4Addr::new(10, 0, 0, last));
        let wifi = card("MediaTek Wi-Fi 6", 1, true, true, 35);
        let cable = card("Realtek PCIe GbE", 2, true, true, 25);
        // An OpenVPN one passes for a cable, and Windows prefers it.
        let tap = card("TAP-Windows Adapter V9", 3, true, false, 1);
        let mut wintun = card("AmneziaVPN", 4, true, false, 1);
        wintun.physical_kind = false;
        let virtual_switch = card("Hyper-V Virtual Ethernet Adapter", 5, true, false, 5);
        let unplugged = card("Intel Ethernet", 6, false, true, 1);
        let all = [
            tap.clone(),
            wintun.clone(),
            virtual_switch.clone(),
            unplugged.clone(),
        ];
        assert_eq!(
            pick(&[&all[..], std::slice::from_ref(&wifi)].concat()),
            ip(1)
        );
        assert_eq!(pick(&[&all[..], &[wifi, cable]].concat()), ip(2));
        assert_eq!(pick(&all), ip(5), "Hyper-V holds the real address");
        assert_eq!(pick(&[tap, wintun, unplugged]), None);
    }

    #[test]
    fn the_tunnel_only_goes_to_our_servers() {
        let hosts = ["iroh.link".to_string(), "a.example".to_string()];
        let to = |line: &str| target(&format!("{line} HTTP/1.1\r\nHost: x\r\n\r\n"), &hosts);
        assert_eq!(
            to("CONNECT euc1-1.relay.n0.iroh.link.:443").as_deref(),
            Some("euc1-1.relay.n0.iroh.link")
        );
        assert_eq!(to("CONNECT a.example:443").as_deref(), Some("a.example"));
        for no in [
            "CONNECT evil-iroh.link:443",
            "CONNECT iroh.link.evil.com:443",
            "CONNECT a.example:22",
            "CONNECT 192.168.0.1:443",
            "GET http://a.example/",
            "",
        ] {
            assert_eq!(to(no), None, "{no}");
        }
    }

    /// On this PC, over the real internet: leaves by the card's own address.
    #[tokio::test]
    #[ignore]
    async fn a_connection_leaves_through_the_card() {
        let from = address().expect("no network card found");
        println!("{:#?}", cards());
        let s = dial("euc1-1.relay.n0.iroh.link", 443, from).await.unwrap();
        assert_eq!(s.local_addr().unwrap().ip(), from);
    }
}
