# ZeroCukru design

This is how I built ZeroCukru: which problem each part solves, how it solves
it, and what is still missing. It describes version 1.2. For a short tour,
read the [README](../README.md) first.

ZeroCukru is a P2P Discord-like communication app for small groups of
friends, written in Rust. There is no central server. Every PC in a group
talks to the others directly.


## 1. What I wanted

I wanted one light app where my friends and I can talk, stream, share files
and play, without a company in the middle. That gave me these goals:

- Light: one native program that needs little when idle, with no web browser
  inside.
- Private: groups are end-to-end encrypted, and only members can connect.
- Good voice: the clearest sound for the least data, also on bad internet.
- Smooth streams: screens and games up to 1080p.
- Safe files: shared files are checked, stored encrypted and can't run by
  accident.
- Windows first. I only build and test on Windows. The Linux code stays for
  people who want to build it themselves.
- Groups of up to about 25 people.

I left out big public communities and using one account on several devices.
Both would make everything else harder, and my friends and I don't need them.


## 2. How the code is organised

The problem: voice, video, files and the network all change at a different
speed, and I don't want a fix in one to break another. So each has its own
crate.

The project is a Rust workspace. The app itself lives in `app/`, and the
reusable parts live in `crates/`:

- `app` – the window (egui), the remote-control TV, chat, settings and the
  logic that ties everything together.
- `zc-net` – connections between PCs (iroh), finding friends, keep-alives.
- `zc-chat` – channel logs and catching up on missed messages.
- `zc-voice` – microphone, voice clean-up, Opus, the jitter buffer and the
  mixer.
- `zc-video` – screen capture, H.264 encoding and decoding.
- `zc-radio` – the shared radio and audio file playback.
- `zc-files` – the encrypted file vault.
- `zc-lan` – the virtual network card and service for LAN games.
- `zc-platform` – Windows-specific pieces: clipboard, tray icon, local time,
  shortcuts.
- `zc-core` – shared identity and group types.

Three crates are empty placeholders for planned features: `zc-tree`
(forwarding streams through viewers), `zc-mail` (one-to-one mail) and
`zc-style` (custom profile and app styles).


## 3. Networking

The problem: without a server, nobody tells your PC where your friends are.
Home addresses change, and most routers block connections from outside.

Every PC is an iroh endpoint. Its address is its Ed25519 public key. All
connections use QUIC with TLS 1.3, and both sides check each other's key.

Only keys from your groups are allowed to connect. A stranger's connection
is refused before anything else happens. A separate "join" protocol accepts
one short request from someone who holds a valid invite.

Finding friends works in four ways at the same time:

1. Our own small lookup service (since 1.2), in the same signed format iroh
   uses. It only accepts a record signed by that key, only if it is newer
   than the stored one, and records hold a relay address, never an IP. Old
   records are deleted after 30 days.
2. n0's address lookup service (n0 makes the iroh library), kept as a
   backup.
3. The BitTorrent mainline DHT. Each PC publishes a small signed note under
   its key with the address of its relay. The note never includes its IP.
4. Memory. The app listens on the same UDP port every time, and remembers
   where each friend was last reached from. Most reconnects need no lookup.

Two PCs first try to connect directly by punching through their routers.
When that fails (about 10–20% of pairs, behind strict routers), traffic
goes through a relay. Relays only see encrypted bytes. For now these are
n0's free public relays; anyone can run their own.

Congestion control is the standard Cubic. I tried BBR in 1.1.0. It was much
better in simulated tests but lost more packets on real home internet, so
1.1.1 went back.

Idle connections send a keep-alive every 30 seconds and give up after 90
seconds of silence. When the app closes normally it tells friends it is
going offline, so they see it at once.

Compatibility: the protocol names are fixed at `zerocukru/main/1.1.0` and
`zerocukru/join/1.1.0`, so every version from 1.1.0 onwards can talk to
every other. Messages are encoded with postcard, and new message types are
only ever added at the end of their list, so older versions skip what they
don't know. Versions up to 1.0.11 used their own version number as the
protocol name and can only talk to themselves.

Updates: friends on different versions are a problem of their own, so nobody
should have to think about updating. The app checks GitHub releases at start
and every 30 minutes. When nobody is in a call or a stream, it downloads the
new version, swaps it in and restarts, without asking. From the tray it comes
back in the tray. An open window restarts after 10 seconds without a click or
a key, and waits while there is unsent text, but at most 10 minutes. There is
no button and no question.

