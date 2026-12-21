"""Makes the ZeroCukru app icon from the can the app draws itself.

The can in the app is code (theme::paint_icon_can in app/src/gui/theme.rs),
so the icon is a render of it: an ignored test draws it at every icon size
(small sizes drawn small, with the simplified detail, not shrunk) and writes
raw RGBA files; this packs them into, next to this script:
  icon.png        256 px preview
  icon.ico        16-256 px, for the installer
  icon.res        the same images as a Windows resource (see app/build.rs)
  icon-128.rgba   raw 128x128 RGBA, for the window icon

  ZC_ICON_DIR=<empty folder> cargo test --release -p zerocukru --bin zerocukru icon_shot -- --ignored
  python app/assets/make_can_icon.py <that folder>

Plain Python, no packages.
"""

import os
import sys

import make_icon

HERE = os.path.dirname(os.path.abspath(__file__))


def load(folder, s):
    data = open(os.path.join(folder, f"icon-{s}.rgba"), "rb").read()
    assert len(data) == s * s * 4, f"icon-{s}.rgba is the wrong size"
    return [
        [tuple(data[(y * s + x) * 4:(y * s + x) * 4 + 4]) for x in range(s)]
        for y in range(s)
    ]


def main():
    folder = sys.argv[1]
    imgs = []
    for s in make_icon.SIZES:
        px = load(folder, s)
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
