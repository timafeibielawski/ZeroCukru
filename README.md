# ZeroCukru

Lightweight, fully peer-to-peer chat, voice, 1080p60 screen sharing, radio and
file sharing for groups of friends. Written in Rust, for Windows and Linux.

See [docs/DESIGN.md](docs/DESIGN.md) for the full design.

## Status

Milestone 1 (identity, invites, end-to-end encrypted text chat, file vault) works
in a terminal front end. The GUI, voice, streaming and the rest follow the
milestones in the design doc.

## Try it

```
cargo run -p zerocukru
```

The first start creates an identity, protected by a passphrase you choose.
Run a second profile with `--data <folder>` to chat with yourself:

```
cargo run -p zerocukru -- --data ./alice
cargo run -p zerocukru -- --data ./bob
```

In the first: `/create friends`, then `/invite` and copy the `zc1…` ticket.
In the second: `/join zc1…`. Then just type. `/help` lists all commands.

`--local` skips public relays and only connects directly (same machine or LAN).

## Build and test

```
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```
