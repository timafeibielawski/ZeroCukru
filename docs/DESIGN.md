# ZeroCukru: system design

This document describes the architecture of ZeroCukru 1.2, the reasoning
behind its main decisions, the measurements that support them, and the known
limitations. The [README](../README.md) gives an overview of the functionality.


## 1. Scope and requirements

The system serves closed groups of up to about 25 people, with these
requirements:

- Decentralisation: no server holds group content or decides on membership.
- Confidentiality: only members can connect, and content is end-to-end
  encrypted.
- Speech quality: intelligible speech at a low bitrate, including under packet
  loss.
- Video clarity: resolution takes priority over frame rate.
- File safety: a received file cannot be executed by accident.
- Low overhead: a native program without an embedded web browser.

Large public communities and the use of one account on several devices are
outside the scope.


## 2. Software structure

The program is written in [Rust](https://www.rust-lang.org/) as a workspace of
separate crates:

| Crate | Responsibility |
|-------|----------------|
| `app` | User interface ([egui](https://github.com/emilk/egui)) and coordination of all parts |
| `zc-core` | Identity and group state |
| `zc-net` | Connections, peer discovery |
| `zc-chat` | Channel logs and synchronisation |
| `zc-voice` | Audio capture, processing, coding and mixing |
| `zc-video` | Screen and camera capture, video coding |
| `zc-files` | Encrypted file storage |
| `zc-radio` | Shared music playback |
| `zc-lan` | Virtual network adapter and its Windows service |
| `zc-platform` | Windows integration |

`zc-tree`, `zc-mail` and `zc-style` are placeholders for planned functions.


## 3. Networking

### 3.1 Identity and transport

Each computer is an [iroh](https://www.iroh.computer/) endpoint, identified by
an Ed25519 public key ([RFC 8032](https://www.rfc-editor.org/rfc/rfc8032)).
Transport is QUIC ([RFC 9000](https://www.rfc-editor.org/rfc/rfc9000)) with
TLS 1.3 ([RFC 8446](https://www.rfc-editor.org/rfc/rfc8446)) and mutual key
verification. Connections from keys outside the user's groups are refused. A
separate protocol accepts a single short request from the holder of a valid
invite.

### 3.2 Peer discovery

A public key does not reveal a network location, so the location is resolved
through four independent mechanisms:

1. A lookup service operated for the project. It accepts only records signed
   by the key they describe and deletes them after 30 days.
2. The lookup service of n0, the developer of iroh.
3. The BitTorrent distributed hash table
   ([BEP 5](https://www.bittorrent.org/beps/bep_0005.html)), which has no
   single operator.
4. Locally stored addresses from earlier sessions, combined with a constant
   UDP port.

Published records contain the address of a relay and never the user's IP
address.

### 3.3 Connection establishment

Direct connections are attempted first by NAT traversal. If the routers
involved prevent this, traffic passes through a relay, which can forward but
not decrypt it. The public relays of n0 are currently used.

An optional setting, off by default, sends this traffic around an active VPN
by binding it to the address of the physical network adapter. Contacts and
relays then see that address instead of the address of the VPN.

Congestion control is CUBIC
([RFC 9438](https://www.rfc-editor.org/rfc/rfc9438)); section 9 explains the
choice. Idle connections send a keep-alive every 30 seconds and are closed
after 90 seconds without a response.

### 3.4 Compatibility and updates

The protocol identifiers have been constant since version 1.1.0, and new
message types are only appended, so older versions can ignore them. Versions up
to 1.0.11 are incompatible with later ones.

The program queries GitHub for new releases every 30 minutes and installs them
without a prompt. Installation is postponed during calls and streams, during
recent input, and for up to 10 minutes while a message is unsent.


## 4. Accounts, groups and messages

### 4.1 Accounts

An account is a key pair stored in a file encrypted with a passphrase. Windows
[DPAPI](https://learn.microsoft.com/en-us/windows/win32/api/dpapi/) retains the
passphrase on the same computer. An account can be exported as a file; without
such a backup it cannot be recovered.

### 4.2 Group agreement

Each group uses Messaging Layer Security (MLS,
[RFC 9420](https://www.rfc-editor.org/rfc/rfc9420)) through
[OpenMLS](https://openmls.tech/). Keys change with the membership: former
members cannot read later messages, and new members cannot read earlier ones.

Administrators issue invites, manage channels, remove members and appoint
other administrators. Only the creator can delete the group, and the creator
cannot be removed. Each change is signed
and verified independently by every member.

In the absence of a server, the order of changes is determined by two
deterministic rules. The online member with the lowest key commits a change,
and of two conflicting commits the one with the lower hash is kept. All members
therefore reach the same state without further negotiation.

### 4.3 Invites

An invite is a token signed by an administrator. It admits one person, expires
after 7 days and is about 350 characters long. A code of 12 characters, of which
the last is a check character, therefore stands for it. Two keys are derived
from the code with Argon2id
([RFC 9106](https://www.rfc-editor.org/rfc/rfc9106)). The first determines under
which address the invite is published in lookup services 1 and 2 of section 3.2,
and the second encrypts it. The services can neither read the invite nor
derive the code from it. The administrator's program has to be running when
the code is used.

### 4.4 Message delivery

Each channel is a signed, append-only log. A returning member obtains the
missing entries from any member who is online. The same exchange, together with
missed key changes, edits, deletions and the current state of the call, takes
place whenever two members connect, so an interrupted connection leaves no gaps.
A lost connection is restored automatically, with increasing intervals between
attempts. Messages to a member are sent in order. Because packet loss can still
let later messages overtake earlier ones, the keys of up to 256 outstanding
messages per sender are retained for this purpose.

Messages older than 90 days are moved to an encrypted archive, and shared files
expire after 30 days. Links are not fetched for previews, since this would
disclose the reader's IP address.


## 5. Voice

### 5.1 Signal processing

The microphone signal passes through these stages:

1. High-pass filter at 90 Hz.
2. Adaptive echo cancellation. The loudspeaker signal serves as reference and is
   aligned with the microphone by clock time. A second stage suppresses the residual
   echo per frequency band, and fades the signal while only the far end is audible.
3. Noise suppression with [RNNoise](https://jmvalin.ca/demo/rnnoise/), and attenuation
   of pauses between words.
4. Automatic gain control, adapted only during speech and limited in noisy
   rooms.
5. Voice focus: attenuation of voices much quieter than the speaker's own, a presence
   boost near 3 kHz, compression and de-essing.
6. Soft limiting.
7. Voice activity gate with 80 ms of look-ahead and 600 ms of hold time.

Stages 2 to 5 can be disabled individually.

### 5.2 Coding and loss recovery

Speech is coded with [Opus](https://opus-codec.org/)
([RFC 6716](https://www.rfc-editor.org/rfc/rfc6716)), version 1.6. The bitrate
follows the worst connection in the call:

| Sound | Good connection | Usual | Bad connection |
|-------|-----------------|-------|----------------|
| Speech | 64 kbit/s | 40 kbit/s | 32 kbit/s |
| Streams and shared music (stereo) | 96 kbit/s | 96 kbit/s | 64 kbit/s |
| Sound-only streams (stereo) | 192 kbit/s | 96 kbit/s | 64 kbit/s |

The highest rate for speech is used in calls with up to four listeners, after
ten seconds without loss or long delays.

Packets are not retransmitted, because a late packet has no value in a
conversation. Instead, losses are handled in this order:

- A jitter buffer of 60 to 240 ms, adapted to each speaker, absorbs delay
  variation.
- Deep redundancy ([DRED](https://arxiv.org/abs/2212.04453)) and copies of
  recent frames allow lost speech to be reconstructed.
- The neural concealment of the decoder fills the remaining gaps.

Listeners report their loss rate, and the sender selects one of three
redundancy levels according to the worst connection in the call.

### 5.3 Playback

Each speaker has an individual volume. Voices are placed slightly left
and right of the centre, in the order in which people joined the call, so that
they are easier to tell apart; a single other voice stays in the centre. A
look-ahead limiter prevents clipping of the sum.


## 6. Video

### 6.1 Capture and coding

Screens and windows are captured with
[Windows Graphics Capture](https://learn.microsoft.com/en-us/windows/uwp/audio-video-camera/screen-capture)
and cameras with
[Media Foundation](https://learn.microsoft.com/en-us/windows/win32/medfound/microsoft-media-foundation-sdk).
Window capture excludes other windows that cover the source. H.264 encoding
runs on the graphics card, or on the processor with
[OpenH264](https://www.openh264.org/) if no hardware encoder is usable.

### 6.2 Adaptation

The resolution stays at 1080p (or that of a smaller source). When bandwidth is
insufficient, the bitrate falls to half of its full value first; below that,
fewer frames are sent, down to about 9 per second, so that text remains
readable. If frames accumulate in the send queue, the sending rate drops to
60% until the queue is empty.

### 6.3 Streams and access

One person can send three streams at once, each with its own encoder and
viewers. Only participants of the call receive them. Viewers see the name of
the shared program, not the window title, which may contain private
information. A shared window carries only the sound of its own program, and a
shared screen carries all sound except that of ZeroCukru, which prevents echo.
Versions before 1.2.6 receive only the first stream of each person.

The sound of a window or screen can also be shared without its picture, for
example to listen to music together. It is then sent at up to 192 kbit/s and
continues while the program is minimized or in the tray, until the program
closes. No picture is
transmitted: each viewer's program draws one of three scenes from the spectrum
of the left and right channels, with 180 lines and 20 pictures per second.

### 6.4 Presentation

Streams are presented as channels of a virtual television with a remote
control. Up to four can be watched at once, each decoded separately, on the
television or in pop-out windows. Shared videos are decoded by
[FFmpeg](https://ffmpeg.org/).

The keys of the remote are part of the frame of the television. In full
screen the remote is drawn over the picture. While the main window is
minimised or in the tray and a stream plays in a pop-out window, the remote is
a separate window on the desktop and acts on the pop-out window used last. The
pop-out windows then draw independently of the main window, which the system
updates only about ten times per second while it is hidden.


## 7. Files, radio and LAN games

### 7.1 Files

Files are divided into 1 MB pieces, which are requested from all members who
hold the file and verified individually. The complete file is compared with its
[BLAKE3](https://github.com/BLAKE3-team/BLAKE3) hash. Interrupted transfers
continue from the last verified piece, and transfers have a lower priority
than voice and video.

Received files are stored encrypted and without a file extension. On export
they are marked as originating from the internet, which activates the checks
built into Windows, and misleading file names are corrected.

### 7.2 Radio

The first person to submit a link becomes the source. That computer retrieves
the audio and streams it to the call at 96 kbit/s; further links are queued.
Control is currently limited to the commands `/radio`, `/skip` and
`/radiostop`.

### 7.3 LAN games

This function is off by default and enabled in the settings. Many games discover other players only within a local network. During a call,
`zc-lan` provides a virtual network adapter based on
[Wintun](https://www.wintun.net/), and the captured packets are carried over
the existing encrypted connections. Broadcast packets, which games use for
discovery, are delivered to all participants.

- Addresses in the range 10.77.0.0/16 are derived from the members' keys and
  need no coordination.
- The adapter requires administrator rights. A Windows service, installed once
  with the user's consent, manages it and runs only during calls.
- Voice has priority: LAN packets are discarded when the connection is
  saturated.
- Packets with a false sender address are rejected. Ports of Windows services
  and common databases are blocked in both directions.
- Windows Firewall is not modified. A hosting program must be allowed there by
  the user, and other programs that accept connections may then also be
  reachable for participants of the call.
- Only IPv4 is supported.


## 8. Security considerations

| Threat | Countermeasure |
|--------|----------------|
| Interception | Encrypted transport and MLS group encryption |
| Unknown peers, spam | Connections limited to group members; size and rate limits |
| Malicious files | Encrypted storage without extensions; Windows checks on export |
| Disclosure of the IP address to outsiders | Relay-only discovery records; no link previews |
| Disruptive member | Local muting |

Two risks remain. Direct connections disclose the IP addresses of group members
to each other, and media received from members is decoded within the main
process (section 10).


## 9. Practical findings

The following results were obtained during development on a small number of
computers and connections. They document design decisions and are not general
benchmarks.

| Observation | Result and decision |
|-------------|---------------------|
| The NVIDIA encoder, used through Media Foundation, ignored bitrate settings and did not go below about 4.5 Mbit/s | The processor takes over the encoding when the graphics card exceeds the bitrate asked for |
| [BBR](https://datatracker.ietf.org/doc/draft-ietf-ccwg-bbr/) outperformed CUBIC in simulation but lost more packets on real home connections | CUBIC was restored in version 1.1.1 |
| The error correction built into Opus and DRED compete for the same bits | DRED is used alone. At 8% bursty loss the concealed share of audio fell from 8.7% to 3.4%, at a cost of about 4 kbit/s |
| Audible clicks occurred at the start and end of speech | Abrupt signal edges were the cause; short fades removed them |
| Pauses in speech were counted as packet loss | Loss is now calculated only while the speaker is transmitting |
| A call over loudspeakers was simulated with recorded speech through the complete microphone path | Echo alone fell from the level of the near-end voice to silence; during simultaneous speech the near-end voice changed by about 2 dB |
| A 1440p screen was shared at 1080p and 60 frames per second | Hardware encoding used about 1.1 processor cores, software encoding 2.4 |


## 10. Limitations and future work

- Stream distribution: each viewer receives a separate copy from the sender, so
  the upload limits the audience. A forwarding tree between viewers is planned.
- Decoder isolation: decoding is to move into a restricted process
  ([AppContainer](https://learn.microsoft.com/en-us/windows/win32/secauthz/appcontainer-isolation)).
- Relays: connections that cannot be made directly depend on the relays of n0.
  A relay operated for the project and discovery within the local network are
  planned.
- H.264 licensing: Cisco's patent licence covers only its own OpenH264
  binaries, not the copy built into this program. The plan is to rely on the
  codec included in Windows.
- Group management: earlier messages cannot be shared with new members.
- Privacy of images: location data is not yet removed from shared photos.
- One-to-one mail and custom profile styles are not implemented.
