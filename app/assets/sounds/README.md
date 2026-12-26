# Call sounds

`join.wav` plays when someone joins the voice call you are in (and when you
join); `leave.wav` plays when someone leaves (and when you do). Nothing plays while you are
deafened.

To use your own sounds, replace the two files with yours and rebuild.

- WAV, PCM 16-, 24- or 32-bit integer, or 32-bit float.
- Mono or stereo, any sample rate (it is converted to 48 kHz stereo).
- Keep them short (under a second or so) and not too loud: they play on top
  of the call.
- A file that can't be read is skipped: that sound just stays silent.

`make_leave.py` makes `leave.wav` from `join.wav`, so the two match. `make_placeholders.py` regenerates simple placeholder chimes where a file is missing.

`message.wav` plays when someone else sends a message or file (once per burst, 3 s apart). It was supplied by the user: `make_placeholders.py` never writes or touches it.
