"""Draws the ZeroCukru icon: a realistic zero-sugar cherry-cola soda can.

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


# A 12 oz can in deep cherry-cola maroon paint (the look of a classic
# dark-cherry soda can), drawn with perspective: the lid and base are
# ellipses, so every ring around the can bows the same way.
PAINT_DARK = hexc("#22030c")
PAINT = hexc("#6a0d22")
PAINT_LIGHT = hexc("#b51f45")
ALU_DARK = hexc("#4a474c")
ALU = hexc("#a7a2a8")
ALU_LIGHT = hexc("#f4f2f4")
CREAM = hexc("#fbf1e6")
OUTLINE = hexc("#12030a")

CX = 384
R = 150            # body half width
LID_Y, LID_R = 118, 124
SHOULDER = 214     # where the neck meets the full body
BASE_TOP, BASE_Y, BASE_R = 648, 688, 132
TILT = 0.2         # ellipse height / width: how much we look down on it


def half_width(y):
    """The can's silhouette, top to bottom."""
    if y < SHOULDER:
        return LID_R + 4 + (R - LID_R - 4) * smooth(LID_Y + 10, SHOULDER, y)
    if y > BASE_TOP:
        return R - (R - BASE_R) * smooth(BASE_TOP, BASE_Y, y)
    return R


def sd_can(x, y):
    d = 1e9
    if LID_Y <= y <= BASE_Y:
        d = abs(x - CX) - half_width(y)
    d = min(d, sd_ellipse(x, y, CX, LID_Y, LID_R + 4, (LID_R + 4) * TILT))
    if y >= BASE_Y - 1:
        d = min(d, sd_ellipse(x, y, CX, BASE_Y, BASE_R, BASE_R * TILT))
    return d


def metal(u, dark, mid, light, gloss=1.0):
    """Shiny cylinder lit from the front left: a sharp window reflection,
    a soft second one on the right, dark edges and a thin rim light."""
    u = clamp(u, -1.0, 1.0)
    theta = math.asin(u)
    diffuse = 0.25 + 0.75 * max(0.0, math.cos(theta + 0.45))
    c = mix(dark, mid, clamp(diffuse))
    c = mix(c, light, gloss * 0.95 * math.exp(-((u + 0.46) / 0.065) ** 2))
    c = mix(c, light, gloss * 0.45 * math.exp(-((u + 0.30) / 0.03) ** 2))
    c = mix(c, light, gloss * 0.32 * math.exp(-((u - 0.6) / 0.13) ** 2))
    c = mix(c, dark, smooth(0.78, 1.0, abs(u)) * 0.75)
    return mix(c, mid, smooth(0.93, 1.0, u) * 0.5)


def bow(x, y):
    """Distance below the front of a ring through (x, y): rings round the
    can dip in the middle because we look down at them."""
    hw = half_width(y)
    u = clamp((x - CX) / hw, -1.0, 1.0)
    return y - TILT * hw * math.sqrt(1 - u * u)


def rand(i, k):
    v = math.sin(i * 12.9898 + k * 78.233) * 43758.5453
    return v - math.floor(v)


# Condensation: (x, y, r) on the body, stretched a little downwards.
DROPS = []
for i in range(42):
    dx = CX + (rand(i, 1) * 2 - 1) * (R - 22)
    dy = 240 + rand(i, 2) * 390
    dr = 3 + rand(i, 3) ** 2 * 9
    DROPS.append((dx, dy, dr))
