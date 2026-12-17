import os
import random
import shutil
import struct
import subprocess
import sys
import zlib

import numpy as np
from PIL import Image, ImageFilter

OUT = sys.argv[1] if len(sys.argv) > 1 else "build/image-test"
PHOTO = "/System/Library/Desktop Pictures/Sonoma.heic"
rng = random.Random(1234)
nrng = np.random.default_rng(1234)
manifest = []
timing = []


def path(name):
    return os.path.join(OUT, name)


def have(tool):
    return shutil.which(tool) is not None


def run(*args, **kw):
    return subprocess.run(args, check=True, capture_output=True, **kw)


def div255(x):
    """To the nearest, as bramble-gui's image module rounds."""
    t = x + 128
    return (t + (t >> 8)) >> 8


def argb(rgba):
    rgba = rgba.astype(np.uint32)
    r, g, b, a = rgba[..., 0], rgba[..., 1], rgba[..., 2], rgba[..., 3]
    pm = lambda c: np.where(a == 255, c, div255(c * a))
    return (a << 24) | (pm(r) << 16) | (pm(g) << 8) | pm(b)


def write_ref(name, px):
    h, w = px.shape
    with open(path(name), "wb") as f:
        f.write(b"ARGB" + struct.pack("<II", w, h) + px.astype("<u4").tobytes())


