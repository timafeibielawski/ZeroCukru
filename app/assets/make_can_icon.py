"""Makes the ZeroCukru app icon from the can in the logo art.

The art is a picture on white; this cuts the can out (everything light that
touches the border goes transparent), trims it, centres it on a square and
writes, next to this script:
  icon.png        256 px preview
  icon.ico        16-256 px, for the installer
  icon.res        the same images as a Windows resource (see app/build.rs)
  icon-128.rgba   raw 128x128 RGBA, for the window icon

Give it the can cropped from the art, as raw RGBA, with its size:
  ffmpeg -i logo.webp -vf "crop=258:392:230:128" -f rawvideo -pix_fmt rgba can.rgba
  python app/assets/make_can_icon.py can.rgba 258 392

Plain Python, no packages.
"""

import os
import sys
from collections import deque

import make_icon

HERE = os.path.dirname(os.path.abspath(__file__))


def load(path, w, h):
    data = open(path, "rb").read()
    assert len(data) == w * h * 4, "size doesn't match the raw file"
    return [[list(data[(y * w + x) * 4:(y * w + x) * 4 + 4]) for x in range(w)] for y in range(h)]


def light(p):
    # The paper and the grey shadow and grain on it: anything not coloured
    # and not as dark as the can's black outline, which stops the fill.
    lo, hi = min(p[:3]), max(p[:3])
    return hi > 95 and hi - lo < 45


def cut_out(px):
    h, w = len(px), len(px[0])
    seen = [[False] * w for _ in range(h)]
    todo = deque()
    for x in range(w):
        todo.extend([(x, 0), (x, h - 1)])
    for y in range(h):
        todo.extend([(0, y), (w - 1, y)])
    while todo:
        x, y = todo.popleft()
        if seen[y][x] or not light(px[y][x]):
            continue
        seen[y][x] = True
        px[y][x][3] = 0
        for nx, ny in ((x + 1, y), (x - 1, y), (x, y + 1), (x, y - 1)):
            if 0 <= nx < w and 0 <= ny < h and not seen[ny][nx]:
                todo.append((nx, ny))
    # The shadow's darker grey hugs the outline: peel grey off the edge a
    # few pixels deep, down to the black line itself.
    def grey(p):
        lo, hi = min(p[:3]), max(p[:3])
        return hi > 45 and hi - lo < 45

    for _ in range(4):
        peel = []
        for y in range(h):
            for x in range(w):
                p = px[y][x]
                if p[3] == 0 or not grey(p):
                    continue
                if any(
                    0 <= nx < w and 0 <= ny < h and px[ny][nx][3] == 0
                    for nx, ny in ((x + 1, y), (x - 1, y), (x, y + 1), (x, y - 1))
                ):
                    peel.append(p)
        for p in peel:
            p[3] = 0
    return px


def square(px, pad=0.04):
    h, w = len(px), len(px[0])
    ys = [y for y in range(h) if any(px[y][x][3] for x in range(w))]
    xs = [x for x in range(w) if any(px[y][x][3] for y in range(h))]
    x0, x1, y0, y1 = min(xs), max(xs) + 1, min(ys), max(ys) + 1
    side = int(max(x1 - x0, y1 - y0) * (1 + 2 * pad))
    out = [[[0, 0, 0, 0] for _ in range(side)] for _ in range(side)]
    ox = (side - (x1 - x0)) // 2
    oy = (side - (y1 - y0)) // 2
    for y in range(y0, y1):
        for x in range(x0, x1):
            out[oy + y - y0][ox + x - x0] = px[y][x]
    return out


def resize(px, size):
    """Area average, weighted by alpha so the edge doesn't go grey."""
    n = len(px)
    out = []
    for oy in range(size):
        ya, yb = oy * n / size, (oy + 1) * n / size
        row = []
        for ox in range(size):
            xa, xb = ox * n / size, (ox + 1) * n / size
            acc = [0.0, 0.0, 0.0, 0.0]
            area = 0.0
            for y in range(int(ya), min(n, int(yb) + 1)):
                wy = min(yb, y + 1) - max(ya, y)
                if wy <= 0:
                    continue
                for x in range(int(xa), min(n, int(xb) + 1)):
                    wx = min(xb, x + 1) - max(xa, x)
                    if wx <= 0:
                        continue
                    wgt = wx * wy
                    p = px[y][x]
                    a = p[3] / 255 * wgt
                    acc[0] += p[0] * a
                    acc[1] += p[1] * a
                    acc[2] += p[2] * a
                    acc[3] += a
                    area += wgt
            if acc[3] > 0:
                row.append((
                    round(acc[0] / acc[3]),
                    round(acc[1] / acc[3]),
                    round(acc[2] / acc[3]),
                    round(acc[3] / area * 255),
                ))
            else:
                row.append((0, 0, 0, 0))
        out.append(row)
    return out


def main():
    path, w, h = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
    big = square(cut_out(load(path, w, h)))
    imgs = []
    for s in make_icon.SIZES:
        px = resize(big, s)
        imgs.append((s, px, make_icon.png(px) if s >= 256 else make_icon.dib(px)))
    by_size = {s: px for s, px, _ in imgs}
    with open(os.path.join(HERE, "icon.png"), "wb") as f:
        f.write(make_icon.png(by_size[256]))
    with open(os.path.join(HERE, "icon.ico"), "wb") as f:
        f.write(make_icon.ico(imgs))
    with open(os.path.join(HERE, "icon.res"), "wb") as f:
        f.write(make_icon.res(imgs))
    with open(os.path.join(HERE, "icon-128.rgba"), "wb") as f:
        f.write(bytes(v for row in by_size[128] for p in row for v in p))
    print("wrote icon.png, icon.ico, icon.res, icon-128.rgba")


if __name__ == "__main__":
    main()
