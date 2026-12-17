"""Draws the ZeroCukru icon: a zero-sugar pomegranate soda can.

Writes, next to this script:
  icon.png        256 px preview
  icon.ico        16-256 px, for the installer
  icon.res        the same images as a Windows resource; link.exe takes it
                  directly (see app/build.rs), so no resource compiler is needed
  icon-128.rgba   raw 128x128 RGBA, for the window icon

Plain Python, no packages: python app/assets/make_icon.py
"""

import math
import os
import struct
import zlib

N = 768  # drawing size; smaller icons are averaged down from it
SIZES = [256, 128, 64, 48, 32, 24, 16]
HERE = os.path.dirname(os.path.abspath(__file__))


def clamp(v, lo=0.0, hi=1.0):
    return lo if v < lo else hi if v > hi else v


def smooth(e0, e1, x):
    t = clamp((x - e0) / (e1 - e0))
    return t * t * (3 - 2 * t)


def mix(a, b, t):
    return tuple(a[i] + (b[i] - a[i]) * t for i in range(3))


def hexc(h):
    return tuple(int(h[i:i + 2], 16) / 255 for i in (1, 3, 5))


def sd_round_rect(x, y, cx, cy, hw, hh, r):
    qx = abs(x - cx) - hw + r
    qy = abs(y - cy) - hh + r
    out = math.hypot(max(qx, 0), max(qy, 0))
    return out + min(max(qx, qy), 0) - r


def sd_ellipse(x, y, cx, cy, rx, ry):
    # Good enough near the edge, which is all the anti-aliasing needs.
    k = math.hypot((x - cx) / rx, (y - cy) / ry)
    return (k - 1) * min(rx, ry)


def sd_circle(x, y, cx, cy, r):
    return math.hypot(x - cx, y - cy) - r


def cover(d):
    return clamp(0.5 - d)


BERRY_DARK = hexc("#2c0414")
BERRY = hexc("#7d0f33")
BERRY_LIGHT = hexc("#c4245a")
SILVER_DARK = hexc("#5e5a60")
SILVER = hexc("#b9b4b8")
SILVER_LIGHT = hexc("#f1eef0")
CREAM = hexc("#fbf1e6")
SEED = hexc("#ff3d6e")
OUTLINE = hexc("#14040b")

CX = 384
LEFT, RIGHT = 214, 554
TOP, BOTTOM = 178, 702


def cylinder(u, dark, mid, light):
    """Shading across a can: dark edges, a highlight a third of the way in."""
    c = mix(dark, mid, smooth(0.0, 0.22, u))
    c = mix(c, light, math.exp(-((u - 0.3) / 0.075) ** 2) * 0.85)
    return mix(c, dark, smooth(0.62, 1.0, u) * 0.8)


def neck_half_width(y):
    # Tapers from the body up to the lid.
    return 140 + 30 * smooth(112, 182, y)


def sd_can(x, y):
    body = sd_round_rect(x, y, CX, (TOP + BOTTOM) / 2, 170, (BOTTOM - TOP) / 2, 46)
    if 104 <= y <= 186:
        neck = abs(x - CX) - neck_half_width(y)
    else:
        neck = 1e9
    lid = sd_ellipse(x, y, CX, 112, 140, 30)
    return min(body, neck, lid)


SEEDS = [(262, 612, 19), (300, 650, 15), (250, 660, 12), (496, 600, 16), (520, 640, 11)]
BUBBLES = [(486, 236, 13), (512, 282, 9), (478, 318, 6)]


def pixel(x, y):
    """Colour and alpha at one point of the drawing."""
    col = (0, 0, 0)
    alpha = 0.0

    def over(c, a):
        nonlocal col, alpha
        if a <= 0:
            return
        col = tuple(c[i] * a + col[i] * (1 - a) for i in range(3))
        alpha = a + alpha * (1 - a)

    d_can = sd_can(x, y)
    over(OUTLINE, cover(d_can - 11))
    if d_can > 1:
        return col, alpha
    u = clamp((x - LEFT) / (RIGHT - LEFT))
    in_can = cover(d_can)
    # Body, or the silver neck and bottom rim.
    if y < 186:
        over(cylinder(u, SILVER_DARK, SILVER, SILVER_LIGHT), in_can)
    else:
        over(cylinder(u, BERRY_DARK, BERRY, BERRY_LIGHT), in_can)
        rim = cover(-(y - 668))
        over(cylinder(u, SILVER_DARK, SILVER, SILVER_LIGHT), in_can * rim)
        # A thin dark line where the rim meets the body.
        over(OUTLINE, in_can * cover(abs(y - 668) - 2.5) * 0.7)
    # The lid, its well and the tab.
    over(SILVER_LIGHT, cover(sd_ellipse(x, y, CX, 112, 140, 30)))
    over(SILVER, cover(sd_ellipse(x, y, CX, 115, 118, 22)))
    over(SILVER_DARK, cover(abs(sd_ellipse(x, y, CX, 115, 118, 22)) - 2))
    tab = sd_round_rect(x, y, CX, 108, 36, 12, 11)
    over(SILVER_LIGHT, cover(tab))
    over(SILVER_DARK, cover(sd_ellipse(x, y, CX + 12, 108, 10, 5)))
    # The big slanted zero.
    if y > 186:
        sx = x - CX + 0.2 * (y - 432)
        sy = y - 432
        outer = sd_ellipse(sx, sy, 0, 0, 112, 168)
        inner = sd_ellipse(sx, sy, 0, 0, 58, 114)
        ring = max(outer, -inner)
        shade = 0.82 + 0.18 * (1 - abs(u - 0.35) * 1.4)
        over(tuple(c * shade for c in CREAM), cover(ring) * in_can)
    # Pomegranate seeds and fizz.
    for sx, sy, r in SEEDS:
        d = sd_circle(x, y, sx, sy, r)
        if d < 2:
            over(OUTLINE, cover(d - 3) * in_can)
            over(SEED, cover(d) * in_can)
            over((1, 1, 1), cover(sd_circle(x, y, sx - r * 0.35, sy - r * 0.35, r * 0.28)) * in_can)
    for bx, by, r in BUBBLES:
        over(CREAM, cover(abs(sd_circle(x, y, bx, by, r)) - 2.2) * in_can)
    return col, alpha


