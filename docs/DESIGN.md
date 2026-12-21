# ZeroCukru — Design

A lightweight, fully peer-to-peer chat, voice, streaming and file-sharing app for
groups of friends, written in Rust. No central server: every client is a peer.

Status: a first playable prototype of every feature (see §16.1 and §16.2).
Open questions are listed at the end.

---

## 1. Goals

| Goal | Target |
|---|---|
| Lightweight | Native Rust binary, low idle CPU/RAM, no bundled browser engine |
| Strong channel security | End-to-end encrypted groups with forward secrecy and post-compromise security |
| Streaming | Screen/game share up to 1080p60 to friends |
| Voice | Best perceived quality at the lowest practical bitrate |
| Files | Verified, resumable file sharing between peers |
| Radio | Shared music queue from links, heard in sync by the channel |
| Platforms | Windows. Builds are made and tested for Windows only; the Linux code paths stay so others can build it, unsupported |
| Group size | Up to ~25 members per group |

Non-goals: community-scale servers (hundreds+ members), multi-device accounts.

---

## 2. Architecture

```
app (egui UI, worn old-web "zero sugar" theme)
 ├─ zc-chat    channel logs, sync, retention, history sharing
 ├─ zc-mail    1-on-1 mail-style messaging (Inbox/Outbox)
 ├─ zc-voice   capture → denoise → AEC → Opus → jitter buffer
 ├─ zc-video   capture → HW encode → simulcast → packetize → decode
 ├─ zc-radio   shared queue, DJ host, Opus music stream
 ├─ zc-files   encrypted vault, stored in pieces
 ├─ zc-style   profile/app style language + Rhai scripting sandbox
 ├─ zc-tree    forwarding tree for streams (video + radio)
 ├─ zc-core    identity, MLS groups, proposals & votes, invites
 ├─ zc-net     iroh endpoint, gossip, datagrams, peer allowlist
 └─ zc-platform  OS-specific backends (capture, encode, keystore, sandbox, export)
```

### Planned dependencies (added per milestone)

| Area | Crate |
|---|---|
| P2P transport, NAT traversal, relays | `iroh` |
| Gossip | `iroh-gossip` |
| File transfer | own piece protocol on the file streams (BLAKE3-verified, resumable, multi-source) |
| Group E2E encryption | `openmls` (RFC 9420) |
| Audio I/O | `cpal` |
| Voice/music codec | Opus 1.5+ (`opus` bindings) |
| Noise suppression | `nnnoiseless` |
| Echo cancellation | own two-path frequency-domain filter (`realfft`) |
| UI | `egui` / `eframe` with a custom renderer theme |
| Scripting | `rhai` |
| Key storage | `keyring` (DPAPI / Secret Service) |

---

## 3. Networking

- Every peer is an `iroh` endpoint; its address is its Ed25519 public key.
- All links are QUIC with TLS 1.3, authenticated by peer key.
- Protocol names (ALPN) are fixed at `zerocukru/main/1.1.0` and
  `zerocukru/join/1.1.0`, so 1.1.0 and every later release talk to each
  other; new messages go at the end of their enums, and older releases skip
  what they can't read. Releases up to 1.0.11 used their own version there
  and are refused in the handshake (1.0.1–1.0.2 used `/2`, older builds
  `/1`). Congestion control is iroh's default (Cubic); 1.1.0 alone used
  BBR. The app checks GitHub releases at start and every
  30 minutes and updates itself, with no switch to turn it off: once no
  call, stream or watch is running, it downloads the new portable exe,
  renames the running one aside, puts the new one in its place and
  restarts. The new copy waits for the old one to exit, then deletes it.
- **Discovery:** n0's address lookup, as before 1.1.0, plus a signed
  record under each peer's key in the BitTorrent mainline DHT, holding only
  its home relay's URL, never its IP (1.1.0 publishes only there).
- **Only peers whose keys you have accepted can connect** (allowlist). Strangers
  cannot open a connection at all.
- Direct connections via hole-punching. About 10–20% of pairs (strict NAT,
  carrier-grade NAT) need a **relay**; relays only see ciphertext, and users can
  self-host one.