Running in the background: without a server, you only get messages while your
app is running. So the installed app starts with Windows, hidden in the tray,
through the user's own Run key. A second windowless copy of the exe waits for
the app to end and starts it again in the tray if it crashed, with growing
pauses and at most five times in a row. Quitting and "End task" stay closed.
Starting the app while it is in the tray opens its window. One folded away
setting turns all of this off. Portable copies only get the crash part.


## 4. Accounts

The problem: a normal account lives in a company's database. Here there is no
database, so you have to be able to prove who you are by yourself.

One account is one Ed25519 key pair on one PC. It is saved in a file sealed
with your passphrase, and Windows remembers it for you with DPAPI, so you
only type the passphrase once per PC.

You can export the account to a single file and open it on another PC with
the passphrase. If you lose your PC without a backup, the account is gone,
so the app asks you to make a backup.


## 5. Groups and security

The problem: everybody in the group has to agree on who is in it and who may
change what, with no server to decide.

Each group is an MLS group (using `openmls`). MLS gives forward secrecy:
when someone leaves, the keys change, and they can't read
anything sent afterwards. New members can only read messages sent after
they joined.

Admins run the group. Only admins can make invites, create, rename or delete
channels, and make other people admins. Every change is a signed proposal,
and every PC checks it on its own, so nobody can sneak in a change they
aren't allowed to make. The person who created the group can't be kicked
and is the only one who can delete it.

Without a server, someone still has to decide the order of changes. The
rule: the online member with the lowest key ID writes the change into the
group. If two changes collide, every PC keeps the one with the lower hash.
Because the rule is the same everywhere, all PCs agree without talking it
over.

When a group is deleted or someone leaves while others are offline, the PC
remembers it for 180 days, so members who come back later are told.


## 6. Chat

The problem: friends are not online at the same time, but everyone should end
up with the same chat.

Each channel is a signed log that only grows. When you come back online,
any member who is online sends you what you missed, in order.

Messages older than 90 days move into an encrypted archive file per group,
which only loads when you ask for it. Shared files expire after 30 days.

Messages can be edited and deleted by their author. Photos and GIFs show
inline. Web links become clickable, but only http and https links open, and
the app never fetches a link by itself, because that would reveal your IP
to the website.

Each message carries the time it was sent, shown in your own time zone.

Presence: online, listening (the window is in the background and you're not
in a call or watching anything) and offline.

Notifications use the tray icon's Windows notifications and respect Focus
Assist. Clicking one opens that chat. A soft sound plays for new messages,
at most once every 3 seconds.


## 7. Voice

The problem: in my first test with a friend the voice crackled, it clicked
when somebody started talking, and each of us had a different delay. I wanted
it as clear as possible while sending as little as possible.

Microphone to speaker, the sound goes through these steps:

1. A 90 Hz filter removes rumble.
2. Echo removal. What your speakers play is used as a reference, the delay
   to the mic is found, and an adaptive filter subtracts the echo. In tests
   the echo ends up about 28 dB quieter after 3 seconds, while your own
   voice stays within 1 dB.
3. Noise removal with RNNoise.
4. Automatic volume. It aims for an even level, learns only from speech,
   and doesn't boost a noisy room. It turns sudden shouts down quickly.
5. Voice focus. A small boost where speech is clear (around 3 kHz), a gentle
   compressor, and a de-esser that softens sharp "s" sounds only when they
   are strong.
6. A soft limiter, so nothing clips.
7. The voice gate. It decides when you are talking. It listens 80 ms ahead
   and fades in before the word, so the first syllable is never cut. After
   you stop, it waits 600 ms and then fades out.

Each step can be switched off in Settings, except the rumble filter, limiter
and gate.

The sound is then compressed with Opus 1.6 (the official libopus) at about
40 kbit/s and sent as small packets that are never re-sent. Silence sends
almost nothing.

Bad connections are handled in a few ways:

- Each listener reports how many packets they lose. The speaker's app picks
  one of three settings for the worst listener in the call: clean (normal
  quality), moderate (adds about 400 ms of deep redundancy) or bad (about
  1 second of deep redundancy and a slightly lower bitrate). It changes only
  after a few seconds, so it doesn't flip back and forth.
- Deep redundancy (DRED) hides a compressed summary of the last moments of
  speech inside each packet, so the receiver can rebuild what was lost.
  Older versions just ignore it.
- For a lossy listener, the speaker also adds copies of the last one or two
  frames to each packet.
- The receiver's jitter buffer waits a little for late packets (60–240 ms,
  depending on how jittery each person is). If a packet is still missing, it
  is rebuilt from redundancy, and if that fails, the decoder fills the gap
  with its neural guess.
