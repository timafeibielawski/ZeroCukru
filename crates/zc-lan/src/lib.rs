//! LAN play: the people in a call share a small network of their own, so
//! games that look for others "on the LAN" find them.
//!
//! Three parts. Here: who has which address, and which packets may pass.
//! [`nic`]: the virtual network card (Wintun). [`service`]: a small Windows
//! service that owns the card, because only administrators may make one;
//! the app talks to it over a named pipe and carries the packets itself.
//!
//! See docs/DESIGN.md, "LAN play".

use std::collections::{HashMap, HashSet};
use std::net::Ipv4Addr;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[cfg(windows)]
pub mod nic;
#[cfg(windows)]
pub mod service;

/// Everyone is in 10.77.0.0/16.
pub const NET: [u8; 2] = [10, 77];
pub const PREFIX: u8 = 16;
/// Small enough that a packet always fits one datagram between two peers.
pub const MTU: usize = 1100;

/// Everyone's address, worked out from their key alone, so nobody has to
/// hand them out: all members get the same answer. Should two people land
/// on the same one, the lower key keeps it and the other moves on.
pub fn addresses(members: &[[u8; 32]]) -> HashMap<[u8; 32], Ipv4Addr> {
    let mut sorted = members.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut taken = HashSet::new();
    let mut out = HashMap::new();
    for id in sorted {
        // Keys are random bytes. Never .0 or .255: some games treat those
        // as broadcast.
        let start = u32::from(id[0]) * 254 + u32::from(id[1]) % 254;
        let free = (0..256 * 254u32)
            .map(|n| (start + n) % (256 * 254))
            .map(|h| Ipv4Addr::new(NET[0], NET[1], (h / 254) as u8, (h % 254 + 1) as u8))
            .find(|ip| taken.insert(*ip));
        if let Some(ip) = free {
            out.insert(id, ip);
        }
    }
    out
}

/// Meant for everybody: broadcast, or multicast (Minecraft announces its
/// worlds that way).
pub fn for_everyone(ip: Ipv4Addr) -> bool {
    ip.is_broadcast() || ip == Ipv4Addr::new(NET[0], NET[1], 255, 255) || ip.is_multicast()
}

const ICMP: u8 = 1;
const TCP: u8 = 6;
const UDP: u8 = 17;

/// Where a packet comes from and goes to, or `None` if it may not pass, in
/// either direction. Friends get to your games, not to your PC: Windows'
/// own services (file sharing, remote desktop, ...) and the usual databases
/// stay out of reach, and so does the chatter Windows sends to every
/// network. `ours`: ZeroCukru's own port; its packets through here would
/// run in circles.
pub fn check(p: &[u8], ours: &[u16]) -> Option<(Ipv4Addr, Ipv4Addr)> {
    if p.len() < 20 || p.len() > MTU || p[0] >> 4 != 4 {
        return None;
    }
    let head = usize::from(p[0] & 15) * 4;
    let total = usize::from(u16::from_be_bytes([p[2], p[3]]));
    if head < 20 || total < head || total != p.len() {
        return None;
    }
    let at = |i: usize| Ipv4Addr::new(p[i], p[i + 1], p[i + 2], p[i + 3]);
    let (src, dst) = (at(12), at(16));
    let proto = p[9];
    let fragment = u16::from_be_bytes([p[6], p[7]]) & 0x1fff;
    let body = &p[head..];
    let ok = match (proto, fragment) {
        (ICMP, _) => true,
        (TCP | UDP, 0) => {
            // The whole header must be here: a sliver could hide the port.
            if body.len() < if proto == TCP { 20 } else { 8 } {
                return None;
            }
            let from = u16::from_be_bytes([body[0], body[1]]);
            let to = u16::from_be_bytes([body[2], body[3]]);
            if proto == TCP {
                // Only opening a connection counts; answers go anywhere.
                let opening = body[13] & 0x12 == 0x02;
                !(opening && private_port(to, true))
            } else {
                !private_port(to, false) && !ours.contains(&to) && !ours.contains(&from)
            }
        }
        // The rest of a split packet. Offset 1 would overwrite the header.
        (TCP | UDP, n) => n > 1,
        _ => false,
    };
    ok.then_some((src, dst))
}