- **Relay-only privacy mode** hides your IP from friends at the cost of latency.
- Size and rate limits on every message type; all network parsers are fuzzed
  (`cargo-fuzz`).

---

## 4. Identity

- One identity = one Ed25519 key pair = **one device**.
- Keys are stored with DPAPI (Windows) or Secret Service (Linux).
- **Backup:** passphrase-encrypted export file. Losing the device without a
  backup loses the account; the group must vote the new identity in. The app
  pushes users to make a backup on first run.

---

## 5. Groups, channels and security

### 5.1 Encryption
- Each group (a set of channels) is an **MLS group** (`openmls`).
- Forward secrecy and post-compromise security: removing a member rotates keys.
- Voice, video and radio frames are encrypted per frame with keys exported from
  the MLS epoch (SFrame-style), so forwarders never see plaintext.

### 5.2 Message history
- **Default:** a member can read only messages sent while they were a member.
  This is enforced cryptographically by MLS.
- **"Keep history for everyone"** is a per-channel setting, changed by group vote.
  It covers only messages sent while the setting is on, so nobody's earlier
  messages are exposed retroactively. A banner shows while it is on.
- When on, an online member re-encrypts the shared history to each new member.

### 5.3 Offline delivery
- Every member stores the channel's encrypted log, including MLS commits.
- When a member reconnects, any online member sends what they missed; it is
  applied in order.
- Retention: last 90 days by default (configurable). Files are kept by the
  sender and by peers who opened them.
- **Archive** (since 1.0.4): on start, messages older than 90 days move out of
  the live log into `archive/<group>.zca` (one file per group): chunks of
  postcard-encoded messages, deflated (level 8) and sealed with the profile's
  key, each prefixed by its length. A torn last chunk is skipped. The chat
  loads them only on request.
- **File expiry**: shared files expire 30 days after sharing; the sharer drops
  them from the vault and nobody can download them anymore.

### 5.4 Governance: admins
- Since 1.1 there are no votes. **Admins** run the group: only they make
  invites, create, rename and delete channels (the last channel stays),
  and make or unmake other admins.
- Every change is still a **signed proposal**, spread like chat messages,
  and every peer checks it itself: an admin's proposal takes effect at once,
  anyone else's is refused (and refused locally before it is sent).
- **The creator** is the member at the first leaf of the group's MLS tree,
  where MLS puts whoever created the group, so every peer agrees on it.
  Only the creator can delete the group (`DeleteGroup`), and nobody can
  kick the creator or take their admin away. If the creator has left, any
  admin may delete it.
- **Gone groups reach members who were away** (1.0.10): a device that
  deleted or left a group remembers it for 180 days, with the signed
  deletion when it was deleted, and keeps its members allowed to connect. A
  member who still has the group asks for catch-up as usual and is told it
  is gone. If the deletion checks out (signed by the creator), the group is
  removed. Otherwise the sender counts as having left, and once every other
  member has, the group is removed.
- Votes from older versions are still read from old profiles and ignored.
- **Instant self-protection:** anyone can mute/block a person for themselves
  immediately.
- **Commit ordering without a server:** after a change is accepted, the
  online member with the **lowest key ID** issues the MLS commit. If two
  commits collide in the same epoch, every peer keeps the one with the
  **lower hash** and the losing change is re-issued. The rule is
  deterministic, so peers converge without coordination.

---

## 6. Text chat

