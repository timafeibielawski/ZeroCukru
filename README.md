# ZeroCukru

ZeroCukru is a chat app for small groups of friends, a bit like Discord, but
without a company server in the middle. You get text channels, voice calls,
screen sharing, a shared TV and file sharing. Every friend's PC is part of
the network, and the messages go straight from one PC to another.

The name is Polish for "zero sugar": everything you need to talk, and
nothing added on top.

It runs on Windows. It is made for groups of up to about 25 people.


## Why I made it

Most chat apps work like renting a room in someone else's building. Your
messages and calls pass through their servers, they keep copies, and they
can change the rules or the price whenever they want.

I wanted to try the other way around. In ZeroCukru a group is just the
people in it:

- Your PCs are the network. Nobody has to run a server for the group.
- Only members can connect. Every account is a key, and a PC only talks to
  keys its groups have let in. A stranger can't even start a connection.
- Everything is end-to-end encrypted. Groups use MLS, the same standard
  modern secure messengers use. When someone leaves, the keys change, so
  they can't read anything that comes after.
- Admins run the group. They make invites and manage channels. The person
  who created the group can't be kicked out, and only they can delete it.
- It's a small native program written in Rust, with no web browser built in.


## What you can do with it

Chat
- Text channels with invites. When you come back online, any friend who is
  online sends you what you missed.
- Edit and delete your own messages. Every message shows the time it was
  sent, with "Today" and "Yesterday" lines between days.
- Photos and GIFs show right in the chat. Web links are clickable.
- Paste a screenshot or files with Ctrl+V to send them.
- Windows notifications and a soft sound for new messages, as loud as you
  like.
- Adjustable chat text size.
- Friends show as online (green), listening (yellow, the app is in the
  background) or offline.

Voice
- Voice calls with the usual clean-up: echo removal, noise removal,
  automatic volume and "voice focus". Each one can be switched off.
- A mixer where you can turn each person up, down or off just for you.
- Voices are placed slightly left and right, like people around a table.
- The sound stays clear on bad connections (more about that below).
- Play LAN games with the people in your call, as if you were at the same
  place: join voice, open the game and look for LAN games. Windows asks for
  permission once, and Settings can turn it off.

Screen sharing and the TV
- Share a screen, a window or a game with the people in your call. Only
  people in the call can watch.
- Share up to three things at once: a game, your browser and your webcam,
  for example. "Live" in the toolbar lists them, each with its own Stop.
- Streams play on a small retro TV with a remote control. The channel keys
  go through every stream in the call: all of a friend's, and your own.
- Drag the remote wherever you like, in full screen too. Left alone, it
  turns see-through; in full screen it hides until the mouse moves.
- Double-click a stream to pop it out into its own small window. You can
  pop out several and watch up to 4 at once; OFF on the remote closes them
  all. The volume keys work on the stream you clicked last.
- INFO shows the connection numbers and a preview of your own stream.
- Shared videos and music open over the window like pictures, with play,
  pause and a time bar.

Files
- Share files of up to 8 GB. They download in pieces from every member who
  has them, and a broken download continues where it stopped.
- Received files are stored encrypted and can't be run by accident. Saving
  one out marks it as "from the internet", so Windows checks it.

Other
- A shared radio: paste a song link and everyone in the call hears it.
- A stats panel (the INFO key on the remote) that shows connection quality,
  voice loss and stream numbers. "Copy stats" helps with bug reports.
- The app starts with Windows in the tray, and comes back by itself if it
  crashes.
- The app updates itself without asking, also in the tray, but never during
  a call.


## Try it

Download the installer or the portable version from the releases page:
https://github.com/timafeibielawski/ZeroCukru/releases

Make an account, create a group and send a friend an invite. The app isn't
signed yet, so Windows SmartScreen may warn you: click "More info", then
"Run anyway".

Playing shared videos needs ffmpeg installed.

To build it yourself you need Rust, NASM and CMake:

    cargo run --release -p zerocukru --bin zerocukru

I only build and test on Windows. The Linux code is still in the project for
anyone who wants to try it, but I don't support it.


## How it works

### Finding each other

Every PC's address is its public key, not an IP address. To call a friend,
the app first has to find out where that key is right now, because it
changes when they move between home, school or a phone hotspot.

