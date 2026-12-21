# ZeroCukru

A peer-to-peer, Discord-like communication app for groups of friends on
Windows: text chat with channels, voice calls, screen and game streaming, and
file sharing. There is no company server in the middle. Every member's PC is
part of the network.

*Zero cukru* is Polish for "zero sugar": everything you need to talk, nothing
added on top.

## The idea

I built ZeroCukru because most group-chat apps are a building you rent a
room in. Your messages, voice
and streams go through the company's servers, which store them, can read
much of them, and can change the rules, the price or the features whenever
they like.

I wanted to start from the other end. A group is just the people in it:

- **Your PCs are the network.** Messages, voice and video go straight from
  one member to another. Nobody runs a server for the group, and nothing
  depends on a company staying in business.
- **Only members get in.** Each account is a key pair on one device. A PC
  only accepts connections from keys the group has let in, so a stranger
  can't even open a connection.
- **Everything is end-to-end encrypted.** Groups use MLS (RFC 9420), the
  standard behind modern secure group messaging. When someone leaves, the
  keys change, so they can't read what comes next.
- **Admins run the group.** Only admins make invites and add or remove
  channels. Only the person who created a group can delete it, and nobody
  can throw them out.
- **Small and fast.** A native Rust program with no built-in web browser.
  It is made for groups of up to about 25 people.

## What it does

- Encrypted group chats with channels, invites and offline catch-up:
  when you come back online, any member who is online sends you what you
  missed.
- Voice calls with the clean-up Discord and Teams use: echo removal, noise
  suppression, automatic volume and a soft voice gate, all switchable.
- Screen, window or game streaming up to 1080p at a steady 25–30 fps, with a
  live viewer count.
- File sharing in verified, resumable pieces, downloaded from every member
  who has the file.
- Automatic updates: a new version replaces the program in place and
  restarts, with no installer to click through.

## Try it

Download the Windows installer or portable app from the
[releases page](https://github.com/timafeibielawski/ZeroCukru/releases).
Create an account, make a group, and send a friend an invite. The app is
unsigned, so Windows may show a SmartScreen warning.

To build it yourself with Rust:

```sh
cargo run --release -p zerocukru --bin zerocukru
```

Windows is the only platform I build and test. The Linux code is still there
for anyone who wants to build it themselves, without support.

## How the communication works

### Finding each other

Every PC has an address that is its public key, not an IP. To reach a friend,
the app has to find out where that key is right now, which changes whenever
they move between home, work or a phone hotspot.

ZeroCukru looks it up two ways: through n0's address lookup (the one iroh
ships with), and in the **BitTorrent mainline DHT**, the same worldwide,
serverless directory that torrent clients use. Millions of computers each
hold a small part of the DHT, so no one owns it and it can't be switched
off. Each PC publishes a small signed record under its key. The record
holds the address of the relay it is reachable through, never its own IP.
In my test, two fresh PCs found each other through the DHT alone in 2.8
seconds.

### Connecting directly

Once two PCs know about each other, they try to connect directly, punching
through home routers (NAT hole-punching). Most pairs succeed. Then the
traffic goes straight between the two PCs over QUIC, encrypted with
TLS 1.3 and checked against the friend's key.

About 10–20% of pairs sit behind strict or carrier-grade NAT and can't
connect directly. For them, traffic goes through a **relay**. A relay only
passes along encrypted bytes and can't read them. The relays are public ones
run by n0, the makers of the iroh networking library, at no charge. Anyone
can run their own instead.

### The protocol (as of 1.1.1)

- **One connection per friend.** iroh's QUIC with standard Cubic congestion
  control, TLS 1.3, and the friend's key checked on both ends. Lookup goes
  through n0's address lookup and the DHT at the same time; whichever
  answers first wins.
- **Two protocol names.** `zerocukru/main/1.1.0` carries all group traffic
  and only lets in keys the group knows. `zerocukru/join/1.1.0` takes one
  short request from someone holding an invite. Both names are frozen at
  1.1.0, so every version from 1.1.0 on talks to every other.
- **Messages that age well.** Everything is encoded with postcard, and new
  kinds of message are only ever added at the end. An older version skips
  what it can't read instead of failing. In 1.1.1 that covers group
  renames and a stream's start time (for the tape counter): a 1.1.0 PC
  simply doesn't show them until it updates.