def shrink(px, k):
    if k == 0:
        return px
    n = 1 << k
    h, w = px.shape
    oh, ow = -(-h // n), -(-w // n)
    pad = np.zeros((oh * n, ow * n), dtype=np.uint32)
    pad[:h, :w] = px
    cnt = np.zeros((oh * n, ow * n), dtype=np.uint32)
    cnt[:h, :w] = 1
    cnt = cnt.reshape(oh, n, ow, n).sum(axis=(1, 3))
    out = np.zeros((oh, ow), dtype=np.uint32)
    for s in (24, 16, 8, 0):
        c = ((pad >> s) & 255).reshape(oh, n, ow, n).sum(axis=(1, 3))
        out |= ((c + cnt // 2) // cnt).astype(np.uint32) << s
    return out


def want_for(w, h, k):
    return (-(-w // (1 << k)), -(-h // (1 << k)))


def add(kind, name, ww=0, wh=0, ref="-", tol=0):
    manifest.append(f"{kind} {name} {ww} {wh} {ref} {tol}")


def with_shrinks(kind, name, px, tol=0, ks=(1, 2, 3)):
    h, w = px.shape
    write_ref(name + ".argb", px)
    add(kind, name, 0, 0, name + ".argb", tol)
    for k in ks:
        ww, wh = want_for(w, h, k)
        ref = f"{name}.k{k}.argb"
        write_ref(ref, shrink(px, k))
        add(kind, name, ww, wh, ref, tol)


def chunk(t, data):
    return struct.pack(">I", len(data)) + t + data + struct.pack(">I", zlib.crc32(t + data) & 0xFFFFFFFF)


def pack(row, depth):
    if depth == 8:
        return bytes(int(v) for v in row)
    if depth == 16:
        return b"".join(struct.pack(">H", int(v)) for v in row)
    out, acc, n = bytearray(), 0, 0
    for v in row:
        acc = (acc << depth) | int(v)
        n += depth
        if n == 8:
            out.append(acc)
            acc, n = 0, 0
    if n:
        out.append(acc << (8 - n))
    return bytes(out)


def paeth(a, b, c):
    p = a + b - c
    pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
    return a if pa <= pb and pa <= pc else b if pb <= pc else c


def filt(raw, prev, bpp, ft):
    out = bytearray([ft])
    for i, x in enumerate(raw):
        a = raw[i - bpp] if i >= bpp else 0
        b = prev[i]
        c = prev[i - bpp] if i >= bpp else 0
        p = [0, a, b, (a + b) // 2, paeth(a, b, c)][ft]
        out.append((x - p) & 255)
    return bytes(out)


ADAM7 = [(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)]


def stored(data, final):
    out = b""
    for i in range(0, max(len(data), 1), 65535):
        part = data[i : i + 65535]
        last = final and i + 65535 >= len(data)
        out += bytes([1 if last else 0]) + struct.pack("<HH", len(part), len(part) ^ 0xFFFF) + part
    return out


def mixed(raw):
    n = len(raw)
    a, b, c = n // 5, 2 * n // 5, 3 * n // 5
    co = zlib.compressobj(6, zlib.DEFLATED, -15)
    head = co.compress(raw[:a]) + co.flush(zlib.Z_FULL_FLUSH)
    mid = stored(raw[a:b], False)
    co2 = zlib.compressobj(9, zlib.DEFLATED, -15, 9, zlib.Z_FIXED)
    tail = co2.compress(raw[b:c]) + co2.flush(zlib.Z_FULL_FLUSH)
    return head + mid + tail + stored(raw[c:], True)


def png(samples, ct, depth, interlace=False, plte=None, trns=None, level=6, strategy=None, idat=None, filters=None, mix=False):
    h, w, ch = samples.shape
    bpp = max(1, ch * depth // 8)
    passes = ADAM7 if interlace else [(0, 0, 1, 1)]
    raw = bytearray()
    for x0, y0, dx, dy in passes:
        sub = samples[y0::dy, x0::dx]
        if sub.size == 0:
            continue
        prev = bytes(len(pack(sub[0].reshape(-1), depth)))
        for row in sub:
            r = pack(row.reshape(-1), depth)
            ft = rng.randrange(5) if filters is None else filters
            raw += filt(r, prev, bpp, ft)
            prev = r
    if mix:
        z = b"\x78\x01" + mixed(bytes(raw)) + struct.pack(">I", zlib.adler32(bytes(raw)))
    else:
        co = zlib.compressobj(level, zlib.DEFLATED, 15, 9, strategy if strategy is not None else zlib.Z_DEFAULT_STRATEGY)
        z = co.compress(bytes(raw)) + co.flush()
    out = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, depth, ct, 0, 0, 1 if interlace else 0))
    out += chunk(b"tEXt", b"Comment\0test")
    if plte is not None:
        out += chunk(b"PLTE", bytes(np.asarray(plte, dtype=np.uint8).reshape(-1)))
    if trns is not None:
        out += chunk(b"tRNS", trns)
    step = idat or len(z) or 1
    for i in range(0, max(len(z), 1), step):
        out += chunk(b"IDAT", z[i : i + step])
    return out + chunk(b"IEND", b"")


def expect_png(samples, ct, depth, plte=None, alpha=None, key=None):
    s = samples.astype(np.uint32)
    to8 = (lambda v: v >> 8) if depth == 16 else (lambda v: v * (255 // ((1 << depth) - 1)))
    h, w, _ = s.shape
    rgba = np.zeros((h, w, 4), dtype=np.uint32)
    if ct == 3:
        pal = np.asarray(plte, dtype=np.uint32)
        al = np.full(256, 255, dtype=np.uint32)
        if alpha is not None:
            al[: len(alpha)] = list(alpha)
        idx = s[..., 0]
        rgba[..., :3] = pal[idx]
        rgba[..., 3] = al[idx]
    elif ct in (0, 4):
        g = to8(s[..., 0])
        rgba[..., 0] = rgba[..., 1] = rgba[..., 2] = g
        rgba[..., 3] = to8(s[..., 1]) if ct == 4 else 255
        if key is not None and ct == 0:
            rgba[..., 3] = np.where(s[..., 0] == key[0], 0, 255)
    else:
        for c in range(3):
            rgba[..., c] = to8(s[..., c])
        rgba[..., 3] = to8(s[..., 3]) if ct == 6 else 255
        if key is not None:
            m = (s[..., 0] == key[0]) & (s[..., 1] == key[1]) & (s[..., 2] == key[2])
            rgba[..., 3] = np.where(m, 0, 255)
    px = argb(rgba)
    if ct in (0, 2) and key is not None:
        px = np.where((rgba[..., 3] == 0), 0, px).astype(np.uint32)
    return px


def pattern(w, h, ch, depth, seed):
    r = np.random.default_rng(seed)
    mx = (1 << depth) - 1
    y, x = np.mgrid[0:h, 0:w]
    out = np.zeros((h, w, ch), dtype=np.int64)
    for c in range(ch):
        base = (x * (c + 3) * mx // max(w - 1, 1) + y * (7 - c) * mx // max(h - 1, 1)) // 4
        noise = r.integers(0, mx + 1, size=(h, w))
        out[..., c] = np.where(r.random((h, w)) < 0.3, noise, base % (mx + 1))
    return out


def gen_png():
    variants = []
    for depth in (1, 2, 4, 8, 16):
        variants.append((0, depth, None))
    variants += [(0, 2, "key"), (0, 8, "key"), (0, 16, "key"), (2, 8, None), (2, 16, None), (2, 8, "key"), (2, 16, "key")]
    variants += [(3, d, None) for d in (1, 2, 4, 8)] + [(3, d, "trns") for d in (1, 2, 4, 8)]
    variants += [(4, 8, None), (4, 16, None), (6, 8, None), (6, 16, None)]
    chans = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}
    for i, (ct, depth, extra) in enumerate(variants):
        for interlace in (False, True):
            w, h = (61, 37) if i % 2 else (37, 29)
            s = pattern(w, h, chans[ct], depth, 100 + i)
            plte = trns = alpha = key = None
            if ct == 3:
                n = 1 << depth
                plte = nrng.integers(0, 256, size=(n, 3))
                if extra == "trns":
                    alpha = nrng.integers(0, 256, size=max(1, n - 1))
                    alpha[0] = 0
                    trns = bytes(int(a) for a in alpha)
            if extra == "key":
                key = [int(s[h // 2, w // 2, c]) for c in range(chans[ct])]
                key = key * 3 if ct == 0 else key
                trns = b"".join(struct.pack(">H", k) for k in key[: (1 if ct == 0 else 3)])
            data = png(s, ct, depth, interlace, plte, trns)
            name = f"png-ct{ct}-d{depth}{'-' + extra if extra else ''}{'-i' if interlace else ''}.png"
            open(path(name), "wb").write(data)
            px = expect_png(s, ct, depth, plte, alpha, key)
            with_shrinks("exact", name, px)
            if w < 40:
                open(path("seeds/" + name), "wb").write(data)
    s = pattern(53, 41, 4, 8, 7)
    px = expect_png(s, 6, 8)
    for tag, kw in [("stored", dict(level=0)), ("fixed", dict(strategy=zlib.Z_FIXED)), ("rle", dict(strategy=zlib.Z_RLE)), ("huff", dict(strategy=zlib.Z_HUFFMAN_ONLY)), ("split", dict(idat=7)), ("split1", dict(idat=1)), ("best", dict(level=9))]:
        for f in (None, 0, 1, 2, 3, 4):
            name = f"png-rgba-{tag}-f{'r' if f is None else f}.png"
            open(path(name), "wb").write(png(s, 6, 8, False, filters=f, **kw))
            write_ref(name + ".argb", px)
            add("exact", name, 0, 0, name + ".argb")
            if tag == "stored" and f is None:
                open(path("seeds/" + name), "wb").write(png(pattern(20, 9, 4, 8, 8), 6, 8, False, level=0))
    big = pattern(230, 200, 4, 8, 9)
    bpx = expect_png(big, 6, 8)
    for tag, kw in [("stored", dict(level=0)), ("stored-split", dict(level=0, idat=4093)), ("mixed", dict(mix=True)), ("mixed-split", dict(mix=True, idat=777)), ("mixed-i", dict(mix=True, interlace=True))]:
        name = f"png-multi-{tag}.png"
        open(path(name), "wb").write(png(big, 6, 8, **kw))
        with_shrinks("exact", name, bpx)
    open(path("seeds/png-mixed.png"), "wb").write(png(pattern(24, 20, 4, 8, 5), 6, 8, mix=True, idat=50))
    for w, h in [(1, 1), (1, 9), (9, 1), (2, 2), (8, 8), (9, 9)]:
        for interlace in (False, True):
            s = pattern(w, h, 4, 8, w * 31 + h)
            name = f"png-tiny-{w}x{h}{'-i' if interlace else ''}.png"
            open(path(name), "wb").write(png(s, 6, 8, interlace))
            with_shrinks("exact", name, expect_png(s, 6, 8))
    bad = bytearray(open(path("png-ct2-d8.png"), "rb").read())
    bad[29] ^= 1
    open(path("png-bad-crc.png"), "wb").write(bad)
    add("err", "png-bad-crc.png")
    data = open(path("png-ct6-d8.png"), "rb").read()
    open(path("png-truncated.png"), "wb").write(data[: len(data) - 40])
    add("err", "png-truncated.png")


def bmp(w, h, bpp, rows, comp=0, masks=None, pal=None, hs=40, topdown=False):
    stride = (w * bpp + 31) // 32 * 4
    body = bytearray()
    order = rows if topdown else rows[::-1]
    for r in order:
        body += r + bytes(stride - len(r))
    palb = b""
    if pal is not None:
        palb = b"".join(bytes([c[2], c[1], c[0]]) + (b"" if hs == 12 else b"\0") for c in pal)
    if hs == 12:
        dib = struct.pack("<IHHHH", 12, w, h, 1, bpp)
    else:
        dib = struct.pack("<IiiHHIIiiII", hs, w, -h if topdown else h, 1, bpp, comp, len(body), 2835, 2835, len(pal) if pal is not None else 0, 0)
        if hs >= 52:
            m = list(masks or [0, 0, 0, 0]) + [0] * 4
            dib += struct.pack("<IIII", *m[:4])
            dib += bytes(hs - len(dib))
    extra = b""
    if masks is not None and hs < 52:
        extra = struct.pack("<III", *masks[:3]) + (struct.pack("<I", masks[3]) if comp == 6 else b"")
    off = 14 + len(dib) + len(extra) + len(palb)
    return b"BM" + struct.pack("<IHHI", off + len(body), 0, 0, off) + dib + extra + palb + bytes(body)


def gen_bmp():
    w, h = 61, 37
    rgb = pattern(w, h, 4, 8, 55).astype(np.uint32)
    rgb[..., 3] = np.where(rgb[..., 3] < 60, 0, rgb[..., 3])
    opaque = rgb.copy()
    opaque[..., 3] = 255
    px_opaque = argb(opaque)
    rows24 = [bytes(int(v) for c in row for v in (c[2], c[1], c[0])) for row in rgb]
    rows32 = [bytes(int(v) for c in row for v in (c[2], c[1], c[0], c[3])) for row in rgb]
    cases = []
    cases.append(("bmp-24.bmp", bmp(w, h, 24, rows24), px_opaque))
    cases.append(("bmp-24-topdown.bmp", bmp(w, h, 24, rows24, topdown=True), px_opaque))
    cases.append(("bmp-24-core.bmp", bmp(w, h, 24, rows24, hs=12), px_opaque))
    cases.append(("bmp-32-rgb.bmp", bmp(w, h, 32, rows32), px_opaque))
    cases.append(("bmp-32-bitfields-v5.bmp", bmp(w, h, 32, rows32, comp=3, masks=[0xFF0000, 0xFF00, 0xFF, 0xFF000000], hs=124), argb(rgb)))
    cases.append(("bmp-32-alphabitfields.bmp", bmp(w, h, 32, rows32, comp=6, masks=[0xFF0000, 0xFF00, 0xFF, 0xFF000000]), argb(rgb)))
    bgra = [bytes(int(v) for c in row for v in (c[3], c[0], c[1], c[2])) for row in rgb]
    cases.append(("bmp-32-bitfields-rgba.bmp", bmp(w, h, 32, bgra, comp=3, masks=[0xFF00, 0xFF0000, 0xFF000000, 0xFF], hs=108), argb(rgb)))
    r5 = (rgb[..., 0] >> 3).astype(np.uint32)
    g6 = (rgb[..., 1] >> 2).astype(np.uint32)
    b5 = (rgb[..., 2] >> 3).astype(np.uint32)
    v565 = (r5 << 11) | (g6 << 5) | b5
    rows565 = [b"".join(struct.pack("<H", int(v)) for v in row) for row in v565]
    sc = lambda v, bits: (v * 255 + ((1 << bits) - 1) // 2) // ((1 << bits) - 1)
    exp565 = np.stack([sc(r5, 5), sc(g6, 6), sc(b5, 5), np.full_like(r5, 255)], axis=-1)
    cases.append(("bmp-16-565.bmp", bmp(w, h, 16, rows565, comp=3, masks=[0xF800, 0x07E0, 0x001F]), argb(exp565)))
    g5 = (rgb[..., 1] >> 3).astype(np.uint32)
    v555 = (r5 << 10) | (g5 << 5) | b5
    rows555 = [b"".join(struct.pack("<H", int(v)) for v in row) for row in v555]
    exp555 = np.stack([sc(r5, 5), sc(g5, 5), sc(b5, 5), np.full_like(r5, 255)], axis=-1)
    cases.append(("bmp-16-555.bmp", bmp(w, h, 16, rows555), argb(exp555)))
    for bits in (1, 4, 8):
        n = 1 << bits
        pal = nrng.integers(0, 256, size=(n, 3))
        idx = nrng.integers(0, n, size=(h, w))
        rows = [pack(r, bits) for r in idx]
        exp = np.zeros((h, w, 4), dtype=np.uint32)
        exp[..., :3] = pal[idx]
        exp[..., 3] = 255
        cases.append((f"bmp-{bits}.bmp", bmp(w, h, bits, rows, pal=pal), argb(exp)))
        if bits == 8:
            cases.append(("bmp-8-core.bmp", bmp(w, h, 8, rows, pal=pal, hs=12), argb(exp)))
    for name, data, px in cases:
        open(path(name), "wb").write(data)
        with_shrinks("exact", name, px)
        if name in ("bmp-24.bmp", "bmp-8.bmp", "bmp-32-bitfields-v5.bmp", "bmp-4.bmp", "bmp-16-565.bmp"):
            open(path("seeds/" + name), "wb").write(data)
    rle = bytearray(cases[0][1])
    rle[30] = 1
    open(path("bmp-rle.bmp"), "wb").write(rle)
    add("err", "bmp-rle.bmp")
    open(path("bmp-truncated.bmp"), "wb").write(cases[0][1][:-500])
    add("err", "bmp-truncated.bmp")
    Image.fromarray(opaque[..., :3].astype(np.uint8)).save(path("sips-src.png"))
    try:
        run("sips", "-s", "format", "bmp", path("sips-src.png"), "--out", path("bmp-sips.bmp"))
        im = np.asarray(Image.open(path("bmp-sips.bmp")).convert("RGBA")).astype(np.uint32)
        with_shrinks("exact", "bmp-sips.bmp", argb(im))
    except Exception as e:
        print("sips bmp skipped:", e)


def lzw(indices, min_size):
    clear, eoi = 1 << min_size, (1 << min_size) + 1
    bits, n, out = 0, 0, bytearray()

    def emit(code, size):
        nonlocal bits, n
        bits |= code << n
        n += size
        while n >= 8:
            out.append(bits & 255)
            bits >>= 8
            n -= 8

    def reset():
        return {bytes([i]): i for i in range(clear)}, min_size + 1, clear + 2

    table, size, nxt = reset()
    emit(clear, size)
    w = b""
    for i in indices:
        wc = w + bytes([i])
        if wc in table:
            w = wc
            continue
        emit(table[w], size)
        if nxt < 4000:
            table[wc] = nxt
            nxt += 1
            if nxt > (1 << size) and size < 12:
                size += 1
        else:
            emit(clear, size)
            table, size, nxt = reset()
        w = bytes([i])
    if w:
        emit(table[w], size)
    emit(eoi, size)
    if n:
        out.append(bits & 255)
    return bytes(out)


def gif(w, h, pal, frame, left, top, interlace, trans=None, min_size=8):
    fh, fw = frame.shape
    order = list(range(0, fh, 8)) + list(range(4, fh, 8)) + list(range(2, fh, 4)) + list(range(1, fh, 2)) if interlace else list(range(fh))
    idx = [int(v) for r in order for v in frame[r]]
    data = lzw(idx, min_size)
    n = len(pal)
    gsz = max(1, (n - 1).bit_length()) - 1
    out = b"GIF89a" + struct.pack("<HHBBB", w, h, 0x80 | gsz, 0, 0)
    out += bytes(int(v) for c in pal for v in c) + bytes(3 * ((2 << gsz) - n))
    if trans is not None:
        out += b"\x21\xF9\x04\x01\x00\x00" + bytes([trans]) + b"\x00"
    out += b"\x21\xFE\x04test\x00"
    out += b"\x2C" + struct.pack("<HHHHB", left, top, fw, fh, 0x40 if interlace else 0) + bytes([min_size])
    for i in range(0, len(data), 255):
        blk = data[i : i + 255]
        out += bytes([len(blk)]) + blk
    return out + b"\x00\x3B"


def gen_gif():
    w, h = 61, 37
    pal = nrng.integers(0, 256, size=(256, 3))
    for interlace in (False, True):
        for left, top, fw, fh in [(0, 0, w, h), (5, 3, 40, 25), (50, 30, 20, 20)]:
            frame = nrng.integers(0, 256, size=(fh, fw))
            frame[: fh // 3, : fw // 3] = 7
            trans = 7
            data = gif(w, h, pal, frame, left, top, interlace, trans)
            rgba = np.zeros((h, w, 4), dtype=np.uint32)
            cw, chh = min(fw, w - left), min(fh, h - top)
            sub = frame[:chh, :cw]
            rgba[top : top + chh, left : left + cw, :3] = pal[sub]
            rgba[top : top + chh, left : left + cw, 3] = np.where(sub == trans, 0, 255)
            name = f"gif-{left}-{top}{'-i' if interlace else ''}.gif"
            open(path(name), "wb").write(data)
            with_shrinks("exact", name, argb(rgba))
            if left == 5:
                open(path("seeds/" + name), "wb").write(data)
    for small in (False, True):
        im = Image.fromarray(pattern(97, 53, 3, 8, 9).astype(np.uint8)).quantize(16 if small else 200)
        name = f"gif-pil-{'16' if small else '200'}.gif"
        im.save(path(name), interlace=not small, transparency=3)
        ref = np.asarray(Image.open(path(name)).convert("RGBA")).astype(np.uint32)
        with_shrinks("exact", name, argb(ref))


def ppm(name):
    with open(name, "rb") as f:
        d = f.read()
    parts = d.split(maxsplit=4)
    w, h = int(parts[1]), int(parts[2])
    raw = np.frombuffer(parts[4][: w * h * (3 if parts[0] == b"P6" else 1)], dtype=np.uint8)
    if parts[0] == b"P6":
        raw = raw.reshape(h, w, 3)
    else:
        raw = np.repeat(raw.reshape(h, w, 1), 3, axis=2)
    rgba = np.concatenate([raw, np.full((h, w, 1), 255, dtype=np.uint8)], axis=2)
    return argb(rgba)


def djpeg(name, scale=None):
    out = path(name + ".ppm")
    args = ["djpeg", "-dct", "int", "-outfile", out]
    if scale:
        args[1:1] = ["-scale", scale]
    run(*args, path(name))
    px = ppm(out)
    os.remove(out)
    return px


def exif_app1(orient):
    ifd = struct.pack(">H", 1) + struct.pack(">HHIHH", 0x0112, 3, 1, orient, 0) + struct.pack(">I", 0)
    tiff = b"MM\x00\x2A" + struct.pack(">I", 8) + ifd
    body = b"Exif\x00\x00" + tiff
    return b"\xFF\xE1" + struct.pack(">H", len(body) + 2) + body


def orient(px, o):
    return {
        1: lambda a: a,
        2: lambda a: a[:, ::-1],
        3: lambda a: a[::-1, ::-1],
        4: lambda a: a[::-1, :],
        5: lambda a: a.T,
        6: lambda a: np.rot90(a, -1),
        7: lambda a: a.T[::-1, ::-1],
        8: lambda a: np.rot90(a, 1),
    }[o](px)


class Bits:
    def __init__(self):
        self.acc, self.n, self.out = 0, 0, bytearray()

    def put(self, v, n):
        for i in range(n - 1, -1, -1):
            self.acc = (self.acc << 1) | ((v >> i) & 1)
            self.n += 1
            if self.n == 8:
                self.out.append(self.acc)
                if self.acc == 0xFF:
                    self.out.append(0)
                self.acc, self.n = 0, 0

    def done(self):
        while self.n:
            self.put(1, 1)
        return bytes(self.out)


def extreme_jpeg(w, h, samp, seed):
    r = random.Random(seed)
    nf = len(samp)
    hmax, vmax = max(a for a, _ in samp), max(b for _, b in samp)
    seg = lambda m, body: bytes([0xFF, m]) + struct.pack(">H", len(body) + 2) + body
    out = b"\xFF\xD8"
    out += seg(0xDB, bytes([0x00]) + bytes([255] * 64) + bytes([0x11]) + b"\xFF\xFF" * 64)
    counts = bytes([0, 0, 0, 0, 16] + [0] * 11)
    out += seg(0xC4, bytes([0x00]) + counts + bytes(range(16)))
    out += seg(0xC4, bytes([0x10]) + counts + bytes(range(16)))
    comps = b"".join(bytes([i + 1, (a << 4) | b, 0 if i == 0 else 1]) for i, (a, b) in enumerate(samp))
    out += seg(0xC0, bytes([8]) + struct.pack(">HH", h, w) + bytes([nf]) + comps)
    out += seg(0xDA, bytes([nf]) + b"".join(bytes([i + 1, 0x00]) for i in range(nf)) + bytes([0, 63, 0]))
    bw = Bits()
    mcus = (-(-w // (8 * hmax))) * (-(-h // (8 * vmax)))
    basis = lambda u, x: np.cos((2 * x + 1) * u * np.pi / 16)
    for m in range(mcus):
        for ci, (a, b) in enumerate(samp):
            for _ in range(a * b):
                mode = r.randrange(5)
                bw.put(15, 5)
                bw.put((1 << 15) - 1 if r.random() < 0.5 else 0, 15)
                if mode == 4:
                    bw.put(0, 5)
                    continue
                px, py = r.randrange(8), r.randrange(8)
                for k in range(1, 64):
                    z = [0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63][k]
                    u, v = z % 8, z // 8
                    pos = [True, r.random() < 0.5, (k % 2) == 0, basis(u, px) * basis(v, py) >= 0][mode]
                    size = 15 if ci else 4
                    bw.put(size, 5)
                    bw.put((1 << size) - 1 if pos else 0, size)
    return out + bw.done() + b"\xFF\xD9"


def source():
    if have("sips") and os.path.exists(PHOTO):
        run("sips", "-s", "format", "png", "--cropToHeightWidth", "4512", "6016", PHOTO, "--out", path("photo-big.png"))
        big = Image.open(path("photo-big.png")).convert("RGB")
        os.remove(path("photo-big.png"))
        return big
    print("no desktop photo: using a synthetic picture")
    r = np.random.default_rng(7)
    y, x = np.mgrid[0:1128, 0:1504] / 1128.0
    base = np.stack([128 + 90 * np.sin(5 * x + c) * np.cos(4 * y - 2 * c) for c in (0.0, 1.3, 2.6)], -1)
    noise = Image.fromarray(r.integers(0, 256, (1128, 1504, 3), dtype=np.uint8)).filter(ImageFilter.GaussianBlur(1.5))
    img = np.clip(base * 0.75 + np.asarray(noise) * 0.25, 0, 255).astype(np.uint8)
    img[400:700, 300:310] = 250
    img[200:210, 600:1200] = 10
    return Image.fromarray(img).resize((6016, 4512), Image.BICUBIC)


def jpeg_tests():
    if not (have("cjpeg") and have("djpeg")):
        print("cjpeg/djpeg missing: JPEG tests skipped")
        return
    big = source()
    big.resize((4000, 3000), Image.LANCZOS).save(path("photo12.ppm"))
    big.resize((1003, 677), Image.LANCZOS).save(path("photo.ppm"))
    big.resize((64, 48), Image.LANCZOS).save(path("photo-small.ppm"))
    big.resize((3840, 2160), Image.LANCZOS).save(path("photo4k.png"), compress_level=6)
    variants = [
        ("444", ["-sample", "1x1"]),
        ("422", ["-sample", "2x1"]),
        ("420", ["-sample", "2x2"]),
        ("440", ["-sample", "1x2"]),
        ("411", ["-sample", "4x1"]),
        ("410", ["-sample", "4x2"]),
        ("420-q100", ["-sample", "2x2", "-quality", "100"]),
        ("420-q5", ["-sample", "2x2", "-quality", "5"]),
        ("420-opt", ["-sample", "2x2", "-optimize"]),
        ("420-rst1", ["-sample", "2x2", "-restart", "1"]),
        ("420-rst7b", ["-sample", "2x2", "-restart", "7B"]),
        ("gray", ["-grayscale"]),
        ("gray-rst", ["-grayscale", "-restart", "3B"]),
        ("rgb", ["-rgb"]),
        ("prog-420", ["-sample", "2x2", "-progressive"]),
        ("prog-444", ["-sample", "1x1", "-progressive"]),
        ("prog-422", ["-sample", "2x1", "-progressive"]),
        ("prog-411", ["-sample", "4x1", "-progressive"]),
        ("prog-440", ["-sample", "1x2", "-progressive"]),
        ("prog-gray", ["-grayscale", "-progressive"]),
        ("prog-rgb", ["-rgb", "-progressive"]),
        ("prog-420-rst", ["-sample", "2x2", "-progressive", "-restart", "2B"]),
        ("prog-420-q100", ["-sample", "2x2", "-progressive", "-quality", "100"]),
    ]
    scans = path("seq.scans")
    open(scans, "w").write("0: 0 63 0 0;\n1: 0 63 0 0;\n2: 0 63 0 0;\n")
    variants.append(("seq-scans", ["-sample", "2x2", "-scans", scans]))
    deep = path("deep.scans")
    open(deep, "w").write("0,1,2: 0 0 0 2;\n0: 1 5 0 3;\n0: 6 63 0 3;\n1: 1 63 0 1;\n2: 1 63 0 1;\n0: 1 63 3 2;\n0: 1 63 2 1;\n0: 1 63 1 0;\n0,1,2: 0 0 2 1;\n0,1,2: 0 0 1 0;\n1: 1 63 1 0;\n2: 1 63 1 0;\n")
    variants.append(("prog-deep", ["-sample", "2x2", "-scans", deep]))
    for tag, args in variants:
        name = f"jpeg-{tag}.jpg"
        run("cjpeg", "-quality", "90", *args, "-outfile", path(name), path("photo.ppm"))
        full = djpeg(name)
        write_ref(name + ".argb", full)
        add("mae", name, 0, 0, name + ".argb", 0.6)
        for k, sc in ((1, "1/2"), (2, "1/4"), (3, "1/8")):
            ww, wh = want_for(1003, 677, k)
            ref = f"{name}.k{k}.argb"
            write_ref(ref, djpeg(name, sc))
            add("mae", name, ww, wh, ref, 2.5)
            ref = f"{name}.k{k}.box.argb"
            write_ref(ref, shrink(full, k))
            add("mae", name, ww, wh, ref, 2.5)
        if tag in ("420", "gray", "prog-420", "420-rst7b", "422", "prog-deep", "seq-scans", "rgb", "411"):
            run("cjpeg", "-quality", "75", *args, "-outfile", path("seeds/" + name), path("photo-small.ppm"))
    try:
        run("sips", "-s", "format", "bmp", path("jpeg-420.jpg"), "--out", path("jpeg-420.sips.bmp"))
        im = np.asarray(Image.open(path("jpeg-420.sips.bmp")).convert("RGBA")).astype(np.uint32)
        write_ref("jpeg-420.sips.argb", argb(im))
        add("mae", "jpeg-420.jpg", 0, 0, "jpeg-420.sips.argb", 1.5)
    except Exception as e:
        print("sips jpeg reference skipped:", e)
    run("cjpeg", "-quality", "90", "-arithmetic", "-outfile", path("jpeg-arith.jpg"), path("photo.ppm"))
    add("err", "jpeg-arith.jpg")
    base = open(path("jpeg-420.jpg"), "rb").read()
    full = djpeg("jpeg-420.jpg")
    for o in range(1, 9):
        name = f"jpeg-exif{o}.jpg"
        data = base[:2] + exif_app1(o) + base[2:]
        open(path(name), "wb").write(data)
        px = np.ascontiguousarray(orient(full, o))
        write_ref(name + ".argb", px)
        add("mae", name, 0, 0, name + ".argb", 0.6)
        h, w = px.shape
        ref = f"{name}.k2.argb"
        write_ref(ref, np.ascontiguousarray(orient(shrink(full, 2), o)))
        add("mae", name, -(-w // 4), -(-h // 4), ref, 1.0)
        if o in (6, 7):
            open(path("seeds/" + name), "wb").write(open(path("seeds/jpeg-420.jpg"), "rb").read()[:2] + exif_app1(o) + open(path("seeds/jpeg-420.jpg"), "rb").read()[2:])
    open(path("jpeg-truncated.jpg"), "wb").write(base[: len(base) * 2 // 3])
    add("ok", "jpeg-truncated.jpg")
    prog = open(path("jpeg-prog-420.jpg"), "rb").read()
    open(path("jpeg-prog-truncated.jpg"), "wb").write(prog[: len(prog) // 2])
    add("ok", "jpeg-prog-truncated.jpg")
    Image.open(path("photo.ppm")).convert("CMYK").save(path("jpeg-cmyk.jpg"), quality=90)
    add("ok", "jpeg-cmyk.jpg")
    Image.open(path("photo.ppm")).save(path("jpeg-pil-420.jpg"), quality=85, subsampling=2)
    full = djpeg("jpeg-pil-420.jpg")
    write_ref("jpeg-pil-420.jpg.argb", full)
    add("mae", "jpeg-pil-420.jpg", 0, 0, "jpeg-pil-420.jpg.argb", 0.6)
    noise = np.asarray(Image.open(path("photo.ppm"))).copy()
    r = np.random.default_rng(5)
    noise[::2, ::3] = r.integers(0, 256, size=noise[::2, ::3].shape)
    noise[200:260] = np.where(r.random((60, 1003, 1)) < 0.5, 0, 255)
    Image.fromarray(noise).save(path("noise.ppm"))
    for tag, args in (("420-q100", ["-sample", "2x2", "-quality", "100"]), ("444-q100-prog", ["-sample", "1x1", "-quality", "100", "-progressive"]), ("422-q30", ["-sample", "2x1", "-quality", "30"])):
        name = f"jpeg-noise-{tag}.jpg"
        run("cjpeg", *args, "-outfile", path(name), path("noise.ppm"))
        full = djpeg(name)
        write_ref(name + ".argb", full)
        add("mae", name, 0, 0, name + ".argb", 0.6)
        for k, sc in ((1, "1/2"), (2, "1/4"), (3, "1/8")):
            ww, wh = want_for(1003, 677, k)
            write_ref(f"{name}.k{k}.argb", djpeg(name, sc))
            add("mae", name, ww, wh, f"{name}.k{k}.argb", 1.0 if "444" in tag else 4.0)
            if "444" in tag:
                write_ref(f"{name}.k{k}.box.argb", shrink(full, k))
                add("mae", name, ww, wh, f"{name}.k{k}.box.argb", 1.0)
    os.remove(path("noise.ppm"))
    for tag, samp in (("gray", [(1, 1)]), ("444", [(1, 1)] * 3), ("422", [(2, 1), (1, 1), (1, 1)]), ("420", [(2, 2), (1, 1), (1, 1)]), ("411", [(4, 1), (1, 1), (1, 1)]), ("cmyk", [(1, 1)] * 4)):
        name = f"jpeg-extreme-{tag}.jpg"
        open(path(name), "wb").write(extreme_jpeg(64, 48, samp, len(tag)))
        for k in range(4):
            add("ok", name, *want_for(64, 48, k))
    open(path("seeds/jpeg-extreme-420.jpg"), "wb").write(extreme_jpeg(32, 16, [(2, 2), (1, 1), (1, 1)], 3))
    for odd in [(1, 1), (7, 3), (17, 9), (33, 17)]:
        Image.open(path("photo-small.ppm")).resize(odd).save(path("odd.ppm"))
        for tag, args in (("420", ["-sample", "2x2"]), ("prog-422", ["-sample", "2x1", "-progressive"]), ("411", ["-sample", "4x1"])):
            name = f"jpeg-{odd[0]}x{odd[1]}-{tag}.jpg"
            run("cjpeg", "-quality", "90", *args, "-outfile", path(name), path("odd.ppm"))
            write_ref(name + ".argb", djpeg(name))
            add("mae", name, 0, 0, name + ".argb", 1.0)
    os.remove(path("odd.ppm"))
    run("cjpeg", "-quality", "90", "-sample", "2x2", "-outfile", path("photo12.jpg"), path("photo12.ppm"))
    run("cjpeg", "-quality", "90", "-sample", "2x2", "-progressive", "-outfile", path("photo12-prog.jpg"), path("photo12.ppm"))
    full = djpeg("photo12.jpg")
    write_ref("photo12.jpg.argb", full)
    add("mae", "photo12.jpg", 0, 0, "photo12.jpg.argb", 0.6)
    write_ref("photo12.jpg.k1.argb", djpeg("photo12.jpg", "1/2"))
    add("mae", "photo12.jpg", 1920, 1080, "photo12.jpg.k1.argb", 1.0)
    write_ref("photo12.jpg.k2.argb", djpeg("photo12.jpg", "1/4"))
    add("mae", "photo12.jpg", 1000, 750, "photo12.jpg.k2.argb", 1.0)
    write_ref("photo12-prog.jpg.k2.argb", djpeg("photo12-prog.jpg", "1/4"))
    add("mae", "photo12-prog.jpg", 1000, 750, "photo12-prog.jpg.k2.argb", 1.0)
    os.remove(path("photo12.ppm"))
    im = np.asarray(Image.open(path("photo4k.png")).convert("RGBA")).astype(np.uint32)
    write_ref("photo4k.png.argb", argb(im))
    add("exact", "photo4k.png", 0, 0, "photo4k.png.argb")
    write_ref("photo4k.png.k1.argb", shrink(argb(im), 1))
    add("exact", "photo4k.png", 1920, 1080, "photo4k.png.k1.argb")
    timing.extend(
        [
            "photo12.jpg 0 0 5",
            "photo12.jpg 1920 1080 5 fill 1920 1080",
            "photo12.jpg 1000 750 5",
            "photo12.jpg 500 375 5",
            "photo12.jpg 128 128 5 fit 128 128",
            "photo12-prog.jpg 0 0 3",
            "photo12-prog.jpg 1000 750 3",
            "photo4k.png 0 0 5",
            "photo4k.png 1920 1080 5 fill 1920 1080",
        ]
    )


def main():
    if os.path.isdir(OUT):
        shutil.rmtree(OUT)
    os.makedirs(path("seeds"))
    gen_png()
    gen_bmp()
    gen_gif()
    jpeg_tests()
    open(path("manifest.txt"), "w").write("\n".join(manifest) + "\n")
    open(path("timing.txt"), "w").write("\n".join(timing) + "\n")
    print(f"{len(manifest)} checks, {len(os.listdir(path('seeds')))} fuzz seeds in {OUT}")


main()