/// Ports that belong to the PC, not to a game.
fn private_port(port: u16, tcp: bool) -> bool {
    match port {
        0..=1023 => true,
        // Discovery and Windows: UPnP, web service discovery, mDNS, LLMNR.
        1900 | 2869 | 3702 | 5040 | 5353 | 5355 | 5357 | 5358 | 7680 => true,
        // Remote control.
        3389 | 5800 | 5900..=5910 | 5985 | 5986 | 47001 => true,
        // Databases, containers and the like, as developers run them.
        1433 | 1434 | 2179 | 2375 | 2376 | 3306 | 5432 | 6379 | 9200 | 11211 | 11434 => true,
        27017 => tcp, // MongoDB; over UDP it's Source game servers.
        // Where Windows' own services listen after starting.
        49664..=49680 => tcp,
        _ => false,
    }
}

// ---- between the app and the service ---------------------------------------

/// What the app and the service say to each other. Raise it when that, or
/// anything the service does, changes: the app then sets it up again.
pub const VERSION: u8 = 1;
/// First thing both ways. App: version, address. Service: version, then an
/// error text, or nothing when the card is up.
pub const HELLO: u8 = 0;
/// An IP packet.
pub const PACKET: u8 = 1;

pub async fn write_frame(
    w: &mut (impl AsyncWrite + Unpin),
    kind: u8,
    data: &[u8],
) -> std::io::Result<()> {
    let len = u16::try_from(data.len() + 1).map_err(|_| std::io::ErrorKind::InvalidInput)?;
    let mut b = Vec::with_capacity(data.len() + 3);
    b.extend_from_slice(&len.to_le_bytes());
    b.push(kind);
    b.extend_from_slice(data);
    w.write_all(&b).await
}

pub async fn read_frame(r: &mut (impl AsyncRead + Unpin)) -> std::io::Result<(u8, Vec<u8>)> {
    let len = usize::from(r.read_u16_le().await?);
    if len == 0 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    let kind = r.read_u8().await?;
    let mut data = vec![0; len - 1];
    r.read_exact(&mut data).await?;
    Ok((kind, data))
}

/// A bare UDP packet, for tests here and in the app.
#[doc(hidden)]
pub fn test_packet(src: Ipv4Addr, dst: Ipv4Addr, from: u16, to: u16, data: &[u8]) -> Vec<u8> {
    let mut p = vec![0; 28];
    let len = (28 + data.len()) as u16;
    p[0] = 0x45;
    p[2..4].copy_from_slice(&len.to_be_bytes());
    p[8] = 64;
    p[9] = UDP;
    p[12..16].copy_from_slice(&src.octets());
    p[16..20].copy_from_slice(&dst.octets());
    p[20..22].copy_from_slice(&from.to_be_bytes());
    p[22..24].copy_from_slice(&to.to_be_bytes());
    p[24..26].copy_from_slice(&(len - 20).to_be_bytes());
    p.extend_from_slice(data);
    let sum = !header_sum(&p);
    p[10..12].copy_from_slice(&sum.to_be_bytes());
    p
}