The app looks in three places at once: our own small lookup service, the
lookup service of n0 (the company behind the networking library I use) as a
backup, and the BitTorrent DHT, a huge shared directory that torrent apps
use. Our service only accepts notes signed by the key they belong to. Nobody owns the DHT, so it can't be turned
off. Each PC puts a small signed note there saying which relay it can be
reached through. The note never contains its IP address.

The app also remembers where friends were last time, and uses the same
network port every time it starts, so friends usually find each other again
without any lookup.

### Connecting

Two PCs first try to connect directly, through their home routers. This
works for most people. The connection uses QUIC, which is encrypted with
TLS 1.3, and each side checks the other's key.

For about 10 to 20 percent of people, the router doesn't allow a direct
connection. Their traffic goes through a relay instead. A relay only passes
encrypted data along and can't read it. Right now the relays are n0's free
public ones, but anyone can run their own.

An idle connection only sends a small "still here" message every 30
seconds, so the app uses almost no data when nobody is talking.

### Staying compatible

All versions from 1.1.0 onwards can talk to each other. When I add a new
kind of message, it always goes at the end of the list, and an older
version just skips messages it doesn't understand. Versions up to 1.0.11
can only talk to themselves.

### What happens to each kind of data

Chat messages, invites and admin changes go over reliable connections and
are encrypted with the group's keys. Whoever is online sends missed messages
to people who come back.

Voice goes from the microphone through the clean-up steps, then into the
Opus 1.6 codec at about 40 kbit/s, and out as small packets that are never
re-sent. If a packet is lost, the receiver rebuilds the missing sound
instead of waiting for it. Each listener reports how much they lose, and
the speaker's app adjusts to the worst listener in the call.

Screen sharing captures the screen, compresses it to H.264 on the graphics
card (or the processor if the card can't), and sends it to each viewer in
the call. If the connection gets slow, the picture gets smaller, but the
frame rate stays smooth.

Files travel in 1 MB pieces with a checksum each, at a lower priority than
voice, so downloads never make a call stutter.


## Things I learned while building it

The graphics card won't go slower. NVIDIA's Windows encoder ignores every
bitrate setting and never sends less than about 4.5 Mbit/s. So on a slow
connection the app shrinks the picture (1080p, then 900p, 720p, 540p)
instead, and switches to the processor if needed. On a 4 Mbit/s link this
took streams from about 15 frames per second to 26–30.

Late is worse than missing. For live video, a frame that arrives late is
useless. When frames start piling up, the sender briefly drops to 60% speed
to clear the queue.

Clicks in voice come from sudden edges. Every click I chased came from
sound starting or stopping too sharply. The fix was always a short fade.
The voice gate also listens 80 ms ahead, so the start of a word is never
cut off.

Silence isn't packet loss. The loss meter used to count the pauses between
words as lost packets, because nothing arrived. Now it ignores gaps where
the speaker simply wasn't talking.

The newer congestion control wasn't better at home. BBR looked much better
than the standard Cubic in my simulated tests, but on real home internet it
lost more packets. So I went back to Cubic.

Two kinds of repair don't stack. Opus has normal error correction and a
newer "deep redundancy" that rebuilds up to a second of lost speech. With
both on, the codec gave deep redundancy almost no room. Deep redundancy
alone worked much better: at 8% packet loss, the patched-over sound went
from 8.7% of the audio to 3.4%.

How other apps find each other. Discord and Teams send everything through
their own servers. Hamachi and Radmin VPN use a central server to introduce
PCs. Steam uses Valve's own network for finding and relaying. BitTorrent
uses a DHT that nobody owns. ZeroCukru follows BitTorrent for finding
people, and only uses a relay when a direct connection is impossible.

More details are in [docs/DESIGN.md](docs/DESIGN.md).


## License

ZeroCukru uses the [Functional Source License 1.1](LICENSE), which turns
into Apache 2.0 later (FSL-1.1-ALv2).

- You can read, use, change and share the code for anything except a
  competing commercial product.
- Two years after each version comes out, that version is also available
  under the Apache License 2.0, with no limits.
- Versions up to 1.0.11 stay under AGPL-3.0-or-later.

LAN play uses the Wintun driver by WireGuard LLC, which has
[its own license](crates/zc-lan/wintun/LICENSE.txt).
