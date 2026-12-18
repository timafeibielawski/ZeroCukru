"""Draws the installer's side panel and banner from app/assets/icon.png.

Plain Python (no image libraries): `python packaging/windows/make_setup_art.py`.
WiX wants 24-bit BMPs: 493x312 for the welcome/finish panel (art on the
left 164 px, dark text on the light rest) and 493x58 for the banner (dark
text on the left, so art goes on the right).
"""
import struct
import sys
import zlib
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent

INK = (11, 10, 12)
PLUM = (48, 16, 38)
ACCENT = (208, 22, 60)
GOLD = (210, 172, 96)
PAPER = (243, 237, 228)


def read_png(path):
    data = path.read_bytes()
    pos, idat, w, h = 8, b"", 0, 0
    while pos < len(data):
        n, kind = struct.unpack(">I4s", data[pos : pos + 8])
        body = data[pos + 8 : pos + 8 + n]
        if kind == b"IHDR":
            w, h, depth, color = struct.unpack(">IIBB", body[:10])
            assert (depth, color) == (8, 6), "expects 8-bit RGBA"
        elif kind == b"IDAT":
            idat += body
        pos += 12 + n
    raw, stride, rows, prev = zlib.decompress(idat), w * 4, [], bytearray(w * 4)
    for y in range(h):
        f = raw[y * (stride + 1)]
        line = bytearray(raw[y * (stride + 1) + 1 : (y + 1) * (stride + 1)])
        for i in range(stride):
            a = line[i - 4] if i >= 4 else 0
            b = prev[i]
            c = prev[i - 4] if i >= 4 else 0
            if f == 1:
                line[i] = (line[i] + a) & 255
            elif f == 2:
                line[i] = (line[i] + b) & 255
            elif f == 3:
                line[i] = (line[i] + (a + b) // 2) & 255
            elif f == 4:
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[i] = (line[i] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        rows.append(line)
        prev = line
    return w, h, rows


def icon_sampler(size):
    w, h, rows = read_png(ROOT / "app" / "assets" / "icon.png")

    def at(x, y):
        # Box filter down to `size`.
        x0, x1 = x * w // size, (x + 1) * w // size
        y0, y1 = y * h // size, (y + 1) * h // size
        acc, n = [0, 0, 0, 0], 0
        for yy in range(y0, max(y1, y0 + 1)):
            for xx in range(x0, max(x1, x0 + 1)):
                px = rows[yy][xx * 4 : xx * 4 + 4]
                a = px[3]
                for k in range(3):
                    acc[k] += px[k] * a
                acc[3] += a
                n += 1
        if acc[3] == 0:
            return (0, 0, 0), 0.0
        return tuple(acc[k] // acc[3] for k in range(3)), acc[3] / (255 * n)

    return at


def mix(a, b, t):
    return tuple(round(a[k] + (b[k] - a[k]) * t) for k in range(3))


def write_bmp(path, w, h, pixel):
    pad = (4 - w * 3 % 4) % 4
    body = bytearray()
    for y in range(h - 1, -1, -1):
        for x in range(w):
            r, g, b = pixel(x, y)
            body += bytes((b, g, r))
        body += b"\0" * pad
    header = struct.pack("<2sIHHI", b"BM", 54 + len(body), 0, 0, 54)
    info = struct.pack("<IiiHHIIiiII", 40, w, h, 1, 24, 0, len(body), 2835, 2835, 0, 0)
    path.write_bytes(header + info + body)


def place(sampler, size, left, top, background):
    def paint(x, y, base):
        ix, iy = x - left, y - top
        if 0 <= ix < size and 0 <= iy < size:
            c, a = sampler(ix, iy)
            return mix(base, c, a)
        return base

    return paint


def main():
    # Side panel: dark plum fading to ink, gold rule, red stripe, the can.
    size = 112
    icon = place(icon_sampler(size), size, (164 - size) // 2, 70, None)

    def dialog(x, y):
        if x >= 164:
            return PAPER
        if x >= 160:
            return GOLD if x < 162 else ACCENT
        base = mix(PLUM, INK, y / 312)
        if 214 <= y < 218:
            base = GOLD
        return icon(x, y, base)

    write_bmp(HERE / "setup-dialog.bmp", 493, 312, dialog)

    small = 48
    banner_icon = place(icon_sampler(small), small, 493 - small - 8, 5, None)

    def banner(x, y):
        if y >= 55:
            return GOLD if y < 57 else ACCENT
        if x >= 380:
            return banner_icon(x, y, mix(PAPER, PLUM, (x - 380) / 113))
        return PAPER

    write_bmp(HERE / "setup-banner.bmp", 493, 58, banner)


if __name__ == "__main__":
    sys.exit(main())
