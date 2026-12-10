#!/usr/bin/env python3
"""Rasterise src/desktop/brand.rs to PNG previews with the nonzero fill rule.

Usage: python3 -I scripts/brand-preview.py
Writes brand-preview/{mark,mark-dark,mark-mono,logo,logo-dark}.png, 512 px wide.
Standard library only.
"""

import math
import os
import re
import struct
import sys
import zlib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BRAND_RS = os.path.join(ROOT, "src", "desktop", "brand.rs")
OUT_DIR = os.path.join(ROOT, "brand-preview")
WIDTH = 512
SS = 4


def die(msg):
    sys.stderr.write("brand-preview: %s\n" % msg)
    sys.exit(1)


POINT = re.compile(r"\(([-\d.]+), ([-\d.]+)\)")


def parse_art(txt):
    arts = {}
    for m in re.finditer(r"pub const (\w+): Art = Art \{(.*?)\n\};", txt, re.S):
        name, body = m.group(1), m.group(2)
        width = float(re.search(r"width: ([-\d.]+),", body).group(1))
        height = float(re.search(r"height: ([-\d.]+),", body).group(1))
        shapes = []
        for sm in re.finditer(r"Shape \{(.*?)\n        \},", body, re.S):
            chunk = sm.group(1)
            paint_src = re.search(r"paint: (.*?),\n", chunk).group(1)
            contours = []
            for cm in re.finditer(r"\[(.*?)\],", chunk, re.S):
                pts = [(float(a), float(b)) for a, b in POINT.findall(cm.group(1))]
                if pts:
                    contours.append(pts)
            shapes.append((paint_src, contours))
        arts[name] = (width, height, shapes)
    return arts


def parse_paint(src):
    src = src.strip()
    m = re.fullmatch(r"Paint::Solid\(0x([0-9A-Fa-f]+)\)", src)
    if m:
        return ("solid", int(m.group(1), 16))
    if src == "Paint::Current":
        return ("current", None)
    m = re.fullmatch(
        r"Paint::Linear \{ from: \(([-\d.]+), ([-\d.]+)\), to: \(([-\d.]+), ([-\d.]+)\), stops: &\[(.*)\] \}",
        src, re.S)
    if not m:
        die("cannot parse paint %r" % src)
    frm = (float(m.group(1)), float(m.group(2)))
    to = (float(m.group(3)), float(m.group(4)))
    stops = [(float(a), int(b, 16)) for a, b in re.findall(r"\(([-\d.]+), (0x[0-9A-Fa-f]+)\)", m.group(5))]
    return ("linear", (frm, to, stops))


def grad_color(stops, t):
    if t <= stops[0][0]:
        return stops[0][1]
    if t >= stops[-1][0]:
        return stops[-1][1]
    for i in range(len(stops) - 1):
        o0, c0 = stops[i]
        o1, c1 = stops[i + 1]
        if o0 <= t <= o1:
            f = 0.0 if o1 == o0 else (t - o0) / (o1 - o0)
            r0, g0, b0 = (c0 >> 16) & 255, (c0 >> 8) & 255, c0 & 255
            r1, g1, b1 = (c1 >> 16) & 255, (c1 >> 8) & 255, c1 & 255
            return (0xFF000000
                    | (int(round(r0 + (r1 - r0) * f)) << 16)
                    | (int(round(g0 + (g1 - g0) * f)) << 8)
                    | int(round(b0 + (b1 - b0) * f)))
    return stops[-1][1]