- Pauses between words don't count as lost packets.

In tests with 8% bursty loss, the patched-over part of the audio dropped
from 8.7% to 3.4%, for about 4 kbit/s more data.

On the listening side, every voice gets its own volume and mute in the mixer.
Voices are placed slightly left and right, alternating, like people around a
table. A look-ahead limiter on the final mix keeps loud voices from
crackling. Deafen silences voices and also mutes your mic.


### LAN play

The problem: many games can only be played together on the same LAN, and my
friends are not at my place. Usually that means one more program to install
and set up. Here, joining voice is enough.

Everyone in a call who has LAN play on (the default) is also on a small
network together, so games that look for others "on the LAN" find them.

- `zc-lan` makes a virtual network card with Wintun, the driver WireGuard
  uses. The driver file in the repository is the official signed one.
- Only an administrator can make a network card. So the first call asks
  Windows for permission once and sets up a small service in Program Files.
  After that the app starts it for a call, and it stops when the call ends.
  "ZeroCukru LAN" in Windows' installed apps removes it.
- The app talks to the service over a named pipe and sends the packets
  itself, over the same encrypted connections as the voices. Voice goes
  first: LAN packets are dropped when the connection can't keep up.
- Addresses are 10.77.x.y. They are worked out from each member's key, so
  everyone gets the same answer without asking.
- Broadcasts go to everyone in the call. That is how games find each other.
- A packet must carry the address of the member who sent it. Ports that
  belong to Windows (file sharing, remote desktop and so on) and common
  databases are blocked in both directions. Other programs on your PC that
  listen for connections can be reached by the people in your call, as on a
  LAN at home, if your firewall lets them.
- The app doesn't open Windows' firewall for you. Whoever hosts allows the
  game there once. Some games host with a separate program, which has to be
  allowed too (TerrariaServer.exe, for example).
- Only IPv4, and only packets up to 1100 bytes; Windows splits bigger ones.


## 8. Screen sharing

The problem: my first screen shares ran below 10 frames per second and had no
sound. A game on a slow upload is hard: there is a lot of picture, it changes
all the time, and it can't arrive late.

Only people in the voice call can share or watch. The streamer's PC refuses
anyone who isn't in the call, and stops sending to someone the moment they
leave.

Capture uses Windows Graphics Capture. You can share a whole screen or a
single window; a single window is captured on its own, so other windows on
top of it stay private.

A camera is read through Media Foundation's source reader, which turns the
webcam's own format into plain pictures. From there it goes through the
same encoder and pacing as a screen. It sends no sound of its own, since
your microphone is already in the call.

Encoding uses the graphics card's H.264 encoder through Media Foundation
(NVIDIA, AMD or Intel), or OpenH264 on the processor if the card can't.
Sharing a 1440p screen at 1080p60 took about 1.1 CPU cores with the
graphics card, against 2.4 on the processor.

The frame rate stays steady. If the PC or the connection can't keep up, the
picture gets smaller (1080p, 900p, 720p, 540p) instead of choppier. When
frames start to pile up, the sender drops to 60% speed for a moment to clear
the queue, because a late frame is worse than a missing one.

The app's sound goes along: a shared window sends only that program's sound,
and a shared screen sends everything except ZeroCukru itself, so viewers
never hear the call echo back.

One person can share up to three things at once. Each is a stream of its own,
with its own encoder, pacing, viewers and name. The name is the app's ("Chrome"),
never the window's title, which can be private. Sound is never sent twice: two
windows of one app send it once, and while a whole screen is shared the windows
stay silent. Streams are numbered from 0. Stream 0 looks on the wire exactly as
it did when there was only one, so versions before 1.2.6 can still watch it;
they don't see the others.

Right now the streamer sends a separate copy to each viewer. That's fine for
a few viewers on a decent upload. Forwarding through viewers is planned
(see section 13).


## 9. The TV, player and radio

The problem: when several friends stream at once, a list of buttons gets
messy. A TV doesn't: you turn it on and change the channel.

Streams play on a retro TV with a remote control. The TV screen is always
16:9 and never changes size, whatever is on it. Other shapes get black bars.

- ON/OFF turns the TV on (it tunes the first stream) or off. Off stops
  every stream, closes every pop-out window and any open file.
- CH▲ and CH▼ go through every stream in the call, your own included, in
  the order they started. The TV shows the place, like "CH 2/4", with "ME"
  for your own. A popped-out stream is a channel too: its window plays on
  when you tune away.