def render():
    img = [[(0.0, 0.0, 0.0, 0.0)] * N for _ in range(N)]
    for y in range(60, 730):
        row = img[y]
        for x in range(190, 580):
            c, a = pixel(x + 0.5, y + 0.5)
            # Premultiplied, so averaging down keeps edges clean.
            row[x] = (c[0] * a, c[1] * a, c[2] * a, a)
    return img


def downsample(img, size):
    f = N // size
    out = []
    for oy in range(size):
        row = []
        for ox in range(size):
            r = g = b = a = 0.0
            for y in range(oy * f, oy * f + f):
                src = img[y]
                for x in range(ox * f, ox * f + f):
                    p = src[x]
                    r += p[0]
                    g += p[1]
                    b += p[2]
                    a += p[3]
            n = f * f
            r, g, b, a = r / n, g / n, b / n, a / n
            if a > 0:
                r, g, b = r / a, g / a, b / a
            row.append(tuple(int(round(clamp(v) * 255)) for v in (r, g, b, a)))
        out.append(row)
    return out


def png(pixels):
    h = len(pixels)
    w = len(pixels[0])
    raw = b"".join(b"\x00" + bytes(v for p in row for v in p) for row in pixels)

    def chunk(kind, data):
        return (struct.pack(">I", len(data)) + kind + data
                + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF))

    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 9))
            + chunk(b"IEND", b""))


def dib(pixels):
    """A 32-bit icon bitmap: BGRA rows bottom-up, then an empty AND mask."""
    h = len(pixels)
    w = len(pixels[0])
    header = struct.pack("<IiiHHIIiiII", 40, w, h * 2, 1, 32, 0, 0, 0, 0, 0, 0)
    xor = b"".join(bytes(v for p in row for v in (p[2], p[1], p[0], p[3])) for row in reversed(pixels))
    mask_row = ((w + 31) // 32) * 4
    return header + xor + b"\x00" * (mask_row * h)


def images():
    big = render()
    out = []
    for s in SIZES:
        px = downsample(big, s)
        # Vista and later read PNG for the big size; small sizes stay bitmaps
        # for older readers.
        out.append((s, px, png(px) if s >= 256 else dib(px)))
    return out


def ico(imgs):
    head = struct.pack("<HHH", 0, 1, len(imgs))
    offset = 6 + 16 * len(imgs)
    entries = b""
    data = b""
    for s, _, blob in imgs:
        entries += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(blob), offset + len(data))
        data += blob
    return head + entries + data


def res(imgs):
    def entry(kind, name, blob, flags):
        header = struct.pack("<II", len(blob), 32)
        header += struct.pack("<HHHH", 0xFFFF, kind, 0xFFFF, name)
        header += struct.pack("<IHHII", 0, flags, 0x0409, 0, 0)
        pad = (4 - len(blob) % 4) % 4
        return header + blob + b"\x00" * pad

    out = struct.pack("<II", 0, 32) + struct.pack("<HHHH", 0xFFFF, 0, 0xFFFF, 0) + b"\x00" * 16
    group = struct.pack("<HHH", 0, 1, len(imgs))
    for i, (s, _, blob) in enumerate(imgs, start=1):
        out += entry(3, i, blob, 0x1010)  # RT_ICON
        group += struct.pack("<BBBBHHIH", s % 256, s % 256, 0, 0, 1, 32, len(blob), i)
    out += entry(14, 1, group, 0x1030)  # RT_GROUP_ICON
    return out


def main():
    imgs = images()
    by_size = {s: px for s, px, _ in imgs}
    with open(os.path.join(HERE, "icon.png"), "wb") as f:
        f.write(png(by_size[256]))
    with open(os.path.join(HERE, "icon.ico"), "wb") as f:
        f.write(ico(imgs))
    with open(os.path.join(HERE, "icon.res"), "wb") as f:
        f.write(res(imgs))
    with open(os.path.join(HERE, "icon-128.rgba"), "wb") as f:
        f.write(bytes(v for row in by_size[128] for p in row for v in p))
    print("wrote icon.png, icon.ico, icon.res, icon-128.rgba")


if __name__ == "__main__":
    main()