def rasterise(shapes, cur_color, width, height, img_w, img_h):
    scale = img_w / width
    cov = [[0.0] * img_w for _ in range(img_h)]
    col = [[None] * img_w for _ in range(img_h)]
    for paint_src, contours in shapes:
        kind, val = parse_paint(paint_src)
        if kind == "current":
            color = cur_color
        elif kind == "solid":
            color = val
        else:
            color = None
            frm, to, stops = val
            dx, dy = to[0] - frm[0], to[1] - frm[1]
            ln2 = dx * dx + dy * dy
        edges = []
        for contour in contours:
            n = len(contour)
            for i in range(n):
                x1, y1 = contour[i]
                x2, y2 = contour[(i + 1) % n]
                if y1 != y2:
                    edges.append((x1, y1, x2, y2))
        if not edges:
            continue
        for sy_i in range(img_h * SS):
            sy = (sy_i + 0.5) / SS / scale
            xs = []
            for x1, y1, x2, y2 in edges:
                lo, hi = (y1, y2) if y1 < y2 else (y2, y1)
                if lo <= sy < hi:
                    x = x1 + (sy - y1) * (x2 - x1) / (y2 - y1)
                    xs.append((x, 1 if y2 > y1 else -1))
            if not xs:
                continue
            xs.sort()
            wind = 0
            prev_x = None
            for x, d in xs:
                if wind != 0 and prev_x is not None and x > prev_x:
                    px0 = max(0, int(math.floor(prev_x * scale)))
                    px1 = min(img_w - 1, int(math.ceil(x * scale)) - 1)
                    py = sy_i // SS
                    for px in range(px0, px1 + 1):
                        cov[py][px] += 1.0
                        if color is None:
                            cx = (px + 0.5) / scale
                            cy = (py + 0.5) / scale
                            t = 0.0 if ln2 == 0 else max(0.0, min(1.0, ((cx - frm[0]) * dx + (cy - frm[1]) * dy) / ln2))
                            col[py][px] = grad_color(stops, t)
                        else:
                            col[py][px] = color
                wind += d
                prev_x = x
    return cov, col


def render(name, arts, cur_color, bg):
    width, height, shapes = arts[name]
    img_w = WIDTH
    img_h = max(1, int(round(height * img_w / width)))
    cov, col = rasterise(shapes, cur_color, width, height, img_w, img_h)
    rows = []
    bgr, bgg, bgb = (bg >> 16) & 255, (bg >> 8) & 255, bg & 255
    for y in range(img_h):
        row = bytearray()
        for x in range(img_w):
            a = min(1.0, cov[y][x] / SS)
            r, g, b = bgr, bgg, bgb
            if a > 0 and col[y][x] is not None:
                c = col[y][x]
                cr, cg, cb = (c >> 16) & 255, (c >> 8) & 255, c & 255
                r = int(round(cr * a + r * (1 - a)))
                g = int(round(cg * a + g * (1 - a)))
                b = int(round(cb * a + b * (1 - a)))
            row += bytes((r, g, b))
        rows.append(bytes(row))
    return img_w, img_h, rows



def write_png(path, w, h, rows):
    raw = b"".join(b"\x00" + r for r in rows)

    def chunk(typ, data):
        c = struct.pack(">I", len(data)) + typ + data
        return c + struct.pack(">I", zlib.crc32(typ + data) & 0xFFFFFFFF)

    png = (b"\x89PNG\r\n\x1a\n"
           + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
           + chunk(b"IDAT", zlib.compress(raw, 9))
           + chunk(b"IEND", b""))
    with open(path, "wb") as f:
        f.write(png)


def main():
    if not os.path.exists(BRAND_RS):
        die("missing %s" % BRAND_RS)
    txt = open(BRAND_RS).read()
    arts = parse_art(txt)
    os.makedirs(OUT_DIR, exist_ok=True)
    jobs = [
        ("MARK", 0xFFFFFFFF, 0xFFFFFF),
        ("MARK_DARK", 0xFFFFFFFF, 0x120A22),
        ("MARK_MONO", 0xFF000000, 0xFFFFFF),
        ("LOGO", 0xFFFFFFFF, 0xFFFFFF),
        ("LOGO_DARK", 0xFFFFFFFF, 0x120A22),
    ]
    for name, cur_color, bg in jobs:
        if name not in arts:
            die("missing const %s" % name)
        w, h, rows = render(name, arts, cur_color, bg)
        out = os.path.join(OUT_DIR, name.lower().replace("_", "-") + ".png")
        write_png(out, w, h, rows)
        print("%s -> %s (%dx%d)" % (name, out, w, h))


if __name__ == "__main__":
    main()
