# ZeroCukru

ZeroCukru is a P2P Discord-like communication app for small groups of
friends. Text, voice, streams, files, music and LAN games are in one light
program, and there is no company server in the middle. Your PCs are the
network.

The name is Polish for "zero sugar". Same drink, without the stuff you
didn't ask for.

It runs on Windows and is made for groups of up to about 25 people.


## The problem I wanted to solve

I wanted to talk to my friends, stream to them in 1080p and send them files,
and I wanted it to belong to us. With most apps it doesn't. Your messages go
through somebody else's servers, big files hit a limit, and for LAN games you
install one more program.

So I set myself a few rules before writing any code:

- It works entirely P2P. Nobody has to run or pay for a server.
- It is light, but the security is strong.
- Voice sounds as good as possible with as little data as possible.
- Streams go up to 1080p and stay smooth.
- Any file can be shared, but it can't hurt your PC by accident.

It sounded simple. Then I did the first real test with a friend: the voice
was worse than I expected, each of us had a different delay, and every screen
share ran below 10 frames per second with no sound. Most of this app is me
fixing problems like these one by one.


## Problems and how the app solves them

### "I don't want strangers or companies in my chat"

- Your account is a key on your PC, not an e-mail in a database.
- Only people your group let in can connect. Everybody else is refused
  before anything happens.
- Groups are end-to-end encrypted with MLS, an open standard for secure group
  chats. When someone leaves, the keys change, so they can't read what comes
  after.
- Admins make the invites and manage the channels. Only the person who
  created the group can delete it.

### "There is no server, so what if I was offline?"

- When you come back, any friend who is online sends you what you missed.
- You see who is online (green), who only has the app in the background
  (yellow) and who is gone.
- You get a Windows notification and a soft sound for new messages.
- The app starts with Windows in the tray and comes back by itself after a
  crash. One setting turns that off.

### "Chat should just work"

- Text channels, and you can edit and delete your own messages.
- Photos and GIFs show right in the chat. Videos and music open over the
  window with play, pause and a time bar.
- Paste a screenshot or files with Ctrl+V. Links are clickable.
- You can change the size of the chat text.

### "Voice has to be clear, also on bad internet"

- Echo removal, noise removal, automatic volume and voice focus. You can turn
  each one off.
- Lost packets are rebuilt instead of leaving holes in the sound.
- The mixer sets the volume of each person just for you, or mutes them.
- People are placed slightly to the left and right, so it feels like they are
  in the room with you.

### "I want to show more than one thing"

- Share up to three things at once, for example a game, your browser and your
  camera. All of them start from one Share button.
- Only people in the call can watch. Friends see the name of the app you
  share, never the title of the window.
- Streams play on a small retro TV with a remote, and every stream is a
  channel. The remote works in full screen too.
- Double-click a stream to pop it out. You can watch up to four at once.
- INFO shows how good the connection is, and a preview of your own stream.

### "The file is too big to send"

- Files can be up to 8 GB.
- They download in pieces from everyone who has them, and continue where they
  stopped.
- Received files are stored encrypted and can't be run by accident. When you
  save one, Windows checks it like any download from the internet.

### "We want to play on LAN, but we are not at the same place"

- Join voice, and everyone in the call is on one small network. Games that
  look for others on the LAN can find each other.
- Windows asks for permission once. After that it starts with the call.
- If friends can't join, the one who hosts should allow the game in Windows
  Firewall. Some games host with a separate program, which has to be allowed
  too. In Terraria it is TerrariaServer.exe.
- This part is new and I haven't tried it with many games yet.

### "Let's listen to something together"

- Type /radio and a link to a song in the chat, and everyone in the call
  hears it. The next links wait in a queue, and /skip goes to the next song.
- Direct links to audio files work right away. For sites like YouTube or
  SoundCloud you need yt-dlp installed.

### "I don't want to think about updates"

- New versions install by themselves, but never during a call or a stream.


## Try it

Download the installer or the portable version from the releases page:
https://github.com/timafeibielawski/ZeroCukru/releases

Then make an account, create a group and send a friend an invite. The app
isn't signed yet, so Windows may warn you: click "More info", then "Run
anyway".

To play shared videos you need ffmpeg installed.

To build it yourself you need Rust, NASM and CMake:

    cargo run --release -p zerocukru --bin zerocukru

I only build and test on Windows. The Linux code is still in the project, so
you can try to build it, but I don't support it.


## How it works, in short

Finding each other. Your address is your public key, not your IP. The app
looks a friend up in several places at once: a small lookup service of our
own, the one from n0 (they make the networking library I use) and the
BitTorrent DHT, which nobody owns. If one is down, the others still work. The
app also remembers where your friends were last time.

Connecting. Two PCs first try to reach each other directly. For about 10 to
20 percent of pairs the routers don't allow it, so the traffic goes through a
relay. A relay only passes encrypted data along and can't read it.

Talking. Your microphone goes through the clean-up, then the Opus 1.6 codec
at about 40 kbit/s, and out in small packets that are never sent twice. Every
listener reports how much gets lost, and your app adjusts to the worst
connection in the call.

Streaming. The picture is compressed by your graphics card, or by the
processor if the card can't. When the connection gets slow, the picture gets
smaller instead of choppy.

Files. They go in 1 MB pieces, each one is checked, and they always let voice
go first.

All versions from 1.1.0 onwards can talk to each other. To see more than a
friend's first stream, you both need 1.2.6 or newer, and LAN games need
1.2.9.


## Practical discoveries

These are the problems that taught me the most.

Streams were choppy on slow internet. I tried to lower the bitrate, but
NVIDIA's Windows encoder ignored every setting and never went below about
4.5 Mbit/s. So the app makes the picture smaller instead: 1080p, 900p, 720p,
540p. On a 4 Mbit/s connection that took streams from about 15 frames per
second to 26–30.

Frames were piling up. In live video, late is worse than missing. When a
queue starts to grow, the app sends at 60% speed for a moment until it is
gone.

There was a click every time somebody started or stopped talking. It came
from sound starting too sharply, and the fix was a short fade. The app also
listens 80 ms ahead, so the first part of a word isn't cut off.

The stats showed packet loss when nobody was talking. The app counted the
pauses between words as lost packets. Now it knows the difference between
silence and loss.

A newer way of controlling the traffic (BBR) looked much better in my
simulations, but it lost more packets on real home internet. I went back to
the standard one (Cubic). A simulation is not a field test.

Two repair methods were worse than one. Opus has an older error correction
and a newer one called deep redundancy, and together they fought for the same
space. With only the newer one, at 8% packet loss, the patched-over part of
the sound went from 8.7% to 3.4%.


## What isn't solved yet

- You can't remove a member from a group yet.
- Everyone who watches your stream gets their own copy from you, so many
  viewers need a fast upload.
- The relays belong to n0 for now. I want our own later.
- Direct connections mean that the friends in your group can see your IP
  address.

The whole story, part by part, is in [docs/DESIGN.md](docs/DESIGN.md).


## License

ZeroCukru uses the [Functional Source License 1.1](LICENSE), which turns
into Apache 2.0 later (FSL-1.1-ALv2).

- You can read, use, change and share the code for anything except a
  competing commercial product.
- Two years after each version comes out, that version is also available
  under the Apache License 2.0.
- Versions up to 1.0.11 stay under AGPL-3.0-or-later.

LAN games use the Wintun driver by WireGuard LLC, which has
[its own license](crates/zc-lan/wintun/LICENSE.txt).
