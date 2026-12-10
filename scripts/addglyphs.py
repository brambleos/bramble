#!/usr/bin/env python3
import struct
import sys

LOWER_ACUTE = {"ć": "c", "ń": "n", "ś": "s", "ź": "z"}
UPPER_ACUTE = {"Ć": "C", "Ń": "N", "Ś": "S", "Ź": "Z"}
OGONEK = {"ą": "a", "ę": "e", "Ą": "A", "Ę": "E"}
DOT = {"ż": "z", "Ż": "Z"}
STROKE = {"ł": "l", "Ł": "L"}
DROPPED = {b"hdmx", b"LTSH", b"VDMX", b"DSIG", b"kern", b"GPOS", b"GSUB", b"GDEF"}


def u16(d, o):
    return struct.unpack(">H", d[o:o + 2])[0]


def i16(d, o):
    return struct.unpack(">h", d[o:o + 2])[0]


def u32(d, o):
    return struct.unpack(">I", d[o:o + 4])[0]


def checksum(data):
    data = data + b"\0" * (-len(data) % 4)
    return sum(struct.unpack(">%dI" % (len(data) // 4), data)) & 0xFFFFFFFF


def f2(v):
    return struct.pack(">h", int(round(v * 16384)))


class Font:
    def __init__(self, data):
        self.tables = {}
        n = u16(data, 4)
        for i in range(n):
            r = 12 + 16 * i
            tag = data[r:r + 4]
            off, length = u32(data, r + 8), u32(data, r + 12)
            self.tables[tag] = bytearray(data[off:off + length])
        head, maxp, hhea = self.tables[b"head"], self.tables[b"maxp"], self.tables[b"hhea"]
        self.units = u16(head, 18)
        self.num = u16(maxp, 4)
        long_loca = i16(head, 50) != 0
        loca = self.tables[b"loca"]
        offs = [u32(loca, 4 * i) if long_loca else u16(loca, 2 * i) * 2 for i in range(self.num + 1)]
        glyf = self.tables[b"glyf"]
        self.glyphs = [bytes(glyf[offs[i]:offs[i + 1]]) for i in range(self.num)]
        hm = u16(hhea, 34)
        hmtx = self.tables[b"hmtx"]
        self.metrics = []
        for i in range(self.num):
            if i < hm:
                self.metrics.append((u16(hmtx, 4 * i), i16(hmtx, 4 * i + 2)))
            else:
                self.metrics.append((self.metrics[hm - 1][0], i16(hmtx, 4 * hm + 2 * (i - hm))))
        self.cmap = self.read_cmap()

    def read_cmap(self):
        d = bytes(self.tables[b"cmap"])
        out = {}
        for i in range(u16(d, 2)):
            rec = 4 + 8 * i
            off = u32(d, rec + 4)
            fmt = u16(d, off)
            if fmt == 4:
                seg = u16(d, off + 6) // 2
                ends = off + 14
                starts = ends + 2 * seg + 2
                deltas = starts + 2 * seg
                ranges = deltas + 2 * seg
                for k in range(seg):
                    s, e, dl, ro = u16(d, starts + 2 * k), u16(d, ends + 2 * k), u16(d, deltas + 2 * k), u16(d, ranges + 2 * k)
                    for c in range(s, e + 1):
                        if c == 0xFFFF:
                            continue
                        if ro == 0:
                            g = (c + dl) & 0xFFFF
                        else:
                            g = u16(d, ranges + 2 * k + ro + 2 * (c - s))
                            g = (g + dl) & 0xFFFF if g else 0
                        if g:
                            out.setdefault(c, g)
            elif fmt == 12:
                for k in range(u32(d, off + 12)):
                    s, e, g = struct.unpack(">III", d[off + 16 + 12 * k:off + 28 + 12 * k])
                    for c in range(s, e + 1):
                        out.setdefault(c, g + c - s)
        return out

    def gid(self, ch):
        g = self.cmap.get(ord(ch))
        if g is None:
            raise KeyError(f"no glyph for {ch!r}")
        return g

    def bbox(self, g):
        d = self.glyphs[g]
        if len(d) < 10:
            return (0, 0, 0, 0)
        return (i16(d, 2), i16(d, 4), i16(d, 6), i16(d, 8))

    def box(self, ch):
        return self.bbox(self.gid(ch))

    def advance(self, ch):
        return self.metrics[self.gid(ch)][0]

    def add(self, data, advance, ch=None):
        g = len(self.glyphs)
        self.glyphs.append(data)
        lsb = i16(data, 2) if len(data) >= 10 else 0
        self.metrics.append((advance, lsb))
        if ch is not None:
            self.cmap[ord(ch)] = g
        return g

    def composite(self, parts, advance, ch):
        boxes = []
        body = b""
        for i, (g, dx, dy, m) in enumerate(parts):
            flags = 0x0001 | 0x0002
            if i == 0:
                flags |= 0x0200
            if i < len(parts) - 1:
                flags |= 0x0020
            a, b, c, e = m
            if (a, b, c, e) != (1, 0, 0, 1):
                flags |= 0x0080
            body += struct.pack(">HHhh", flags, g, int(round(dx)), int(round(dy)))
            if flags & 0x0080:
                body += f2(a) + f2(b) + f2(c) + f2(e)
            x0, y0, x1, y1 = self.bbox(g)
            pts = [(a * x + c * y + dx, b * x + e * y + dy) for x in (x0, x1) for y in (y0, y1)]
            boxes.append((min(p[0] for p in pts), min(p[1] for p in pts), max(p[0] for p in pts), max(p[1] for p in pts)))
        bb = (min(b[0] for b in boxes), min(b[1] for b in boxes), max(b[2] for b in boxes), max(b[3] for b in boxes))
        head = struct.pack(">hhhhh", -1, *(int(round(v)) for v in bb))
        return self.add(head + body, advance, ch)

    def outline(self, g, m=(1, 0, 0, 1, 0, 0), depth=0):
        d = self.glyphs[g]
        if len(d) < 10 or depth > 6:
            return []
        n = i16(d, 0)
        a, b, c, e, tx, ty = m
        if n >= 0:
            ends = [u16(d, 10 + 2 * k) for k in range(n)]
            total = ends[-1] + 1 if ends else 0
            p = 10 + 2 * n
            p += 2 + u16(d, p)
            flags = []
            while len(flags) < total:
                fl = d[p]
                p += 1
                flags.append(fl)
                if fl & 8:
                    rep = d[p]
                    p += 1
                    flags.extend([fl] * rep)
            flags = flags[:total]
            coords = []
            for short, same in ((2, 16), (4, 32)):
                v, vals = 0, []
                for fl in flags:
                    if fl & short:
                        dv = d[p]
                        p += 1
                        v += dv if fl & same else -dv
                    elif not fl & same:
                        v += i16(d, p)
                        p += 2
                    vals.append(v)
                coords.append(vals)
            out, first = [], 0
            for end in ends:
                out.append([(a * coords[0][k] + c * coords[1][k] + tx, b * coords[0][k] + e * coords[1][k] + ty, bool(flags[k] & 1)) for k in range(first, end + 1)])
                first = end + 1
            return out
        out, p = [], 10
        while True:
            fl, gg = u16(d, p), u16(d, p + 2)
            p += 4
            if fl & 1:
                dx, dy = i16(d, p), i16(d, p + 2)
                p += 4
            else:
                dx, dy = struct.unpack(">bb", d[p:p + 2])
                p += 2
            la, lb, lc, le = 1, 0, 0, 1
            if fl & 8:
                la = le = i16(d, p) / 16384
                p += 2
            elif fl & 0x40:
                la, le = i16(d, p) / 16384, i16(d, p + 2) / 16384
                p += 4
            elif fl & 0x80:
                la, lb, lc, le = (i16(d, p + 2 * k) / 16384 for k in range(4))
                p += 8
            if not fl & 2:
                dx = dy = 0
            mm = (a * la + c * lb, b * la + e * lb, a * lc + c * le, b * lc + e * le, a * dx + c * dy + tx, b * dx + e * dy + ty)
            out += self.outline(gg, mm, depth + 1)
            if not fl & 0x20:
                break
        return out

    def simple(self, contours, advance=0):
        contours = [[p if len(p) == 3 else (p[0], p[1], True) for p in c] for c in contours]
        pts = [p for c in contours for p in c]
        xs = [int(round(p[0])) for p in pts]
        ys = [int(round(p[1])) for p in pts]
        head = struct.pack(">hhhhh", len(contours), min(xs), min(ys), max(xs), max(ys))
        ends, n = [], 0
        for c in contours:
            n += len(c)
            ends.append(n - 1)
        body = b"".join(struct.pack(">H", e) for e in ends) + struct.pack(">H", 0)
        body += bytes([0x01 if p[2] else 0x00 for p in pts])
        px = py = 0
        for x in xs:
            body += struct.pack(">h", x - px)
            px = x
        for y in ys:
            body += struct.pack(">h", y - py)
            py = y
        return self.add(head + body, advance)

    def build_cmap(self):
        codes = sorted(c for c in self.cmap if c < 0xFFFF)
        segs = []
        for c in codes:
            g = self.cmap[c]
            if segs and segs[-1][1] == c - 1 and (segs[-1][2] + (c - segs[-1][0])) == g:
                segs[-1][1] = c
            else:
                segs.append([c, c, g])
        segs.append([0xFFFF, 0xFFFF, 1])
        n = len(segs)
        search = 1
        sel = 0
        while search * 2 <= n:
            search *= 2
            sel += 1
        ends = b"".join(struct.pack(">H", s[1]) for s in segs)
        starts = b"".join(struct.pack(">H", s[0]) for s in segs)
        deltas = b"".join(struct.pack(">H", (s[2] - s[0]) & 0xFFFF) for s in segs)
        ranges = b"\0\0" * n
        body = ends + b"\0\0" + starts + deltas + ranges
        sub = struct.pack(">HHHHHHH", 4, 14 + len(body), 0, 2 * n, 2 * search, sel, 2 * n - 2 * search) + body
        header = struct.pack(">HH", 0, 2) + struct.pack(">HHI", 0, 3, 20) + struct.pack(">HHI", 3, 1, 20)
        return header + sub

    def save(self, path):
        t = self.tables
        num = len(self.glyphs)
        glyf = b""
        loca = b""
        for g in self.glyphs:
            loca += struct.pack(">I", len(glyf))
            glyf += g + b"\0" * (-len(g) % 4)
        loca += struct.pack(">I", len(glyf))
        t[b"glyf"] = bytearray(glyf)
        t[b"loca"] = bytearray(loca)
        struct.pack_into(">h", t[b"head"], 50, 1)
        struct.pack_into(">I", t[b"head"], 8, 0)
        t[b"hmtx"] = bytearray(b"".join(struct.pack(">Hh", a, l) for a, l in self.metrics))
        hhea = t[b"hhea"]
        struct.pack_into(">H", hhea, 34, num)
        struct.pack_into(">H", hhea, 10, max(a for a, _ in self.metrics))
        maxp = t[b"maxp"]
        struct.pack_into(">H", maxp, 4, num)
        if len(maxp) >= 32:
            struct.pack_into(">H", maxp, 28, max(u16(maxp, 28), 3))
            struct.pack_into(">H", maxp, 30, max(u16(maxp, 30), u16(maxp, 30) + 1, 2))
        t[b"cmap"] = bytearray(self.build_cmap())
        if b"post" in t:
            post = t[b"post"]
            t[b"post"] = bytearray(struct.pack(">I", 0x00030000) + bytes(post[4:32]))
        for tag in list(t):
            if tag in DROPPED:
                del t[tag]
        tags = sorted(t)
        n = len(tags)
        search = 1
        sel = 0
        while search * 2 <= n:
            search *= 2
            sel += 1
        out = struct.pack(">IHHHH", 0x00010000, n, 16 * search, sel, 16 * n - 16 * search)
        offset = 12 + 16 * n
        directory = b""
        blobs = b""
        head_at = 0
        for tag in tags:
            data = bytes(t[tag])
            if tag == b"head":
                head_at = offset
            directory += tag + struct.pack(">III", checksum(data), offset, len(data))
            padded = data + b"\0" * (-len(data) % 4)
            blobs += padded
            offset += len(padded)
        font = bytearray(out + directory + blobs)
        struct.pack_into(">I", font, head_at + 8, (0xB1B0AFBA - checksum(bytes(font))) & 0xFFFFFFFF)
        open(path, "wb").write(bytes(font))


def centre(box):
    return (box[0] + box[2]) / 2


def line_meet(p, d, q, e):
    den = d[0] * e[1] - d[1] * e[0]
    t = ((q[0] - p[0]) * e[1] - (q[1] - p[1]) * e[0]) / den
    return (p[0] + d[0] * t, p[1] + d[1] * t)


def add_tick(f):
    adv = f.advance("n")
    bar = f.box("|")
    t = max(40, (bar[2] - bar[0]) * 0.95)
    cap = f.box("H")[3]
    x0, x1 = adv * 0.04 + t / 2, adv * 0.97 - t / 2
    p1, p2, p3 = (x0, cap * 0.5), (x0 + (x1 - x0) * 0.38, cap * -0.02), (x1, cap * 1.0)

    def unit(a, b):
        dx, dy = b[0] - a[0], b[1] - a[1]
        n = (dx * dx + dy * dy) ** 0.5
        return (dx / n, dy / n)

    d1, d2 = unit(p1, p2), unit(p2, p3)
    n1, n2 = (-d1[1] * t / 2, d1[0] * t / 2), (-d2[1] * t / 2, d2[0] * t / 2)

    def off(p, n, k):
        return (p[0] + n[0] * k, p[1] + n[1] * k)

    notch = line_meet(off(p1, n1, 1), d1, off(p2, n2, 1), d2)
    bottom = line_meet(off(p1, n1, -1), d1, off(p2, n2, -1), d2)
    pts = [off(p1, n1, 1), notch, off(p3, n2, 1), off(p3, n2, -1), bottom, off(p1, n1, -1)]
    lift = -min(y for _, y in pts)
    g = f.simple([[(x, y + lift) for x, y in pts]], adv)
    f.cmap[0x2713] = g


def patch(path, out):
    f = Font(open(path, "rb").read())
    changed = []
    if 0x2713 not in f.cmap:
        add_tick(f)
        changed.append("\u2713")
    if all(ord(c) in f.cmap for c in "ąćęłńśźżĄĆĘŁŃŚŹŻ€"):
        if changed:
            f.save(out)
            print(f"{path}: added {''.join(changed)} -> {out}")
        else:
            print(f"{path}: already has the Polish letters, the euro sign and the tick")
        return
    acute = f.gid("´")
    ab = f.bbox(acute)
    lower_dy = f.box("é")[3] - ab[3]
    upper_dy = f.box("É")[3] - ab[3]
    for table, dy in ((LOWER_ACUTE, lower_dy), (UPPER_ACUTE, upper_dy)):
        for ch, base in table.items():
            bb = f.box(base)
            dx = centre(bb) - centre(ab)
            if base in "nN":
                dx += (bb[2] - bb[0]) * 0.06
            f.composite([(f.gid(base), 0, 0, (1, 0, 0, 1)), (acute, dx, dy, (1, 0, 0, 1))], f.advance(base), ch)
    dot = f.gid(".")
    db = f.bbox(dot)
    dot_scale = min(1.0, (ab[3] - ab[1]) * 0.9 / max(1, db[3] - db[1]))
    for ch, base in DOT.items():
        bb = f.box(base)
        dy = (lower_dy if ch.islower() else upper_dy) + ab[1] - db[1] * dot_scale
        dx = centre(bb) - centre(db) * dot_scale
        f.composite([(f.gid(base), 0, 0, (1, 0, 0, 1)), (dot, dx, dy, (dot_scale, 0, 0, dot_scale))], f.advance(base), ch)
    ced_g = f.gid("¸")
    cb = f.bbox(ced_g)
    ced = f.simple([[(-x, y, on) for (x, y, on) in reversed(c)] for c in f.outline(ced_g)])
    for ch, base in OGONEK.items():
        bb = f.box(base)
        w = bb[2] - bb[0]
        right = bb[2] - (w * 0.03 if base in "aA" else w * 0.2 if base == "e" else w * 0.06)
        dx = right + cb[0]
        dy = -cb[3] + (bb[3] - bb[1]) * 0.09
        f.composite([(f.gid(base), 0, 0, (1, 0, 0, 1)), (ced, dx, dy, (1, 0, 0, 1))], f.advance(base), ch)
    bar = f.box("|")
    stem = max(20, bar[2] - bar[0])
    x_height = f.box("x")[3]
    cap = f.box("H")[3]
    ib = f.box("I")
    for ch, base in STROKE.items():
        bb = f.box(base)
        if ch == "ł":
            cx = centre(bb) if not (bb[2] - bb[0]) > stem * 2.5 else centre(f.box("i"))
            cy = x_height * 0.58
            half = max(stem * 1.9, (f.advance("n")) * 0.26)
        else:
            cx = bb[0] + (ib[2] - ib[0]) / 2
            cy = cap * 0.46
            half = max(stem * 1.9, (f.advance("n")) * 0.28)
        thick = stem * 0.8
        slope = 0.45
        pts = [
            (cx - half, cy - half * slope - thick / 2),
            (cx - half, cy - half * slope + thick / 2),
            (cx + half, cy + half * slope + thick / 2),
            (cx + half, cy + half * slope - thick / 2),
        ]
        g = f.simple([pts])
        f.composite([(f.gid(base), 0, 0, (1, 0, 0, 1)), (g, 0, 0, (1, 0, 0, 1))], f.advance(base), ch)
    cbox = f.box("C")
    cw = cbox[2] - cbox[0]
    hy = f.box("-")
    thick = max(20, hy[3] - hy[1])
    squeeze = 0.84
    shift = cbox[2] - cbox[2] * squeeze
    left = cbox[0] * squeeze + shift - cw * 0.12
    bar_right = cbox[0] * squeeze + shift + cw * squeeze * 0.62
    bars = []
    for y in (cap * 0.37, cap * 0.57):
        bars.append([(left, y - thick / 2), (left, y + thick / 2), (bar_right, y + thick / 2), (bar_right, y - thick / 2)])
    g = f.simple(bars)
    f.composite([(f.gid("C"), shift, 0, (squeeze, 0, 0, 1)), (g, 0, 0, (1, 0, 0, 1))], f.advance("C"), "€")
    f.save(out)
    print(f"{path}: added ąćęłńśźżĄĆĘŁŃŚŹŻ€{''.join(changed)} -> {out}")


if __name__ == "__main__":
    for p in sys.argv[1:]:
        patch(p, p)
