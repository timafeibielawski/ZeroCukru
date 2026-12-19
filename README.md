# ZeroCukru

Group chat for Windows. Chat, talk, share your screen, or pass files and music around from the terminal client.

## What it does

- Encrypted group chats with channels, invites, votes, and offline message catch-up.
- Voice chat with noise suppression and Opus audio. Mic and speaker devices can be switched mid-call.
- Share a screen, window, or app with your group or just the people in a call. Watch in theater mode, picture-in-picture, or full screen.
- The terminal client can share files and run a group radio. It can play direct audio links; yt-dlp adds support for sites like YouTube.
- Connects directly when possible, or through encrypted relays when it isn't. Relays can't read your messages.

## Try it

Download the Windows installer or portable app from the [releases page](https://github.com/timafeibielawski/ZeroCukru/releases). Create an account, make a group, and send a friend an invite. The app is unsigned, so Windows may show a SmartScreen warning.

Or run it from source with Rust:

```sh
cargo run -p zerocukru --bin zerocukru
```

## License

[AGPL-3.0-or-later](LICENSE).
