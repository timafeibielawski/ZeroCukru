# ZeroCukru

Lightweight, fully peer-to-peer chat, voice, 1080p60 screen sharing, radio and
file sharing for groups of friends. Written in Rust, for Windows.

Only Windows builds are made and tested. The code keeps its Linux paths, so
others can build it there themselves, but that is unsupported.

See [docs/DESIGN.md](docs/DESIGN.md) for the full design.

## Status

A first prototype of everything works, in a desktop window (`zerocukru`) and a
terminal client (`zerocukru-cli`):

- End-to-end encrypted group chat, invites approved by vote, offline catch-up.
- Channels per group: add, rename and delete them (right-click a channel),
  by vote. Groups can be deleted by vote too.
- Admins: the group's creator is one; more are made by vote (right-click a
  member's name). A vote passes with a majority of members, or when an admin
  votes for it (an admin's vote counts 3). Taking admin away from someone, or
  removing an admin, still needs a real majority.
- Chats older than 3 months move to a compressed, encrypted archive on disk;
  **show archived messages** at the top of a channel brings them back.
  Shared files expire after 30 days.
- Voice: Opus at 32 kbit/s with noise suppression, tuned for steady sound
  over richness. The mic opens 80 ms before your first word is detected and
  fades in and out, so words aren't clipped. **Use headphones**: there is no
  echo cancellation yet.
- Screen sharing at 1080p 30 fps: a whole screen, or one window or app
  (windows covering it stay private), open to the whole group or only to
  people in the call. Streams play in a player under the members list, with
  their own mute and volume (deafen doesn't touch them), Theater mode,
  picture-in-picture and full screen.
- Only the very same version connects to each other. The app looks for new
  releases on GitHub and updates itself (installer or portable).
- Votes: open votes, their results and history are in each group's
  **admin** tab.
- **Settings** (toolbar): pick the microphone and speakers (switches live,
  even mid-call), voice and stream volume up to 200% (the sliders follow
  loudness as you hear it: 150% sounds about twice as loud, and a limiter
  keeps it from clipping), whether closing the window keeps ZeroCukru
  running in the tray (on by default; right-click the tray icon to quit),
  and update checks.
- Radio and file sharing exist in the terminal client only; the window keeps
  to talking and streaming.

Known gaps are listed in [docs/DESIGN.md §16](docs/DESIGN.md#16-milestones).

## Test it with a friend (Windows)

1. Both download `ZeroCukru-Setup-<version>.msi` from the
   [latest release](https://github.com/timafeibielawski/ZeroCukru/releases),
   open it and click **Next**, **Install**, **Finish** (no admin needed). It
   is unsigned, so Windows SmartScreen warns: click **More info → Run
   anyway**. Allow the firewall prompt on first start. Installing a newer
   version over it keeps your account.
2. Both open ZeroCukru and **Create account** with a username and a
   passphrase. With **Keep me signed in** ticked, the PC signs you in by
   itself. To use your account on another PC, open your name in the toolbar,
   choose **Move account to another PC**, and there pick **Sign in with your
   account file**.
3. You: **New group**, then **Invite**, then **Copy**. Send your friend the
   ticket over any chat; it works once and expires in 7 days.
4. Your friend: **Join**, paste, **Join**.
5. Both click **Join voice** on the left. Click **Share screen** and pick a
   screen or a window; the other clicks **Watch** next to your name.

You connect directly when your networks allow it, and through encrypted
public relays otherwise; relays can't read anything.

In the terminal client, the radio plays direct `.mp3`, `.ogg`, `.flac`,
`.m4a` and `.wav` links. For YouTube, SoundCloud and similar, install
[yt-dlp](https://github.com/yt-dlp/yt-dlp) on the DJ's PC (the member who
started the radio), e.g. `winget install yt-dlp`.

## Try it

```
cargo run -p zerocukru --bin zerocukru
```

The first start creates an account, protected by a passphrase you choose.
Run a second profile with `--data <folder>` to chat with yourself:

```
cargo run -p zerocukru --bin zerocukru -- --data ./alice
cargo run -p zerocukru --bin zerocukru -- --data ./bob
```

In the first window click **New group**, then **Invite** and copy the ticket.
In the second, click **Join** and paste it. Then just type.
The terminal client takes the same options; `/help` lists its commands.

`--local` skips public relays and only connects directly (same machine or LAN).

## Build and test

Rust 1.88+, the Visual Studio C++ build tools and NASM (`winget install
NASM.NASM`, on PATH) for OpenH264. Without NASM it still builds, but screen
sharing encodes about six times slower.
Building on Linux is unsupported; if you try, install the ALSA, PipeWire/X11
and Wayland development packages.

```
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## Windows installer

```
winget install WiXToolset.WiXCLI
wix eula accept wix7
powershell -ExecutionPolicy Bypass -File .\packaging\windows\build-msi.ps1
```

This builds `target\wix\ZeroCukru-Setup-<version>.msi`: a two-click,
per-user install (no admin needed) into `%LOCALAPPDATA%\Programs\ZeroCukru`,
with Start-menu and desktop shortcuts, an **Uninstall ZeroCukru** entry in
the Start menu, `zerocukru-cli` on PATH and a "Launch ZeroCukru" box at the
end. A newer installer closes the running app (even from the tray) and
replaces the old version in place. Its artwork comes from
[make_setup_art.py](packaging/windows/make_setup_art.py). Uninstalling keeps your profile in
`%APPDATA%\ZeroCukru`. To sign the exe and MSI, see the header of
[build-msi.ps1](packaging/windows/build-msi.ps1).

## License

ZeroCukru is licensed under the [GNU Affero General Public License v3.0 or
later](LICENSE). If you distribute a modified version, or run one for others
to use over a network, you must publish its source under the same license.
