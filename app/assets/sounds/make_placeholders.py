"""Writes the placeholder join.wav and leave.wav (plain Python, no packages).

    python make_placeholders.py

Quiet (about -21 dB) two quick sine notes with a fade in and out: rising for join, lower and
falling for leave. Existing files are left alone: delete one to regenerate it.
"""
import math
import struct
import wave

RATE = 48000


def note(hz, ms=110, fade_ms=12, level=0.09):
    n = RATE * ms // 1000
    fade = RATE * fade_ms // 1000
    out = []
    for i in range(n):
        env = min(min(i, n - 1 - i) / fade, 1.0)
        out.append(math.sin(2 * math.pi * hz * i / RATE) * env * env * level)
    return out


def write(name, notes):
    samples = [s for hz in notes for s in note(hz)]
    with wave.open(name, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(RATE)
        w.writeframes(b"".join(struct.pack("<h", int(s * 32767)) for s in samples))


import os

# Never overwrite a sound someone put there.
for name, notes in [("join.wav", [659.25, 880.0]), ("leave.wav", [440.0, 329.63])]:
    if not os.path.exists(name):
        write(name, notes)