- Each channel is a signed, append-only log synced over `iroh-gossip`.
- Full mesh at ≤ 25 members; no special tuning needed.
- **No automatic link previews** (fetching a URL would leak the reader's IP).

---

## 7. Mail (1-on-1 messages)

1-on-1 messaging works and looks like a classic mail client.

- Folders: **Inbox, Sent, Outbox, Drafts**. Message list (subject, sender, date)
  with a preview pane.
- Messages have a subject, rich text, attachments (from the vault), reply,
  forward and threaded conversations.
- **Delivery:** a message waits in the **Outbox** until the recipient is online,
  then moves to **Sent ✔**.
- **Optional relay via mutual friends:** they hold a sealed blob encrypted to the
  recipient's key and see only "a blob for key X".
- Encryption: each conversation is a two-member MLS group (same code as channels).

---

## 8. Voice

- Opus 1.5+ (internally 48 kHz). The tuning knob is **bitrate**, not sample rate.
- Fullband speech at **40 kbps** by default; adaptive range **12–40 kbps**
  based on measured loss. Opus 1.5 neural enhancement (NoLACE) keeps 9–12 kbps
  usable on bad links.
- **DRED + in-band FEC** recover lost packets without retransmission.
- **DTX**: near-zero traffic while silent.
- Pipeline: `cpal` capture → `nnnoiseless` → WebRTC AEC → Opus → unreliable QUIC
  datagrams → adaptive jitter buffer (60–240 ms, sized to each sender's
  measured jitter; extra delay is trimmed by skipping quiet frames).
- The encoder runs on every frame; the voice gate only decides what is sent.
  It opens on RNNoise's voice probability or on sound that survives noise
  suppression (RNNoise alone dropped soft syllables mid-sentence; checked
  on speech with `gate_on_speech`). Since 1.0.4 the gate is soft: audio runs
  through an 80 ms lookahead line, and when speech is detected the held
  frames fade in from silence (squared ramp) before the word itself, so the
  onset is never clipped and the opening has no click. After 600 ms of
  hangover it fades out over 160 ms instead of cutting. The encoder sees
  zeros while closed, so its state stays smooth. This follows the usual fix
  for noise-gate front clipping: lookahead plus attack and release ramps.
- Since 1.0.9 the mic runs the clean-up Discord and Teams default to, each
  with its own switch in Settings (all on): 90 Hz rumble filter → echo
  removal → RNNoise → automatic volume → voice focus → soft limiter → gate.
  - Echo removal: what the mixer plays is tapped as a reference. The delay
    from speaker to mic is found by matching loudness over time (up to
    400 ms), then a partitioned frequency-domain adaptive filter (150 ms, 5 ms
    blocks, Valin's double-talk-robust learning rate) subtracts the echo, and
    a per-frequency suppressor turns down what it misses. As in Speex, a
    foreground filter keeps the last good state, so talking over the other
    side can't break it. When the delay moves, the filter shifts with it;
    a move that would drop echo the filter has found is refused. Measured
    on speech: echo 28 dB quieter after about 3 s, our voice kept within
    1 dB while talking over it, about 75 µs of CPU a 5 ms block. Frames that
    are only leftover echo are not sent.
  - Automatic volume brings speech toward −20 dBFS (−12 to +20 dB, up
    slowly, down fast) and learns only on speech frames.
  - Voice focus: −2 dB at 350 Hz, +3.5 dB at 3 kHz, and a 3:1 soft-knee
    compressor from −24 dBFS.
  - The gate counts sound as loud only about 10 dB over a tracked noise
    floor, so a fan doesn't hold it open.
- Volume sliders map position to gain as `gain = position^2.85` (100% = 1.0,
  max 200%). Loudness roughly doubles every +10 dB, so 150% gives about
  +10 dB, which sounds twice as loud, 200% about +17 dB (three times), and
  70% about −9 dB, close to half as loud. The same curve serves voices and streams.
- Device rates are converted with a windowed-sinc resampler (no aliasing at
  44.1 ↔ 48 kHz).
- Playback has no hard edges: the first frame after silence fades in, and
  concealed frames fade out step by step to silence on the last one (100 ms),
  so packets stopping or resuming never pop.
- The mix goes through a look-ahead limiter (5 ms look-ahead: the target
  gain is min-held and averaged over the window, so the gain glides down
  before a loud start; slow release; ceiling −1 dBFS). It turns everything
  down together rather than bending loud samples, which made loud voices
  crackle before 1.0.5; 1.0.5's instant attack still clicked at word starts
  with the volume up (`talk_spurt_edges_end_to_end` checks the whole chain
  at 200%).
- Refresh asks members for their state with `StateQuery`; only coming
  online sends the non-reply `Profile` that makes others forget what you
  were doing (the 15-second automatic resync in 1.0.5 used that, and cut
  calls and streams).
- Deafen also mutes the microphone; unmuting while deafened undeafens.
  Deafen silences voices and radio only; streams have their own mute.
- Full mesh: 24 peers × ~24 kbps ≈ 0.6 Mbps upload worst case; DTX reduces this
  since only a few people talk at once.

---

## 9. Screen sharing (up to 1080p60)

- Capture: Windows Graphics Capture; PipeWire + xdg-desktop-portal (Wayland) or
  XShm (X11) on Linux.
- Encode on the GPU: NVENC / AMF / QSV on Windows, VAAPI / NVENC on Linux.
  **AV1** where supported (~3–5 Mbps at 1080p60), else **H.264** (~6–8 Mbps).
  Software fallback (x264 / SVT-AV1) after a first-run encoder self-test.
- **Simulcast:** 1080p60 and 720p30 layers sent together.
- **Steady frame rate (built):** a fixed frame clock picks capture frames
  (a frame may be taken a quarter-frame early; a late one doesn't shift the
  clock). Scaling runs on the capture thread and encoding on its own, so a
  frame costs the slower of the two. If this PC can't hold 25 fps, the
  picture steps down (1080 → 900 → 720 → 540) and back up when there is
  room. A slow link lowers the bitrate, never the frame rate.
- **Real-time delivery (built):** voice datagrams and video frames are handed
  from the network task straight to the mixer and decoder (`MediaSink`),
  never queued behind chat, saving or the UI. The account is saved on its
  own thread. File transfers use a lower QUIC stream priority.
- **Diagnostics (built):** Settings → "Call and stream details" (or click the
  fps label) shows frames captured, sent, received, decoded and shown per
  second, scaling and encoding times, the encoder, and voice recovery and
  buffer numbers.

### 9.1 Forwarding tree (`zc-tree`)

```
            Streamer (uploads 2–3 copies)
           /         |          \
        Viewer A   Viewer B   Viewer C      ← each also forwards
        /    \       |
     V-D    V-E     V-F
```

- Fan-out 2–3 per node; the streamer's upload stays constant as viewers grow.
- Peers advertise measured upload and whether they are direct or relayed.
  Strong, direct peers sit near the top; weak or relayed peers are leaves.
- Forwarders pass encrypted frames without decoding (≈ 5–20 ms per hop).
- Frames are AEAD-encrypted and the stream is signed by the streamer, so
  forwarders cannot read, inject or alter frames.
- Each viewer has a **backup parent**; on parent loss it reattaches within about
  a second and requests a keyframe. Parents that drop or delay packets get
  replaced.
- Forwarders send only the 720p30 layer to children that cannot keep up, without
  re-encoding.
- Build order: direct to each viewer (≤ 3) → tree → simulcast.

---

## 10. Radio

- Each voice channel has a shared **queue** (synced like chat). Anyone can paste
  a link.
- One peer is the **DJ host** (whoever started the radio). Only the host fetches
  audio, via `yt-dlp` for supported sites, or direct audio links / vault files.
- The host re-encodes to **Opus music mode, stereo, 96 kbps** and sends it over
  the forwarding tree.
- Playback is synchronized to the host's clock. Music is a separate track with
  its own per-listener volume.
- If the host leaves, the next peer in the queue takes over at the current track.
- Safety: link site allowlist; `yt-dlp` signature verified before running; runs
  inside the sandbox (§12.2).
- Note: downloading from YouTube breaks its terms of service.

---

## 11. File sharing and the vault

- **Transfers in pieces** (`app/src/transfer.rs`), as torrent clients do:
  - Files are 1 MiB pieces, each sealed on its own in the vault (`ZCV2`
    format; older whole-file entries are converted on first use), so big
    files (up to 8 GiB) never have to fit in memory.
  - A download asks every group member for the piece list and pulls pieces
    from all who have the file, a few at a time each. Only members of the
    group, for a file shared there and not expired, are served.
  - Each piece is checked against the list as it lands and kept, so a
    dropped download resumes, even after a restart. The finished file must
    match the BLAKE3 id in the group's message; the sharer's own piece list
    wins over anyone else's, and members who send bad pieces are dropped.
  - Upload and download limits (Settings), with a lower limit during a
    call or a stream so voice keeps priority.
- **Vault:** received files are stored encrypted at rest, named by hash with no
  extension, so they cannot be executed by double-click.
- **Export (Save as)** is the only way out of the vault:
  - Windows: Mark-of-the-Web + Defender scan via `IAttachmentExecute`.
  - Linux: written without the execute bit; optional ClamAV scan if installed.
  - Warning on executable types (`.exe .bat .ps1 .lnk .msi .scr`, shell scripts…).
- File name sanitizing: right-to-left override characters, double extensions,
  path traversal.
- Images have metadata (EXIF, incl. GPS) stripped before sending.

---

## 12. Security model summary

### 12.1 Threats and mitigations

| Threat | Mitigation |
|---|---|
| Eavesdropping | QUIC/TLS per link + MLS end-to-end + per-frame media encryption |
| Strangers connecting / spam | Peer key allowlist, rate and size limits |
| Malicious files | Vault (non-executable, encrypted), MOTW + AV scan on export |
| Decoder exploits (C codecs, images) | Decoders run in a sandboxed low-privilege process |
| Malicious profile scripts | Rhai sandbox with op/memory/size limits (§13) |
| IP leaks | No link previews, no remote fetches in styles, relay-only mode |
| Tampered updates | Signed updates only |
| Rogue forwarder | AEAD + signatures; backup parents |
| Rogue member | Instant local mute/block; kick by vote |

### 12.2 Sandbox

- Windows: AppContainer, no file or network access.
- Linux: Landlock + seccomp + namespaces.
- Sandboxed: image/audio/video decoders, `yt-dlp`. A crash only restarts the
  sandboxed process.

---

## 13. Customization (`zc-style`)

The same engine styles **profile cards** and **skins the whole app**.

### 13.1 Style language (CSS-like subset)

```css
card {
  background: gradient(#1a3a6b, #4fa3e0);
  border: 2px glow #8fd3ff;
  font: "Pixel" 14;
  avatar-shape: rounded;
}
name { color: #fff; shadow: 0 1 4 #000a; }
```

- Property allowlist: colors, gradients, borders, glow, bundled fonts, vault
  images, simple animations.
- No `url()`, no network fetches of any kind.

### 13.2 Scripting (Rhai)

```rust
// shows "Good morning!" before noon
on_render(|card| {
    if time().hour < 12 { card.status = "Good morning!"; }
});
```

- No file, network or system access; can only modify its own card.
- Limits: operations per frame, memory, 64 KB script size. On a limit hit the
  script is stopped and the card falls back to its static style.
- Built-in examples and a live editor.

---

## 14. UI

- A **zero-sugar soda home page from the golden age of the web**, aged: worn
  black with a faded folk-shawl print (cabbage roses with gold leaves, coin
  dots, soda fizz, scratches) tiled behind everything. Groups, voice, chat and
  members sit in square boxes with gold trim and hard shadows. Section titles
  are crimson-to-plum title strips in gold capitals. Gold coins, corner
  pieces and shawl fringe decorate cards; the toolbar's red rule has a row
  of coins. Colours: black, ivory, pomegranate red and berry, with gold.
- Type: Verdana for text, Times New Roman for headings and the extruded
  "ZEROCUKRU" masthead (katakana ゼロククル under it),
  Georgia italic for asides.
- The footer has a scrolling ticker (it moves only while the window has
  focus), a member counter in odometer digits and small two-part badges.
- With no groups yet, the window is a masonry board: two boxes start or join
  a group, the others are pictures. All artwork is original and drawn in
  code (a magazine cover, a pomegranate, a katakana poster, the soda can, the
  rose print); no images, characters or brand marks from elsewhere are used.
  The sign-in screen shows the same pictures around the card when the window
  is wide enough.
- Files: an attach button by the message box (the Windows "Open" box) and
  drag-and-drop on the window share files; file messages carry Download,
  Save to Downloads and Show in folder buttons.
- Accounts: "Delete account…" removes the account from this PC after the
  passphrase is entered. With no account on the PC, the sign-in screen looks
  for account files in Documents, Desktop, Downloads (also under OneDrive)
  and on USB sticks, and offers the newest one.
- The icon is the app's own can (`theme::paint_icon_can`, the same drawing as
  the logo and the bouncing TV can), rendered at each icon size by the ignored
  test `icon_shot` and packed by `app/assets/make_can_icon.py` (plain Python)
  into the `.ico` for the installer, a `.res` linked into the exe and raw
  pixels for the window icon:
  `ZC_ICON_DIR=<folder> cargo test --release -p zerocukru --bin zerocukru icon_shot -- --ignored`
  then `python app/assets/make_can_icon.py <folder>`.
- Fonts are read from Windows at start: Verdana, Segoe UI and its icon font,
  Georgia, Times New Roman, Segoe UI Black and Yu Gothic. Where one is
  missing, egui's own fonts stand in.
- Built with `egui` and a custom theme renderer driven by `zc-style`.

---

## 15. Platform layer (`zc-platform`)

Traits with Windows and Linux backends:

| Trait | Windows | Linux |
|---|---|---|
| Screen capture | Windows Graphics Capture | PipeWire portal / XShm |
| Video encode | NVENC / AMF / QSV | VAAPI / NVENC |
| Key store | DPAPI | Secret Service |
| Sandbox | AppContainer | Landlock + seccomp |
| File export | MOTW + Defender | no exec bit + ClamAV |
| Window effects | DWM blur | KWin blur / fallback |

Packaging: MSI and portable exe on Windows. No Linux packages are made; the
Linux column above is what someone building it themselves would get.
CI builds and tests Windows on every change.

---

## 16. Milestones

1. Identity, invites, E2E text chat, file vault
2. Voice
3. File sharing with Save-as scanning
4. Screen share (direct → tree → simulcast)
5. Radio
6. Sandboxed decoders and `yt-dlp`

---

### 16.1 Milestone 1 status (done, terminal front end)

Working: identity with passphrase-protected profile and backup; MLS groups;
invites approved by vote with single-use, signed, expiring tickets; peer
allowlist; signed chat log with offline catch-up (missed commits and messages)
that respects the history rule; encrypted file vault with safe export.

Known gaps, scheduled for later milestones:

- Kick, channel and history-sharing votes are counted but not yet applied.
- The member who accepts a join commits it directly; the lowest-key committer
  rule (§5.4) and fork resolution are not wired in yet, so two members adding
  people at the same moment could split the group.
- Export adds Mark-of-the-Web; the Defender / ClamAV scan is not wired in yet.
- Windows remembers the account per user with DPAPI, so the passphrase is
  only asked once per PC; Linux still asks on every start (no keystore yet).
  To move an account, Export account bundles the sealed identity and state
  into one file that the passphrase opens on the other PC.
- The default network preset uses n0's public relays and publishes the
  peer's current address to n0's DNS lookup service. Relay-only privacy mode
  and self-hosted relays come later.
- Profiles beyond a display name (styles, scripts) come with `zc-style`.

### 16.2 Prototype of milestones 2–5 (direct, no tree yet)

Everything below runs straight between members over QUIC connections whose
keys are bound to member identities, so it is end-to-end encrypted without an
extra layer. Who is in voice, who shares a screen, the radio queue and display
names are signalled inside MLS group messages (`GroupPayload::Signal`).

- **Voice** (`zc-voice`): libopus 1.6 (`opusic-sys`, built with cmake) at
  40 kbit/s, DTX and VBR: steadiness before richness. A per-call tuner
  (`tune.rs`) picks clean / moderate / bad from the worst listener's loss
  and round trip: DRED off, 400 ms or 1 s (32 kbit/s when bad), with
  hysteresis. Lost frames come back from FEC, then DRED, then deep PLC. RNNoise suppression and its voice activity detection,
  plus what sound survives suppression, gate the mic, with 100 ms pre-roll
  and 600 ms hangover; adaptive jitter
  buffer with FEC recovery and concealment that waits for late packets
  rather than skipping them and lets quiet frames go to shrink again; sinc
  resampling; full mesh over unreliable QUIC datagrams.
  Each listener reports its loss once a second; for a lossy listener the
  speaker adds copies of the last one or two frames to each packet
  (redundancy, ~1% loss → 1 copy, ~4% → 2). Tuned with the loss simulator
  in `zc-voice` (`cargo run --release -p zc-voice --example netsim`), which
  replays Opus through LAN, Wi-Fi, 4G, relay and bad links: on busy Wi-Fi
  and 4G it cuts audible breaks by about 2-3× against 0.2.1.
- **Screen sharing** (`zc-video`): a chosen screen or a single window (its
  own Windows Graphics Capture session, so covering windows stay private;
  other systems poll the window), OpenH264
  in screen-content mode at 1080p30 (6 Mbit/s). Picture quality comes before
  delay: each frame is one QUIC stream, sent directly to each viewer, and a
  viewer may fall up to a second (30 frames) behind before skipping to the
  next keyframe. Only a backlog over 0.4 s that lasts half a second steps
  the bitrate down (by 15%, to 15% at worst); it climbs back once every link
  keeps up for a second. A share is open to the group or private to the
  call: the streamer refuses viewers outside the call and drops those who
  leave it.
  OpenH264 is built with NASM assembly (about 6× faster encoding); window
  capture waits only for what is left of each frame interval.
  Sound goes along (Windows 10 2004+ process loopback, Opus music at
  96 kbit/s as datagrams): a shared window sends only its app's sound, a
  shared screen everything except ZeroCukru, so viewers never hear the
  call back. Viewers outside the call get speakers just for the share.
- **Link quality**: each member in voice shows signal bars; hovering gives
  the round trip, whether the link is direct or relayed, and how much of
  their voice is lost.
- **Finding friends again**: each node listens on the same UDP port every
  run (kept in the profile as `net.port`), and every message refreshes
  where its sender was reached from, so members who restart, or whose
  address changes, still meet without relays or lookups.
- **Watching**: the player sits under the members list, with mute, volume,
  Hide, Theater (the column slides out to about 62% of the window),
  Pop out (an always-on-top picture-in-picture window) and full screen. It
  shows the frames arriving per second and a meter for the stream's sound. Measured on this PC: a shared window sends
  every frame its app draws; a 1440p screen at 1080p60 sends every frame
  capture delivers (capture only delivers when the screen changes).
- **Video encoding**: the graphics card's H.264 encoder (NVENC, AMF or
  Quick Sync through Media Foundation, low-delay variable bitrate,
  Constrained Baseline so every decoder copes), trying each one Windows
  lists; openh264 on the CPU otherwise, or if the card's encoder fails
  mid-share. On an RTX 5070 laptop, sharing the 1440p screen at 1080p60
  takes about 1.1 CPU cores instead of 2.4. The CPU path splits each frame
  into one slice per thread (openh264 only encodes slices in parallel):
  15 ms instead of 21 ms for a busy 1080p frame. Both paths scale and
  convert to YUV in one pass, and send nothing when a redraw is
  identical to the last picture. `ZC_SOFTWARE_VIDEO=1` forces the CPU.
- **Radio** (`zc-radio`): the member who adds the first link becomes the DJ,
  fetches it (direct audio links, or anything `yt-dlp` can open if installed),
  decodes it with Symphonia and streams it as 96 kbit/s Opus to everyone in
  voice. Others' links are queued at the DJ.
- **Files**: a download asks the sharer, who sends the file only if they
  shared it in that group; the receiver checks its size and BLAKE3 id before
  it enters their vault. Save exports to Downloads with Mark-of-the-Web.

Known gaps:

- No echo cancellation yet: use headphones.
- Streams go from the sharer to every viewer; the forwarding tree (§9.1) and
  simulcast come next. Fine for a few viewers on a good upload.
- Decoders run in-process; the sandbox (§12.2) comes with milestone 6.
- H.264 via OpenH264 is built from source. Cisco's patent licence only covers
  its own binaries; shipping our own build is a known licensing question.

## 17. Open questions

1. Adding a friend: invite link, QR code, short code, or all three?
2. Notifications: tray balloons, sounds, do-not-disturb rules.
