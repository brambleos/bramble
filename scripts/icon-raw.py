import struct
import sys
import zlib


def png_rgba(data):
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        sys.exit("not a PNG")
    at, idat, head = 8, b"", None
    while at < len(data):
        n, kind = struct.unpack(">I4s", data[at:at + 8])
        body = data[at + 8:at + 8 + n]
        if kind == b"IHDR":
            head = struct.unpack(">IIBBBBB", body)
        elif kind == b"IDAT":
            idat += body
        at += 12 + n
    w, h, depth, color, _, _, interlace = head
    if depth != 8 or color != 6 or interlace != 0:
        sys.exit("only 8-bit RGBA PNGs without interlacing are supported")
    raw, stride, out, prev = zlib.decompress(idat), w * 4, bytearray(), bytearray(w * 4)
    for y in range(h):
        f = raw[y * (stride + 1)]
        line = bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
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
        out += line
        prev = line
    return w, h, out


def div255(x):
    return (x + 1 + (x >> 8)) >> 8


def premul(r, g, b, a):
    if a == 255:
        return 0xFF000000 | r << 16 | g << 8 | b
    if a == 0:
        return 0
    return a << 24 | div255(r * a) << 16 | div255(g * a) << 8 | div255(b * a)


def pack(px):
    out, i = bytearray(), 0
    while i < len(px):
        j = i
        while j + 1 < len(px) and px[j + 1] == px[i] and j - i < 0x7FFE:
            j += 1
        if j > i:
            out += struct.pack("<HI", 0x8000 | (j - i + 1), px[i])
            i = j + 1
            continue
        j = i
        while j < len(px) and j - i < 0x7FFF and not (j + 1 < len(px) and px[j + 1] == px[j]):
            j += 1
        out += struct.pack("<H", j - i) + struct.pack(f"<{j - i}I", *px[i:j])
        i = j
    return out


src, dst = sys.argv[1], sys.argv[2]
w, h, rgba = png_rgba(open(src, "rb").read())
px = [premul(*rgba[k:k + 4]) for k in range(0, len(rgba), 4)]
open(dst, "wb").write(b"BRI1" + struct.pack("<II", w, h) + pack(px))
