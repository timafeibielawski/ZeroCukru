"""Draws the installer's side panel and banner from app/assets/can.png.

Plain Python (no image libraries): `python packaging/windows/make_setup_art.py`.
WiX wants 24-bit BMPs: 493x312 for the welcome/finish panel (art on the
left 164 px, dark text on the light rest) and 493x58 for the banner (dark
text on the left, so art goes on the right).
"""
import struct
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
sys.path.insert(0, str(ROOT / "app" / "assets"))
import make_can_icon  # noqa: E402

INK = (11, 10, 12)
PLUM = (48, 16, 38)
ACCENT = (208, 22, 60)
GOLD = (210, 172, 96)
PAPER = (243, 237, 228)


def can(height):
    """The can at `height`: how big it is, and a function for its pixels."""
    px = make_can_icon.scale(*make_can_icon.read_png(ROOT / "app" / "assets" / "can.png"), height)
    return len(px[0]), height, lambda x, y: (px[y][x][:3], px[y][x][3] / 255)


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


def place(picture, left, top):
    w, h, sampler = picture

    def paint(x, y, base):
        ix, iy = x - left, y - top
        if 0 <= ix < w and 0 <= iy < h:
            c, a = sampler(ix, iy)
            return mix(base, c, a)
        return base

    return paint


def main():
    # Side panel: dark plum fading to ink, gold rule, red stripe, the can.
    # Twice the sprite's size here and half in the banner: whole steps keep
    # its pixels square.
    big = can(168)
    icon = place(big, (160 - big[0]) // 2, 26)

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

    small = can(42)
    banner_icon = place(small, 493 - small[0] - 12, 7)

    def banner(x, y):
        if y >= 55:
            return GOLD if y < 57 else ACCENT
        if x >= 380:
            return banner_icon(x, y, mix(PAPER, PLUM, (x - 380) / 113))
        return PAPER

    write_bmp(HERE / "setup-banner.bmp", 493, 58, banner)


if __name__ == "__main__":
    sys.exit(main())