- VOL changes the sound of what is in front: a file open over the window,
  else the stream you clicked last (the TV's by default). MUTE silences
  all streams. INFO opens the stats panel, with a preview of your own
  streams while you share.

The remote can be dragged anywhere, and works in full screen too, where it
keeps a place of its own. After 3 seconds without the pointer near it, it
turns see-through. In full screen it fades away completely and comes back
when the mouse moves.

You can watch up to 4 streams at once. Each one is asked for separately
from its sharer, decoded on its own, and has its own volume. Double-click
the TV to pop the stream out into a small always-on-top window, then tune
another one in; double-click a window to put it back on the TV.

Shared videos and music open over the window, like pictures. You can click
or drag the time bar to jump, Space plays and pauses, and the arrow keys
jump 5 seconds. Videos are decoded by ffmpeg, which has to be installed.

The radio: type /radio and a song link in the chat. The first person to add
one becomes the DJ, and later links wait in the DJ's queue. It has no buttons
in the window yet, only the commands /radio, /skip and /radiostop. Links that
aren't audio files need yt-dlp installed. The DJ's PC fetches the audio and
streams it to everyone in the call at 96 kbit/s.


## 10. Files

The problem: big files take long, somebody always goes offline in the middle,
and a file from a friend can still be a bad file.

Files are split into 1 MB pieces. A download asks every member who has the
file and takes pieces from all of them, a few at a time. Each piece is
checked as it arrives and saved, so a download continues after a crash or
restart. The finished file has to match the BLAKE3 hash in the group
message. Members who send bad pieces are dropped. Files can be up to 8 GB.

File transfers run at a lower priority than voice and video, and you can set
upload and download limits, with a lower limit during calls.

Received files go into the vault: stored encrypted, named by their hash and
without an extension, so they can't be opened by a double-click. "Save as"
is the only way out. It marks the file as coming from the internet, so
Windows checks it, warns about programs and scripts, and cleans up tricky
file names (hidden right-to-left characters, double extensions, paths that
try to escape the folder).


## 11. The window

The problem: most chat apps look the same. I wanted mine to feel like the
golden age of websites and still be easy to use.

The look is an old-web "zero sugar" soda page: worn black, a faded rose
print, square boxes with gold trim, red title strips and gold coins. All
artwork is drawn in code; no outside images or brand marks are used.

The window has its own title bar with minimise, maximise and close, and can
be dragged, snapped and resized from every edge. It opens at 1184 × 998 and
can't be made smaller than 993 × 998.

The layout from left to right: members, channels and voice, the mixer, and
the TV underneath; the chat is on the right. When space is short, toolbar
buttons shrink to icons, but the logo always stays.

Settings slide in from the right and are split into sections (Sound, Voice,
Chat, Window, Files, Updates) with jump links at the top.

The icon is the app's own soda can, drawn in code and rendered into the
icon files by a test. After an update, old Start menu, desktop and taskbar
shortcuts are pointed at the new icon.


## 12. Security summary

What could go wrong, and what stops it:

- Eavesdropping: QUIC with TLS on every connection, plus MLS end-to-end
  encryption for groups.
- Strangers and spam: only group keys can connect; messages have size and
  rate limits.
- Dangerous files: the encrypted vault, no extensions, and Windows' checks
  when saving.
- Leaking your IP: no link previews, and the DHT note holds only your relay,
  not your IP. Friends in your group can see your IP, because your PCs
  connect directly.
- A bad member: anyone can mute a person for themselves at once. Removing a
  member from a group isn't built yet.


## 13. What isn't solved yet

These are the problems still on my list, and how I plan to solve them.

- Streams: each viewer gets a copy straight from the streamer, which limits
  how many people can watch on a slow upload. The plan is a forwarding tree,
  where each viewer passes the stream on to two or three others, plus a
  smaller second version of the stream for slow viewers.
- Decoders: video and pictures are decoded inside the app. The plan is a
  separate locked-down helper process (a Windows AppContainer), so a broken
  or malicious stream can't reach your files.
- H.264 licensing: the app ships its own build of OpenH264. Cisco's patent
  licence only covers Cisco's own binaries. The plan is to use Windows'
  built-in H.264 for everything and to download Cisco's official file only
  where Windows doesn't have one.
- Relays still depend on n0. Lookup no longer does (our own service and
  the DHT both work without it). The plan is our own relay later, plus finding friends on the same
  local network.
- ffmpeg has to be installed separately for videos.
- Not built yet: removing a member from a group, stripping location data
  from shared photos, one-to-one mail, custom profile styles, and sharing
  old history with new members.
