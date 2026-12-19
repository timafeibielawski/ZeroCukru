# ZeroCukru

Lightweight, fully peer-to-peer chat, voice, screen sharing and
file sharing for groups of friends.

## Status

A first prototype of everything works, in a desktop window (`zerocukru`) and a
terminal client (`zerocukru-cli`):

- End-to-end encrypted group chat, invites approved by vote, offline catch-up.
- Voice: Opus at 24 kbit/s with noise suppression. **Use headphones**: there
  is no echo cancellation yet.
- Screen sharing at 1080p30: a whole screen, or one
  window or app (windows covering it stay private), with a preview of your
  own stream while ZeroCukru has focus.
- Votes: open votes, their results and history are in each group's
  **admin** tab.

## License

ZeroCukru is licensed under the [GNU Affero General Public License v3.0 or
later](LICENSE). If you distribute a modified version, or run one for others
to use over a network, you must publish its source under the same license.
