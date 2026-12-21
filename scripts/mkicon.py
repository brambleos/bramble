#!/usr/bin/env python3
"""Draw the SDK apps' icons as plain PNGs (full-bleed 256x256, no shadow:
Bramble rounds the corners and adds the shadow itself)."""
import math
import struct
import sys
import zlib

SIZE = 256
OUTPUT = "icon.png"


def lerp(a, b, t):
    return tuple(round(x + (y - x) * t) for x, y in zip(a, b))


def rounded_rect(px, x0, y0, x1, y1, r, top, bottom, angle=90.0):
    """Fill a rounded rectangle with a linear gradient at `angle` degrees."""
    x0, y0, x1, y1 = int(round(x0)), int(round(y0)), int(round(x1)), int(round(y1))
    r = min(r, (x1 - x0) // 2, (y1 - y0) // 2)
    rad = math.radians(angle)
    dx, dy = math.cos(rad), math.sin(rad)
    span = abs(x1 - x0) * abs(dx) + abs(y1 - y0) * abs(dy)
    for y in range(max(0, y0), min(SIZE, y1)):
        for x in range(max(0, x0), min(SIZE, x1)):
            if r > 0:
                cx = min(max(x + 0.5, x0 + r), x1 - r)
                cy = min(max(y + 0.5, y0 + r), y1 - r)
                d = math.hypot(x + 0.5 - cx, y + 0.5 - cy)
                cov = min(max(r - d + 0.5, 0.0), 1.0)
            else:
                cov = 1.0
            if cov <= 0:
                continue
            t = ((x - x0) * dx + (y - y0) * dy) / span if span > 0 else 0.0
            t = min(max(t, 0.0), 1.0)
            px[y][x] = blend(px[y][x], lerp(top, bottom, t), cov)


def circle(px, cx, cy, r, color, cov=1.0):
    for y in range(int(cy - r - 2), int(cy + r + 2)):
        for x in range(int(cx - r - 2), int(cx + r + 2)):
            if 0 <= x < SIZE and 0 <= y < SIZE:
                d = math.hypot(x + 0.5 - cx, y + 0.5 - cy)
                c = min(max(r - d + 0.5, 0.0), 1.0) * cov
                if c > 0:
                    px[y][x] = blend(px[y][x], color, c)


def blend(dst, src, a):
    return tuple(round(d + (s - d) * a) for d, s in zip(dst, src))


def line(px, x0, y0, x1, y1, w, color):
    steps = int(max(abs(x1 - x0), abs(y1 - y0)) * 2) + 1
    for i in range(steps + 1):
        t = i / steps
        circle(px, x0 + (x1 - x0) * t, y0 + (y1 - y0) * t, w / 2, color)


def write(path, px):
    raw = bytearray()
    for row in px:
        raw.append(0)
        for r, g, b in row:
            raw += bytes((r, g, b))
    def chunk(tag, data):
        c = struct.pack(">I", len(data)) + tag + data
        return c + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", SIZE, SIZE, 8, 2, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(bytes(raw), 9))
    png += chunk(b"IEND", b"")
    open(path, "wb").write(png)


def blank():
    return [[(255, 255, 255)] * SIZE for _ in range(SIZE)]


def icon_calculator():
    px = blank()
    rounded_rect(px, 0, 0, SIZE, SIZE, 0, (96, 98, 110), (44, 46, 54), 90.0)
    rounded_rect(px, 24, 26, 232, 84, 14, (32, 34, 40), (26, 28, 34), 90.0)
    rounded_rect(px, 152, 40, 218, 70, 8, (150, 235, 170), (150, 235, 170))
    rounded_rect(px, 164, 52, 170, 62, 2, (30, 70, 45), (30, 70, 45))
    rounded_rect(px, 176, 52, 182, 62, 2, (30, 70, 45), (30, 70, 45))
    rounded_rect(px, 188, 52, 194, 62, 2, (30, 70, 45), (30, 70, 45))
    for row in range(4):
        for col in range(3):
            x = 24 + col * 52
            y = 98 + row * 34
            top = (150, 152, 162) if row == 0 else (120, 122, 132)
            bottom = (110, 112, 122) if row == 0 else (88, 90, 100)
            rounded_rect(px, x, y, x + 44, y + 28, 8, top, bottom, 90.0)
    rounded_rect(px, 180, 98, 232, 232, 10, (255, 159, 10), (238, 138, 0), 90.0)
    line(px, 194, 122, 218, 122, 5, (255, 255, 255))
    line(px, 194, 134, 218, 134, 5, (255, 255, 255))
    line(px, 194, 166, 218, 166, 5, (255, 255, 255))
    line(px, 194, 178, 218, 178, 5, (255, 255, 255))
    write(OUTPUT, px)


def icon_calendar():
    px = blank()
    rounded_rect(px, 0, 0, SIZE, SIZE, 0, (255, 255, 255), (238, 238, 242), 90.0)
    rounded_rect(px, 0, 0, SIZE, 64, 0, (250, 72, 62), (232, 52, 46), 90.0)
    for row in range(4):
        for col in range(5):
            x = 32 + col * 40
            y = 92 + row * 38
            color = (240, 64, 56) if (row, col) == (1, 2) else (196, 198, 206)
            rounded_rect(px, x, y, x + 28, y + 26, 7, color, color)
    write(OUTPUT, px)


def icon_notes():
    px = blank()
    rounded_rect(px, 0, 0, SIZE, SIZE, 0, (255, 232, 150), (246, 200, 60), 120.0)
    rounded_rect(px, 40, 30, 216, 226, 16, (255, 255, 255), (246, 246, 250), 90.0)
    for i in range(7):
        w = 140 if i in (3, 6) else 156
        rounded_rect(px, 58, 54 + i * 24, 58 + w, 64 + i * 24, 4, (168, 172, 186), (168, 172, 186))
    write(OUTPUT, px)


def icon_installer():
    px = blank()
    rounded_rect(px, 0, 0, SIZE, SIZE, 0, (170, 150, 250), (100, 70, 210), 120.0)
    rounded_rect(px, 62, 62, 194, 194, 24, (255, 255, 255), (236, 236, 244), 90.0)
    line(px, 128, 86, 128, 160, 14, (100, 70, 210))
    line(px, 100, 134, 128, 160, 14, (100, 70, 210))
    line(px, 156, 134, 128, 160, 14, (100, 70, 210))
    rounded_rect(px, 88, 172, 168, 184, 6, (100, 70, 210), (100, 70, 210))
    write(OUTPUT, px)


def icon_accounts():
    px = blank()
    rounded_rect(px, 0, 0, SIZE, SIZE, 0, (120, 200, 255), (30, 120, 220), 120.0)
    circle(px, 128, 98, 42, (255, 255, 255))
    circle(px, 128, 98, 30, (60, 120, 200))
    rounded_rect(px, 54, 148, 202, 232, 34, (255, 255, 255), (255, 255, 255), 90.0)
    write(OUTPUT, px)


def icon_terminal():
    px = blank()
    rounded_rect(px, 0, 0, SIZE, SIZE, 0, (62, 66, 78), (28, 30, 36), 90.0)
    rounded_rect(px, 26, 26, 230, 230, 18, (22, 24, 30), (16, 17, 22), 90.0)
    line(px, 56, 76, 84, 100, 9, (120, 230, 150))
    line(px, 84, 100, 56, 124, 9, (120, 230, 150))
    rounded_rect(px, 104, 118, 168, 130, 6, (150, 160, 190), (150, 160, 190))
    rounded_rect(px, 56, 156, 132, 168, 6, (120, 230, 150), (120, 230, 150))
    write(OUTPUT, px)


def icon_archive():
    px = blank()
    rounded_rect(px, 0, 0, SIZE, SIZE, 0, (126, 170, 255), (56, 106, 232), 120.0)
    rounded_rect(px, 44, 50, 212, 226, 18, (252, 252, 254), (230, 232, 240), 90.0)
    rounded_rect(px, 52, 94, 204, 100, 3, (212, 215, 224), (212, 215, 224))
    rounded_rect(px, 116, 50, 140, 226, 4, (64, 102, 214), (46, 82, 188), 90.0)
    for i in range(9):
        y = 62 + i * 17
        x = 108 if i % 2 == 0 else 134
        rounded_rect(px, x, y, x + 14, y + 9, 3, (238, 242, 255), (238, 242, 255))
    rounded_rect(px, 110, 194, 146, 228, 9, (30, 58, 140), (30, 58, 140))
    circle(px, 128, 211, 7, (238, 242, 255))
    write(OUTPUT, px)


def icon_settings():
    px = blank()
    rounded_rect(px, 0, 0, SIZE, SIZE, 0, (152, 152, 160), (96, 96, 104), 90.0)
    cx = cy = SIZE / 2
    for k in range(10):
        a = math.radians(k * 36)
        line(px, cx + math.cos(a) * 62, cy + math.sin(a) * 62, cx + math.cos(a) * 92, cy + math.sin(a) * 92, 26, (232, 232, 236))
    circle(px, cx, cy, 72, (232, 232, 236))
    circle(px, cx, cy, 46, (120, 120, 128))
    circle(px, cx, cy, 30, (232, 232, 236))
    write(OUTPUT, px)


def icon_console():
    px = blank()
    rounded_rect(px, 0, 0, SIZE, SIZE, 0, (92, 96, 108), (44, 46, 54), 90.0)
    rounded_rect(px, 26, 26, 230, 230, 18, (30, 32, 38), (20, 21, 26), 90.0)
    rounded_rect(px, 26, 26, 230, 70, 18, (255, 214, 10), (246, 190, 0), 90.0)
    rounded_rect(px, 26, 52, 230, 70, 0, (246, 190, 0), (246, 190, 0))
    for i, w in enumerate((34, 24, 40)):
        x = 46 + sum((34, 24, 40)[:i]) + i * 10
        rounded_rect(px, x, 42, x + w, 54, 5, (60, 46, 0), (60, 46, 0))
    rows = [(150, 160, 190), (150, 160, 190), (255, 82, 72), (150, 160, 190), (255, 180, 40), (150, 160, 190)]
    widths = (112, 88, 120, 72, 104, 92)
    for i, (color, w) in enumerate(zip(rows, widths)):
        y = 88 + i * 22
        rounded_rect(px, 46, y, 72, y + 10, 5, (92, 98, 116), (92, 98, 116))
        rounded_rect(px, 82, y, 82 + w, y + 10, 5, color, color)
    write(OUTPUT, px)


def icon_characters():
    px = blank()
    ink = (72, 62, 206)
    rounded_rect(px, 0, 0, SIZE, SIZE, 0, (104, 96, 238), (52, 42, 170), 120.0)

    def star(cx, cy, outer, inner, color):
        pts = []
        for i in range(10):
            a = -math.pi / 2 + i * math.pi / 5
            r = outer if i % 2 == 0 else inner
            pts.append((cx + r * math.cos(a), cy + r * math.sin(a)))
        for y in range(int(cy - outer - 2), int(cy + outer + 2)):
            for x in range(int(cx - outer - 2), int(cx + outer + 2)):
                hits = 0
                for sy in range(4):
                    for sx in range(4):
                        qx, qy = x + (sx + 0.5) / 4, y + (sy + 0.5) / 4
                        inside = False
                        for k in range(10):
                            (x0, y0), (x1, y1) = pts[k], pts[(k + 1) % 10]
                            if (y0 > qy) != (y1 > qy) and qx < x0 + (qy - y0) * (x1 - x0) / (y1 - y0):
                                inside = not inside
                        hits += inside
                if hits:
                    px[y][x] = blend(px[y][x], color, hits / 16)

    tiles = [(30, 30), (136, 30), (30, 136), (136, 136)]
    for i, (x, y) in enumerate(tiles):
        rounded_rect(px, x, y + 3, x + 90, y + 93, 20, (40, 30, 140), (40, 30, 140))
        if i == 1:
            rounded_rect(px, x, y, x + 90, y + 90, 20, (255, 196, 70), (247, 128, 24), 90.0)
        else:
            rounded_rect(px, x, y, x + 90, y + 90, 20, (255, 255, 255), (234, 234, 244), 90.0)
    line(px, 52, 102, 75, 48, 11, ink)
    line(px, 75, 48, 98, 102, 11, ink)
    line(px, 61, 86, 89, 86, 9, ink)
    star(181, 77, 32, 14, (255, 255, 255))
    line(px, 52, 181, 96, 181, 10, ink)
    line(px, 98, 181, 80, 163, 10, ink)
    line(px, 98, 181, 80, 199, 10, ink)
    line(px, 156, 164, 206, 164, 10, ink)
    line(px, 170, 166, 166, 202, 10, ink)
    line(px, 194, 166, 194, 194, 10, ink)
    line(px, 194, 194, 203, 202, 9, ink)
    write(OUTPUT, px)


def stroke(px, pts, w, color, alpha=1.0):
    """Draw a polyline with even anti-aliased coverage (no darker joints)."""
    cov = {}
    half = w / 2
    for (x0, y0), (x1, y1) in zip(pts, pts[1:]):
        dx, dy = x1 - x0, y1 - y0
        len2 = max(dx * dx + dy * dy, 1e-9)
        for y in range(max(0, int(min(y0, y1) - half - 2)), min(SIZE, int(max(y0, y1) + half + 2))):
            for x in range(max(0, int(min(x0, x1) - half - 2)), min(SIZE, int(max(x0, x1) + half + 2))):
                px_, py_ = x + 0.5 - x0, y + 0.5 - y0
                t = min(max((px_ * dx + py_ * dy) / len2, 0.0), 1.0)
                d = math.hypot(px_ - t * dx, py_ - t * dy)
                c = min(max(half - d + 0.5, 0.0), 1.0)
                if c > cov.get((x, y), 0.0):
                    cov[(x, y)] = c
    for (x, y), c in cov.items():
        px[y][x] = blend(px[y][x], color, c * alpha)


def icon_grapher():
    px = blank()
    rounded_rect(px, 0, 0, SIZE, SIZE, 0, (44, 62, 108), (16, 24, 48), 110.0)
    for k in range(-1, 9):
        g = 28 + k * 30
        for i in range(SIZE):
            for y, x in ((g, i), (i, g)):
                if 0 <= x < SIZE and 0 <= y < SIZE:
                    px[y][x] = blend(px[y][x], (255, 255, 255), 0.10)
    ox, oy = 88, 148
    rounded_rect(px, 0, oy - 1, SIZE, oy + 2, 0, (170, 182, 210), (170, 182, 210))
    rounded_rect(px, ox - 1, 0, ox + 2, SIZE, 0, (170, 182, 210), (170, 182, 210))
    sine = [(x, oy - 56 * math.sin((x - ox) / 27.0)) for x in range(-6, 263, 3)]
    para = [(x, 236 - (x - 170) ** 2 / 46.0) for x in range(100, 241, 2)]
    stroke(px, para, 18, (90, 200, 250), 0.22)
    stroke(px, para, 9, (90, 200, 250))
    stroke(px, sine, 18, (255, 170, 40), 0.22)
    stroke(px, sine, 9, (255, 176, 46))
    mx = ox + 27 * math.pi / 2
    my = oy - 56
    circle(px, mx, my, 15, (255, 255, 255))
    circle(px, mx, my, 9, (255, 150, 20))
    write(OUTPUT, px)


def icon_clock():
    px = blank()
    rounded_rect(px, 0, 0, SIZE, SIZE, 0, (58, 58, 64), (20, 20, 24), 90.0)
    circle(px, 128, 128, 104, (10, 10, 12))
    circle(px, 128, 128, 98, (255, 255, 255))
    for i in range(60):
        a = math.radians(i * 6)
        major = i % 5 == 0
        r0 = 78 if major else 86
        color = (30, 30, 34) if major else (170, 170, 178)
        line(px, 128 + math.sin(a) * r0, 128 - math.cos(a) * r0, 128 + math.sin(a) * 92, 128 - math.cos(a) * 92, 5 if major else 2, color)
    line(px, 128, 128, 128 + math.sin(math.radians(305)) * 50, 128 - math.cos(math.radians(305)) * 50, 11, (24, 24, 28))
    line(px, 128, 128, 128 + math.sin(math.radians(60)) * 74, 128 - math.cos(math.radians(60)) * 74, 8, (24, 24, 28))
    a = math.radians(200)
    line(px, 128 - math.sin(a) * 18, 128 + math.cos(a) * 18, 128 + math.sin(a) * 84, 128 - math.cos(a) * 84, 3, (255, 149, 0))
    circle(px, 128, 128, 8, (255, 149, 0))
    circle(px, 128, 128, 3, (255, 255, 255))
    write(OUTPUT, px)


def icon_diskmap():
    px = blank()
    rounded_rect(px, 0, 0, SIZE, SIZE, 0, (52, 58, 82), (20, 22, 34), 120.0)
    tiles = [
        (28, 28, 124, 152, (196, 120, 240), (150, 70, 208)),
        (28, 160, 70, 228, (176, 178, 190), (126, 128, 140)),
        (78, 160, 124, 228, (206, 168, 128), (156, 116, 76)),
        (132, 28, 228, 112, (90, 170, 255), (14, 110, 236)),
        (132, 120, 186, 228, (110, 214, 136), (34, 154, 74)),
        (194, 120, 228, 228, (255, 184, 92), (232, 118, 12)),
    ]
    for x0, y0, x1, y1, top, bottom in tiles:
        rounded_rect(px, x0, y0, x1, y1, 10, top, bottom, 90.0)
    rounded_rect(px, 40, 40, 104, 48, 4, (236, 220, 250), (236, 220, 250))
    rounded_rect(px, 144, 40, 196, 48, 4, (220, 236, 255), (220, 236, 255))
    write(OUTPUT, px)


def icon_diskutil():
    px = blank()
    # A storage drive: steel-blue field, white plate, a platter with its spindle and the actuator arm.
    rounded_rect(px, 0, 0, SIZE, SIZE, 0, (70, 104, 162), (38, 66, 120), 120.0)
    rounded_rect(px, 54, 54, 202, 202, 26, (255, 255, 255), (234, 236, 244), 90.0)
    circle(px, 120, 120, 52, (150, 178, 228))
    circle(px, 120, 120, 40, (116, 150, 210))
    circle(px, 120, 120, 28, (88, 126, 196))
    circle(px, 120, 120, 12, (255, 255, 255))
    circle(px, 120, 120, 5, (58, 92, 158))
    line(px, 170, 170, 140, 144, 7, (44, 72, 128))
    circle(px, 172, 172, 9, (44, 72, 128))
    circle(px, 178, 84, 9, (150, 235, 170))
    write(OUTPUT, px)


def icon_sysinfo():
    px = blank()
    rounded_rect(px, 0, 0, SIZE, SIZE, 0, (70, 76, 92), (34, 38, 48), 90.0)
    for i in range(5):
        p = 66 + i * 27
        for a, b, c, d in ((p, 34, p + 12, 64), (p, 192, p + 12, 222), (34, p, 64, p + 12), (192, p, 222, p + 12)):
            rounded_rect(px, a, b, c, d, 3, (206, 210, 220), (170, 176, 190))
    rounded_rect(px, 58, 58, 198, 198, 18, (96, 104, 124), (58, 64, 80), 90.0)
    circle(px, 128, 96, 12, (238, 242, 255))
    rounded_rect(px, 117, 120, 139, 170, 6, (238, 242, 255), (238, 242, 255))
    write(OUTPUT, px)


def icon_packages():
    px = blank()
    rounded_rect(px, 0, 0, SIZE, SIZE, 0, (88, 196, 255), (18, 104, 228), 120.0)
    rounded_rect(px, 52, 100, 204, 222, 14, (255, 255, 255), (232, 236, 246), 90.0)
    rounded_rect(px, 42, 74, 214, 116, 12, (246, 248, 252), (214, 222, 238), 90.0)
    rounded_rect(px, 114, 74, 142, 222, 4, (40, 128, 236), (22, 98, 210), 90.0)
    line(px, 128, 22, 128, 54, 12, (255, 255, 255))
    line(px, 112, 40, 128, 56, 12, (255, 255, 255))
    line(px, 144, 40, 128, 56, 12, (255, 255, 255))
    write(OUTPUT, px)


def icon_glance():
    px = blank()
    rounded_rect(px, 0, 0, SIZE, SIZE, 0, (34, 82, 140), (92, 140, 190), 90.0)
    sun = (255, 199, 84)
    circle(px, 96, 98, 38, sun)
    for i in range(8):
        a = math.radians(i * 45)
        line(px, 96 + math.cos(a) * 54, 98 + math.sin(a) * 54, 96 + math.cos(a) * 72, 98 + math.sin(a) * 72, 11, sun)
    cloud = (243, 246, 250)
    rounded_rect(px, 66, 150, 222, 200, 25, cloud, cloud)
    for (x, y, r) in ((112, 158, 40), (150, 134, 50), (188, 164, 30)):
        circle(px, x, y, r, cloud)
    write(OUTPUT, px)


def icon_wireguard():
    px = blank()
    rounded_rect(px, 0, 0, SIZE, SIZE, 0, (36, 84, 108), (16, 34, 58), 115.0)
    # a hexagon drawn as a ring: the max of six axis distances is a hexagonal
    # metric, and a band around one radius is a stroke
    cx, cy, rad, w = 128.0, 122.0, 76.0, 13.0
    axes = [(math.cos(math.radians(k * 60 + 90)), math.sin(math.radians(k * 60 + 90))) for k in range(6)]
    ink = (236, 244, 250)
    for y in range(SIZE):
        for x in range(SIZE):
            dx, dy = x + 0.5 - cx, y + 0.5 - cy
            s = max(abs(dx * nx + dy * ny) for nx, ny in axes)
            cov = min(max(rad + w / 2 + 0.5 - s, 0.0), 1.0) * min(max(s - (rad - w / 2) + 0.5, 0.0), 1.0)
            if cov > 0:
                px[y][x] = blend(px[y][x], ink, cov)
    # a keyhole inside it: a round hole with a stem, in the same ink
    kcov = 0.0
    for y in range(104, 176):
        for x in range(104, 152):
            dx, dy = x + 0.5 - cx, y + 0.5 - 116.0
            if math.hypot(dx, dy) <= 20.0:
                cov = 1.0
            else:
                top, bottom, wa, wb = 116.0, 162.0, 12.0, 20.0
                if not (top <= y + 0.5 <= bottom):
                    continue
                half = wa + (wb - wa) * (y + 0.5 - top) / (bottom - top)
                cov = min(max(half - abs(dx) + 0.5, 0.0), 1.0)
            if cov > 0:
                px[y][x] = blend(px[y][x], ink, cov)
    write(OUTPUT, px)


ICONS = {"packages": icon_packages, "terminal": icon_terminal, "calendar": icon_calendar, "calculator": icon_calculator, "notes": icon_notes, "installer": icon_installer, "accounts": icon_accounts, "archive": icon_archive, "sysinfo": icon_sysinfo, "settings": icon_settings, "console": icon_console, "characters": icon_characters, "grapher": icon_grapher, "clock": icon_clock, "diskmap": icon_diskmap, "glance": icon_glance, "diskutil": icon_diskutil, "wireguard": icon_wireguard}


def main():
    if len(sys.argv) < 3 or sys.argv[1] not in ICONS:
        print("usage: mkicon.py NAME OUTPUT.png")
        print("names: " + ", ".join(sorted(ICONS)))
        return 2
    global OUTPUT
    OUTPUT = sys.argv[2]
    ICONS[sys.argv[1]]()
    return 0


if __name__ == "__main__":
    sys.exit(main())