STREAKS = [(300, 300, 470), (452, 360, 560), (338, 470, 600)]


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
    over(OUTLINE, cover(d_can - 7))
    if d_can > 1:
        return col, alpha
    inside = cover(d_can)
    hw = half_width(min(max(y, LID_Y), BASE_Y))
    u = (x - CX) / hw
    ring_y = bow(x, y)

    # Paint on the body; bare aluminium on the neck and the base.
    if ring_y < SHOULDER - 18:
        c = metal(u, ALU_DARK, ALU, ALU_LIGHT)
        # The neck's ridges.
        if ring_y < SHOULDER - 40:
            c = mix(c, ALU_DARK, 0.18 * (0.5 + 0.5 * math.sin(ring_y * 0.9)))
        over(c, inside)
    elif ring_y > BASE_TOP - 8:
        over(metal(u, ALU_DARK, ALU, ALU_LIGHT, 0.8), inside)
    else:
        over(metal(u, PAINT_DARK, PAINT, PAINT_LIGHT), inside)
        # Thin cream bands under the shoulder and above the base.
        for band in (SHOULDER + 6, BASE_TOP - 26):
            b = cover(abs(ring_y - band) - 3.5)
            over(metal(u, mix(CREAM, PAINT_DARK, 0.6), CREAM, (1, 1, 1), 0.5), b * inside)
        # Seams between paint and metal.
        for seam in (SHOULDER - 18, BASE_TOP - 8):
            over(OUTLINE, cover(abs(ring_y - seam) - 1.6) * inside * 0.55)

        # The slanted zero, wrapped round the can.
        sx = math.asin(clamp(u, -0.999, 0.999)) * hw
        sy = y - 432
        lx = sx + 0.2 * sy
        if abs(u) < 0.92:
            outer = sd_ellipse(lx, sy, 0, 0, 104, 160)
            inner = sd_ellipse(lx, sy, 0, 0, 52, 106)
            ring = max(outer, -inner)
            # Drop shadow, then the letter in the same light as the can.
            sh_outer = sd_ellipse(lx - 9, sy - 9, 0, 0, 104, 160)
            sh_inner = sd_ellipse(lx - 9, sy - 9, 0, 0, 52, 106)
            over(PAINT_DARK, cover(max(sh_outer, -sh_inner)) * inside * 0.75)
            letter = metal(u, mix(CREAM, PAINT_DARK, 0.45), CREAM, (1, 1, 1), 0.7)
            over(letter, cover(ring) * inside)
            over(OUTLINE, cover(abs(ring) - 1.2) * inside * 0.35)

        # Condensation drops and a few trickles.
        for i, (dx, dy, dr) in enumerate(DROPS):
            ex, ey = (x - dx) / dr, (y - dy) / (dr * 1.25)
            k = ex * ex + ey * ey
            if k < 1.4:
                a = cover((math.sqrt(k) - 1) * dr) * inside
                # Water lifts the paint's colour; a darker lower lip.
                body = mix(metal(u, PAINT_DARK, PAINT, PAINT_LIGHT), PAINT_LIGHT, 0.25)
                over(body, a * 0.45)
                over(PAINT_DARK, a * clamp(ey) * 0.35)
                hl = cover(sd_circle(x, y, dx - dr * 0.35, dy - dr * 0.45, dr * 0.3))
                over((1, 1, 1), hl * inside * 0.9)
        for sx0, y0, y1 in STREAKS:
            if y0 < y < y1:
                wob = 3 * math.sin(y * 0.05 + sx0)
                w = 3.2 * (1 - (y - y0) / (y1 - y0) * 0.4)
                a = cover(abs(x - sx0 - wob) - w) * inside
                over(mix(metal(u, PAINT_DARK, PAINT, PAINT_LIGHT), PAINT_DARK, 0.3), a * 0.6)
                over((1, 1, 1), cover(abs(x - sx0 - wob + w * 0.5) - 0.8) * a * 0.7)

    # The base: a dark curved underside.
    if y > BASE_Y - 2:
        under = cover(sd_ellipse(x, y, CX, BASE_Y, BASE_R, BASE_R * TILT))
        if y > BASE_Y:
            over(mix(ALU_DARK, OUTLINE, 0.4), under * 0.6)

    # The lid: rolled rim, recessed panel, ring pull.
    rim = sd_ellipse(x, y, CX, LID_Y, LID_R + 4, (LID_R + 4) * TILT)
    if rim < 1:
        lu = (x - CX) / (LID_R + 4)
        over(metal(lu, ALU_DARK, ALU, ALU_LIGHT), cover(rim))
        panel = sd_ellipse(x, y, CX, LID_Y + 3, LID_R - 14, (LID_R - 14) * TILT)
        depth = clamp((y - (LID_Y - 22)) / 44)
        over(mix(ALU_DARK, ALU, 0.45 + 0.4 * depth), cover(panel))
        over(ALU_LIGHT, cover(abs(panel) - 1.6) * 0.8)
        # Mouth score line, then the ring pull lying over it: a flat
        # rounded plate with a finger hole and a small rivet.
        mouth = sd_ellipse(x, y, CX - 30, LID_Y + 7, 30, 7)
        over(ALU_DARK, cover(abs(mouth) - 1.0) * 0.45)
        tab = sd_round_rect(x, y, CX + 12, LID_Y + 2, 46, 9, 8)
        hole = sd_round_rect(x, y, CX + 34, LID_Y + 2, 16, 4, 4)
        loop = max(tab, -hole)
        over(ALU_DARK, cover(loop - 1.2) * 0.35)
        over(metal((x - CX - 12) / 46, ALU, ALU_LIGHT, (1, 1, 1), 0.5), cover(loop))
        over(ALU, cover(sd_ellipse(x, y, CX - 14, LID_Y + 2, 5, 2.5)))
        over(ALU_LIGHT, cover(sd_ellipse(x, y, CX - 15, LID_Y + 1, 2.5, 1.2)))
    return col, alpha


def render():
    img = [[(0.0, 0.0, 0.0, 0.0)] * N for _ in range(N)]
    for y in range(70, 735):
        row = img[y]
        for x in range(215, 555):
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
