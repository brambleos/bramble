#!/usr/bin/env python3
"""Write the GIFs the live test runs on, out of bytes rather than out of a library,
because a library decides things a test should not have to take on trust: whether
the rows went out interlaced, which disposal each frame asked for, where each frame
sits, and how many times the file said to play.

The pictures are drawn with PIL and written here by hand. The LZW is the
uncompressed kind: one code per pixel, the table cleared before it can fill, which
is what a reader that has to build the table as it goes prefers from a test.

usage: python3 -I scripts/preview-gif-assets.py [--out DIR]
"""
import argparse
import os

from PIL import Image, ImageDraw

# The still that the same window is measured against: the first frame of the
# animated picture, as a PNG, so the one file cannot be blamed for the cost.
STILL = "png-320x240.png"

BACK, RED, GREEN, AMBER, WHITE = (0x20, 0x24, 0x28), (0xF0, 0x30, 0x30), (0x30, 0xE0, 0x60), (0xE8, 0xC0, 0x30), (0xFF, 0xFF, 0xFF)
PAL = [BACK, RED, GREEN, AMBER, WHITE]


class Bits:
    """Codes packed low bits first, the way a GIF packs them."""

    def __init__(self):
        self.out, self.acc, self.n = bytearray(), 0, 0

    def put(self, code, size):
        self.acc |= code << self.n
        self.n += size
        while self.n >= 8:
            self.out.append(self.acc & 0xFF)
            self.acc >>= 8
            self.n -= 8

    def done(self):
        return bytes(self.out) + (bytes([self.acc & 0xFF]) if self.n else b"")


def lzw(idx):
    """The indices, sent as they are: a clear code to open, one code per pixel, a
    clear code before the table can fill, and an end code."""
    b, clear, end = Bits(), 1 << 8, (1 << 8) + 1
    (size, nxt, fresh) = (9, end + 1, True)
    b.put(clear, size)
    for i in idx:
        b.put(i, size)
        if fresh:
            fresh = False
            continue
        nxt += 1
        if nxt == 1 << size and size < 12:
            size += 1
        if nxt >= 1 << 12:
            b.put(clear, size)
            (size, nxt, fresh) = (9, end + 1, True)
    b.put(end, size)
    return b.done()


def blocks(data):
    out = bytearray()
    for i in range(0, len(data), 0xFF):
        part = data[i:i + 0xFF]
        out += bytes([len(part)]) + part
    return out + b"\0"


def table(pal):
    n = 2
    while n < len(pal):
        n *= 2
    flat = bytearray()
    for c in list(pal) + [(0, 0, 0)] * n:
        flat += bytes(c)
    return bytes(flat[:3 * n]), n.bit_length() - 2


MANIFEST = []


def write(path, w, h, frames, delay, loop=None, pal=PAL):
    """One GIF. A frame is a dict of where it sits, its index rows in the order they
    are to be written — the interlace order for an interlaced frame — and what it
    asks for: interlace, disposal, and the transparent index."""
    d = bytearray(b"GIF89a" + w.to_bytes(2, "little") + h.to_bytes(2, "little"))
    d.append(0x80 | table(pal)[1])
    d += bytes([0, 0]) + table(pal)[0]
    if loop is not None:
        d += bytes([0x21, 0xFF, 0x0B]) + b"NETSCAPE2.0" + bytes([3, 1]) + loop.to_bytes(2, "little") + b"\0"
    for f in frames:
        (x, y, rows) = (f["x"], f["y"], f["rows"])
        (inter, disposal, trans) = (f.get("interlace", False), f.get("disposal", 1), f.get("trans"))
        d += bytes([0x21, 0xF9, 0x04, (1 if trans is not None else 0) | disposal << 2])
        d += delay.to_bytes(2, "little") + bytes([trans or 0, 0])
        d.append(0x2C)
        d += x.to_bytes(2, "little") + y.to_bytes(2, "little") + len(rows[0]).to_bytes(2, "little") + len(rows).to_bytes(2, "little")
        d.append(0x40 if inter else 0)
        d.append(8)
        d += blocks(lzw([i for row in rows for i in row]))
    d.append(0x3B)
    os.makedirs(os.path.dirname(path) or ".", exist_ok=True)
    with open(path, "wb") as f:
        f.write(bytes(d))
    size = {(f["x"], f["y"], len(f["rows"][0]), len(f["rows"])) for f in frames}
    where = "whole canvas" if size == {(0, 0, w, h)} else f"{len(size)} places and sizes"
    shown = lambda k: sorted({f.get(k) for f in frames} - {None})  # noqa: E731
    MANIFEST.append({"name": os.path.basename(path), "w": w, "h": h, "frames": len(frames),
                     "delay": delay, "loop": loop, "whole": size == {(0, 0, w, h)},
                     "disposal": shown("disposal"), "interlace": shown("interlace"),
                     "transparent": shown("trans")})
    print(f"{os.path.basename(path)}: {w}x{h}, {len(frames)} frames, {delay} cs each, loop {loop}, {where}, "
          f"interlaced {shown('interlace')}, disposal {shown('disposal')}, transparent {shown('trans')}")