- Versions up to 1.0.11 used their own version as the protocol name, so
  they only talk to themselves.

### The delivery pipelines

| What | Pipeline |
|---|---|
| Chat, invites, admin changes | Reliable QUIC streams, encrypted by the group's MLS keys. Missed messages are sent by whoever is online when you come back. |
| Voice | Mic → echo removal, noise suppression, auto volume, look-ahead gate → Opus 1.6 at about 40 kbit/s, tuned per call to the worst listener's loss and delay → unreliable datagrams. A lost packet is rebuilt (deep redundancy, then neural concealment), never waited for. On your side every voice gets its own volume and mute, then a place in the room: people sit alternately left and right, spread evenly per side. |
| Screen sharing | Capture → H.264 on the graphics card (or the CPU) → encrypted per frame → split into datagrams → a forwarding tree, where each viewer passes encrypted frames on to 2–3 others, so the streamer's upload stays flat. When frames start queuing the sender drains to 60% of the rate; on slow links it lowers resolution, not frame rate. |
| Files | BLAKE3-checked pieces at lower priority, so they never slow a call, downloaded from every member who has them. Videos, audio and pictures open in the app's own player. |
| Updates | The app checks GitHub releases, downloads the new version, and swaps itself once you're not in a call or a stream. |

## Practical discoveries

Things I learned while building it, most of them by measuring.

**BBR looked better on paper than at home.** QUIC normally uses Cubic
congestion control, which treats every lost packet as a sign of overload
and cuts the sending rate. On simulated lossy links **BBR**, which measures
the real bandwidth and delay instead, did far better, so 1.1.0 used it.
Between real PCs it lost more packets, so 1.1.1 went back to Cubic and the
pre-1.1.0 network setup, keeping the DHT as an extra way to find each other:

| Simulated link | Cubic | BBR |
|---|---|---|
| 12 Mbit/s, 1% loss | 1.1–1.5 Mbit/s, 26.6–30 fps | 6 Mbit/s 1080p, 29.3–29.9 fps |
| 20 Mbit/s, 0.5% loss | 21.4 fps | 28.1 fps |

**The graphics card won't slow down.** NVIDIA's built-in Windows H.264
encoder ignores every bitrate, quality and quantizer setting. It never sends
less than about 4.5 Mbit/s. So on a slow link the app lowers the
**resolution** instead (1080 → 900 → 720 → 540), and switches to the CPU
encoder if the card still sends too much. The frame rate stays put. On a
4 Mbit/s link this took streams from about 15 fps to 26–30 fps.

**Late is worse than missing.** For live video, a frame that arrives late
is useless. When frames start queuing, the sender briefly drops to 60% of
the rate to clear the queue, rather than letting delay pile up.

**Voice pops come from hard edges.** Every click I chased came from sound
starting or stopping too sharply: the gate opening, a packet lost, the
limiter reacting. The fix each time was a short fade. The gate looks 80 ms
ahead and fades in before the word, so the start of a sentence is never cut.

**Why I use the DHT and not a company's directory.** I compared how
others solve "finding each other":

- **Discord, Teams:** everything goes through their servers.
- **Radmin VPN, Hamachi:** a central server introduces PCs, then they
  connect directly or through the company's relays.
- **Steam:** Valve's network (Steam Datagram Relay) does discovery, NAT
  punching and relays. That's why P2P games still need Steam running.
- **BitTorrent:** a DHT that nobody owns, plus direct connections.

ZeroCukru follows the BitTorrent model for discovery, and keeps a relay
only as a fallback for PCs that can't connect directly.

The full design, with the encryption, admins, voice chain and streaming
tree, is in [docs/DESIGN.md](docs/DESIGN.md).

## License

ZeroCukru is under the [Functional Source License 1.1](LICENSE), with
Apache 2.0 as the future licence (FSL-1.1-ALv2).

- You may read, use, change and share the code for anything except a
  competing commercial product or service.
- Two years after each version is released, that version also becomes
  available under the Apache License 2.0, with no limits.
- Versions released before the switch (up to 1.0.11) stay under
  AGPL-3.0-or-later.