/// Adds up a plain IPv4 header; 0xffff when its checksum is right.
#[doc(hidden)]
pub fn header_sum(p: &[u8]) -> u16 {
    let words = p[..20].chunks(2);
    let sum: u32 = words
        .map(|w| u32::from(u16::from_be_bytes([w[0], w[1]])))
        .sum();
    ((sum & 0xffff) + (sum >> 16)) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Ipv4Addr = Ipv4Addr::new(10, 77, 1, 2);
    const B: Ipv4Addr = Ipv4Addr::new(10, 77, 3, 4);

    fn tcp(to: u16, flags: u8) -> Vec<u8> {
        let mut p = test_packet(A, B, 50000, to, &[0; 12]);
        p[9] = TCP;
        p[33] = flags;
        p
    }

    #[test]
    fn everyone_works_out_the_same_addresses() {
        let id = |a: u8, b: u8, c: u8| {
            let mut i = [c; 32];
            (i[0], i[1]) = (a, b);
            i
        };
        // Two on the same spot, and one at the very end of the range.
        let m = [id(5, 9, 1), id(5, 9, 2), id(5, 10, 0), id(255, 253, 0)];
        let all = addresses(&m);
        let mut back = m;
        back.reverse();
        assert_eq!(all, addresses(&back));
        assert_eq!(all[&m[0]], Ipv4Addr::new(10, 77, 5, 10));
        let distinct: HashSet<_> = all.values().collect();
        assert_eq!(distinct.len(), 4);
        for ip in all.values() {
            assert!(!matches!(ip.octets()[3], 0 | 255) && !for_everyone(*ip));
        }
    }

    #[test]
    fn games_pass_and_windows_stays_private() {
        let udp = |to| check(&test_packet(A, B, 50000, to, b"hi"), &[]);
        assert_eq!(udp(27015), Some((A, B)));
        assert_eq!(udp(4445), Some((A, B)));
        assert_eq!(udp(27017), Some((A, B)));
        for p in [53, 137, 138, 1900, 3389, 5353, 5355] {
            assert_eq!(udp(p), None, "udp {p}");
        }
        assert!(check(&tcp(25565, 2), &[]).is_some());
        assert!(check(&tcp(55123, 2), &[]).is_some());
        for p in [22, 80, 135, 139, 445, 3389, 5985, 49664, 27017] {
            assert_eq!(check(&tcp(p, 2), &[]), None, "tcp {p}");
            // SYN with odd flags beside it opens a connection too.
            assert_eq!(check(&tcp(p, 0x2a), &[]), None, "tcp {p}");
        }
    }

    #[test]
    fn our_own_traffic_never_goes_round() {
        let p = test_packet(A, B, 41000, 42000, b"quic");
        assert!(check(&p, &[]).is_some());
        assert_eq!(check(&p, &[41000]), None);
        assert_eq!(check(&p, &[42000]), None);
    }

    #[test]
    fn broken_packets_are_refused() {
        let good = test_packet(A, B, 1, 25565, b"hello");
        assert!(check(&good, &[]).is_some());
        for n in 0..good.len() {
            assert_eq!(check(&good[..n], &[]), None);
        }
        let edit = |i: usize, v: u8| {
            let mut p = good.clone();
            p[i] = v;
            check(&p, &[])
        };
        assert_eq!(edit(0, 0x65), None, "IPv6");
        assert_eq!(edit(0, 0x44), None, "short header");
        assert_eq!(edit(0, 0x4f), None, "header past the end");
        assert_eq!(edit(9, 2), None, "IGMP");
        // A piece that would write over the header of the first.
        assert_eq!(edit(7, 1), None);
        assert!(edit(7, 100).is_some());
        assert_eq!(check(&test_packet(A, B, 1, 25565, &[0; MTU]), &[]), None);
    }

    #[tokio::test]
    async fn frames_come_out_as_they_went_in() {
        let (mut a, mut b) = tokio::io::duplex(64);
        let big = vec![7; 1000];
        let sent = big.clone();
        tokio::spawn(async move {
            write_frame(&mut a, HELLO, &[]).await.unwrap();
            write_frame(&mut a, PACKET, &sent).await.unwrap();
        });
        assert_eq!(read_frame(&mut b).await.unwrap(), (HELLO, vec![]));
        assert_eq!(read_frame(&mut b).await.unwrap(), (PACKET, big));
        assert!(read_frame(&mut b).await.is_err());
    }
}
