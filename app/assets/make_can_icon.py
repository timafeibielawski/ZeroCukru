"""Makes the icon files from can.png, the ZeroCukru can.

can.png is a true pixel sprite: 60x84, one picture pixel per cell. Sizes are
picked so that a cell is a whole number of pixels, or a pixel a whole number
of cells, wherever the size allows.

The app draws can.png itself (theme::paint_can); this writes the rest:
  icon.png        256 px preview
  icon.ico        16-256 px, for the installer
  icon.res        the same images as a Windows resource; link.exe takes it
                  directly, so no resource compiler is needed (see app/build.rs)
  icon-128.rgba   raw 128x128 RGBA, for the window icon

Plain Python, no image libraries: `python app/assets/make_can_icon.py`.
"""
import os
import struct
import zlib

# Icon size -> height of the can in it: 3x, 3/2, 3/4, 1/2, 1/3, 1/4. The
# smallest, for the tray, fills its square and gets help: see `tiny`.
SIZES = {256: 252, 128: 126, 64: 63, 48: 42, 32: 28, 24: 21, 16: 16}
DARK = (24, 1, 8, 255)
RED = (250, 36, 90, 255)
ZERO = """
................
................
................
................
......####......
......#rrr#.....
.....#r##r#.....
.....#r##r#.....
.....#r##r#.....
....#r##r#......
....#r##r#......
....#rrr#.......
....####........
................
................
................
"""
HERE = os.path.dirname(os.path.abspath(__file__))


def read_png(path):
    data = open(path, "rb").read()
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


def scale(w, h, rows, height):
    """The picture at `height`, averaged by area: exact copies of the cells
    at whole multiples. Colours are weighed by their alpha, so the
    transparent surroundings don't darken the edge."""
    width = round(w * height / h)

    def spans(n, size):
        out = []
        for i in range(size):
            a, b = i * n / size, (i + 1) * n / size
            out.append([(k, min(b, k + 1) - max(a, k)) for k in range(int(a), min(n, int(b) + 1))
                        if min(b, k + 1) - max(a, k) > 1e-9])
        return out

    across, down = spans(w, width), spans(h, height)
    result = []
    for ys in down:
        line = []
        for xs in across:
            r = g = b = alpha = area = 0.0
            for y, fy in ys:
                row = rows[y]
                for x, fx in xs:
                    f = fx * fy
                    a = row[x * 4 + 3] * f
                    r += row[x * 4] * a
                    g += row[x * 4 + 1] * a
                    b += row[x * 4 + 2] * a
                    alpha += a
                    area += f
            if alpha > 0:
                line.append((round(r / alpha), round(g / alpha), round(b / alpha), round(alpha / area)))
            else:
                line.append((0, 0, 0, 0))
        result.append(line)
    return result


def square(px, size):
    """`px` in the middle of a transparent square."""
    clear = (0, 0, 0, 0)
    w, h = len(px[0]), len(px)
    left, top = (size - w) // 2, (size - h) // 2
    row = [clear] * size
    return ([row] * top + [[clear] * left + line + [clear] * (size - w - left) for line in px]
            + [row] * (size - h - top))


def tiny(px):
    """The same can at 16 px: a little brighter, since its thin light outline
    averages away, and with the 0 redrawn, which averages away too."""
    out = []
    for line, marks in zip(px, ZERO.split()):
        out.append([
            {"#": DARK, "r": RED}.get(m)
            or (*(min(255, round(v * 1.25)) for v in p[:3]), min(255, round(p[3] * 1.35)))
            for p, m in zip(line, marks)
        ])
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
    w, h, rows = read_png(os.path.join(HERE, "can.png"))
    imgs = []
    for s, height in SIZES.items():
        px = square(scale(w, h, rows, height), s)
        if s == 16:
            px = tiny(px)
        # Vista and later read PNG for the big size; small sizes stay bitmaps
        # for older readers.
        imgs.append((s, px, png(px) if s >= 256 else dib(px)))
    by_size = {s: px for s, px, _ in imgs}
    for name, data in [
        ("icon.png", png(by_size[256])),
        ("icon.ico", ico(imgs)),
        ("icon.res", res(imgs)),
        ("icon-128.rgba", bytes(v for row in by_size[128] for p in row for v in p)),
    ]:
        with open(os.path.join(HERE, name), "wb") as f:
            f.write(data)
        print("wrote", name)


if __name__ == "__main__":
    main()
