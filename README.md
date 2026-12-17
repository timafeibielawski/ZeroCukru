# ZeroCukru

Lightweight, fully peer-to-peer chat, voice, 1080p60 screen sharing, radio and
file sharing for groups of friends. Written in Rust, for Windows and Linux.

See [docs/DESIGN.md](docs/DESIGN.md) for the full design.

## Status

A first prototype of everything works, in a desktop window (`zerocukru`) and a
terminal client (`zerocukru-cli`):

- End-to-end encrypted group chat, invites approved by vote, offline catch-up.
- Voice: Opus at 24 kbit/s with noise suppression. **Use headphones**: there
  is no echo cancellation yet.
- Screen sharing at 720p30, 1080p30 or 1080p60: a whole screen, or one
  window or app (windows covering it stay private), with a preview of your
  own stream while ZeroCukru has focus.
- Radio: paste a song link; everyone in voice hears it.
- File sharing: drop a file on the window; others click Download, then Save.

Known gaps are listed in [docs/DESIGN.md §16](docs/DESIGN.md#16-milestones).

## Test it with a friend (Windows)

1. Both install `ZeroCukru-<version>-x64.msi` (from a release, or build it as
   below). It is unsigned, so Windows SmartScreen warns: click **More info →
   Run anyway**. Allow the firewall prompt on first start.
2. Both open ZeroCukru, choose a passphrase and a name. Each PC remembers its
   account; to use yours on another PC, click **Export account** and open the
   file there with your passphrase.
3. You: **New group**, then **Invite**, then **Copy**. Send your friend the
   ticket over any chat; it works once and expires in 7 days.
4. Your friend: **Join with ticket**, paste, **Join**.
5. Both click **Join voice** on the left. Share a screen from the toolbar;
   the other clicks **Watch** next to your name. Paste a song link in the
   Radio box on the right. Drop a file on the window to share it.

You connect directly when your networks allow it, and through encrypted
public relays otherwise; relays can't read anything.

Radio plays direct `.mp3`, `.ogg`, `.flac`, `.m4a` and `.wav` links. For
YouTube, SoundCloud and similar, install
[yt-dlp](https://github.com/yt-dlp/yt-dlp) on the DJ's PC (the member who
started the radio), e.g. `winget install yt-dlp`.

## Try it

```
cargo run -p zerocukru --bin zerocukru
```

The first start creates an identity, protected by a passphrase you choose.
Run a second profile with `--data <folder>` to chat with yourself:

```
cargo run -p zerocukru --bin zerocukru -- --data ./alice
cargo run -p zerocukru --bin zerocukru -- --data ./bob
```

In the first window click **New group**, then **Invite** and copy the ticket.
In the second, click **Join with ticket** and paste it. Then just type.
The terminal client takes the same options; `/help` lists its commands.

`--local` skips public relays and only connects directly (same machine or LAN).

## Build and test

Rust 1.88+ and, on Windows, the Visual Studio C++ build tools (for OpenH264).
On Linux also install the ALSA, PipeWire/X11 and Wayland development packages.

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

This builds `target\wix\ZeroCukru-<version>-x64.msi`: a per-user install (no
admin needed) into `%LOCALAPPDATA%\Programs\ZeroCukru`, with a Start-menu
shortcut and `zerocukru-cli` on PATH. Uninstalling keeps your profile in
`%APPDATA%\ZeroCukru`. To sign the exe and MSI, see the header of
[build-msi.ps1](packaging/windows/build-msi.ps1).

## License

ZeroCukru is licensed under the [GNU Affero General Public License v3.0 or
later](LICENSE). If you distribute a modified version, or run one for others
to use over a network, you must publish its source under the same license.