def full(rows, **kw):
    """A frame over the whole canvas, asking for what `kw` says."""
    return {"x": 0, "y": 0, "rows": rows, **kw}


def part(x, y, rows, **kw):
    """A frame over part of the canvas."""
    return {"x": x, "y": y, "rows": rows, **kw}


def interlaced(rows):
    """The rows of a picture in the order an interlaced GIF sends them."""
    h = len(rows)
    order = list(range(0, h, 8)) + list(range(4, h, 8)) + list(range(2, h, 4)) + list(range(1, h, 2))
    return [rows[y] for y in order]


def grid_scene(w, h, i, n):
    """The timing picture: a band marching down, a bar along the bottom as long as
    the frame number, and the number itself in squares along the top. Every pixel
    belongs to one of the five palette entries."""
    im = Image.new("RGB", (w, h), BACK)
    d = ImageDraw.Draw(im)
    band = max(h // n, 1)
    y = (i * band) % (h - band)
    d.rectangle([0, y, w - 1, y + band - 1], fill=PAL[i % 3 + 1])
    d.rectangle([8, h - 26, 8 + (w - 16) * i // max(n - 1, 1), h - 10], fill=WHITE)
    for k in range(i + 1):
        d.rectangle([10 + k * 26, 10, 30 + k * 26, 34], fill=WHITE)
    index = {c: n for n, c in enumerate(PAL)}
    px = im.load()
    return [[index[px[x, y]] for x in range(w)] for y in range(h)]


def block_scene(w, h, i, n):
    """A grid that never moves, and a block that does."""
    im = Image.new("RGB", (w, h), BACK)
    d = ImageDraw.Draw(im)
    for x in range(0, w, 20):
        d.line([x, 0, x, h - 1], fill=WHITE)
    x = 10 + (i - 1) * 22 if i else 0
    if i:
        d.rectangle([x, h // 2 - 14, x + 28, h // 2 + 14], fill=PAL[i % 3 + 1])
    index = {c: n for n, c in enumerate(PAL)}
    px = im.load()
    return (x, [[index[px[xx, y]] for xx in range(w)] for y in range(h)])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default="build/gif/pictures")
    a = ap.parse_args()
    o = lambda n: os.path.join(a.out, n)  # noqa: E731
    (W, H) = (320, 240)

    # The one that gets timed: eight frames, a tenth of a second each, for ever.
    # Whole canvas, disposal 1, so each frame is wholly itself and a screenshot says
    # plainly which frame it caught.
    big = [grid_scene(W, H, i, 8) for i in range(8)]
    write(o("gif-8-320x240-10fps.gif"), W, H, [full(b, disposal=1) for b in big], 10, loop=0)

    # Five frames of the same, a fifth of a second each, played twice: a loop count
    # with an end, and the picture left standing on the frame it finished with.
    five = [grid_scene(W, H, i, 5) for i in range(5)]
    write(o("gif-5-320x240-5fps-twice.gif"), W, H, [full(b, disposal=1) for b in five], 20, loop=2)

    # The same five frames with the rows sent in the interlace order, disposing to
    # the backdrop between them.
    write(o("gif-5-320x240-5fps-interlaced.gif"), W, H, [full(b, interlace=True, disposal=2) for b in (interlaced(r) for r in five)], 20, loop=0)

    # A block over a still grid, in a frame covering only the block's place, with
    # the grid's own colour transparent and disposal 2: the grid has to come back
    # wherever the block has been, which is what a picture that moves in part looks
    # like when only that part is redrawn.
    (w, h) = (160, 120)
    # The same window with a picture that does not move, of the same size and the
    # same colours, which is what the cost of animating is measured against.
    still = Image.new("P", (W, H), 0)
    still.putpalette([c for p in PAL for c in p] + [0] * (768 - 3 * len(PAL)))
    px = still.load()
    for y, row in enumerate(big[0]):
        for x, i in enumerate(row):
            px[x, y] = i
    still.save(o(STILL))
    print(f"{STILL}: {W}x{H}, one frame, the picture the timed GIF starts on")

    small = [block_scene(w, h, i, 6) for i in range(6)]
    frames = [full(small[0][1], disposal=2)]
    for i, (x, rows) in enumerate(small[1:], 1):
        cut = [rows[y][x:x + 28] for y in range(h // 2 - 14, h // 2 + 14)]
        frames.append(part(x, h // 2 - 14, cut, disposal=2, trans=0))
    write(o("gif-6-160x120-block.gif"), w, h, frames, 25, loop=0)

    # What was drawn, as one file, so the test on the machine can say what each
    # picture was built to do without being told twice.
    with open(o("manifest.json"), "w") as f:
        __import__("json").dump(MANIFEST, f, indent=1)
    print(f"{len(MANIFEST)} GIFs and the still, and manifest.json, in {a.out}")


main()
