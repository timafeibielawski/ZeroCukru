"""Writes leave.wav from join.wav, so the two sound like a pair (plain Python).

    python make_leave.py

The join sound played with its pitch gliding down, like a tape being let go,
a little darker, and fading to nothing.
"""
import math
import struct
import wave

with wave.open("join.wav") as w:
    rate, n = w.getframerate(), w.getnframes()
    assert w.getnchannels() == 2 and w.getsampwidth() == 2
    data = struct.unpack(f"<{2 * n}h", w.readframes(n))

out, at, low = [], 0.0, [[0.0, 0.0], [0.0, 0.0]]
length = int(rate * 0.75)
for i in range(length):
    t = i / length
    k = int(at)
    if k + 1 >= n:
        break
    f = at - k
    # Two soft low-passes, closing from 5 kHz to 1.2 kHz.
    a = 1 - math.exp(-2 * math.pi * (5000 - 3800 * t) / rate)
    fade = math.cos(math.pi / 2 * t) ** 1.5
    for c in (0, 1):
        s = data[2 * k + c] * (1 - f) + data[2 * k + 2 + c] * f
        low[c][0] += a * (s - low[c][0])
        low[c][1] += a * (low[c][0] - low[c][1])
        out.append(low[c][1] * fade)
    # From four semitones down to an octave down.
    at += 2 ** (-(4 + 8 * t) / 12)

# As loud as the join sound.
rms = lambda v: math.sqrt(sum(s * s for s in v) / len(v))
gain = rms(data) / rms(out) * math.sqrt(len(data) / len(out))
gain = min(gain, max(map(abs, data)) / max(map(abs, out)))
with wave.open("leave.wav", "wb") as w:
    w.setnchannels(2)
    w.setsampwidth(2)
    w.setframerate(rate)
    w.writeframes(b"".join(struct.pack("<h", round(s * gain)) for s in out))
