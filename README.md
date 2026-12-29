<img src="docs/logo.png" alt="ZeroCukru logo: a soda can and the name" width="339">

# ZeroCukru

ZeroCukru is a peer-to-peer (P2P), Discord-like communication application for
small groups. It combines text chat, voice calls, screen sharing, file
transfer, shared music and virtual LAN gaming in one native Windows program.
No central server stores or processes group content.

The name is Polish for "zero sugar". Groups of up to about 25 people are the
design target.


## Why it exists

Conventional communication platforms route messages and calls through
servers controlled by their operator. This creates a dependency on that
operator for privacy, availability and usage limits. Removing the server
shifts four tasks to the participants' computers: locating each other,
agreeing on group membership, delivering messages to members who were offline,
and keeping real-time media usable on home connections.

ZeroCukru is a practical implementation of these tasks under the following
constraints: low resource use, end-to-end encryption, clear speech at a low
bitrate, and video up to 1080p.


## Functionality

| Area | Functions |
|------|-----------|
| Chat | Text channels, editing and deletion, inline images, clickable links, pasting of files and screenshots, notifications |
| Offline delivery | Missed messages are supplied by any member who is online |
| Voice | Echo and noise reduction, automatic gain, loss concealment, per-person volume, stereo placement |
| Screen sharing | Up to three simultaneous sources per person (screens, windows, cameras), or only their sound, up to four streams watched at once, pop-out windows |
| Files | Transfers of up to 8 GB from several members at once, resumable, with encrypted storage |
| LAN games | A virtual local network between the members of a call |
| Radio | Synchronised playback of a linked song, started with `/radio <link>` in the chat |
| Operation | Start with Windows, restart after a crash, automatic updates outside calls and streams |

Architecture, protocols, measurements and known limitations are described in
the [design document](docs/DESIGN.md).


## Installation

An installer and a portable version are available on the
[releases page](https://github.com/timafeibielawski/ZeroCukru/releases).
After an account and a group have been created, other members join by invite: a code of 12
characters that works once.

The program is not code-signed. Windows SmartScreen may therefore show a
warning, which is passed with "More info" and "Run anyway".

Two functions depend on external programs: playback of shared videos requires
[FFmpeg](https://ffmpeg.org/), and radio links that do not point directly to an
audio file require [yt-dlp](https://github.com/yt-dlp/yt-dlp).

### LAN games

LAN games are off by default. Each player turns on "LAN games with people in my
call" in the settings. Windows requests administrator permission once, when the virtual network is
set up. If other members cannot join a game, the hosting program has to be
allowed in Windows Firewall on the host's computer. Some games host through a
separate executable, for example `TerrariaServer.exe`. Compatibility has so far
been tested with few games.


## Building from source

[Rust](https://www.rust-lang.org/tools/install),
[NASM](https://www.nasm.us/) and [CMake](https://cmake.org/) are required.

    cargo run --release -p zerocukru --bin zerocukru

Only Windows is built and tested. The Linux code remains in the repository
without support.


## License

ZeroCukru is distributed under the [Functional Source License 1.1](LICENSE)
(FSL-1.1-ALv2). Any use other than a competing commercial product is permitted,
and each version becomes available under the
[Apache License 2.0](https://www.apache.org/licenses/LICENSE-2.0) two years
after its release. Versions up to 1.0.11 remain under
[AGPL-3.0-or-later](https://spdx.org/licenses/AGPL-3.0-or-later.html).

The virtual network uses the [Wintun](https://www.wintun.net/) driver by
WireGuard LLC, distributed under
[its own license](crates/zc-lan/wintun/LICENSE.txt).
