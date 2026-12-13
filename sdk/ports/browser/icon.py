import math
import struct
import sys
import zlib

SIZE = 256
SUB = 4
C = SIZE / 2
R = 92.0
LINE = 5.0
RIM = 6.0
TILT = (math.sin(math.radians(35)), math.sin(math.radians(65)))
MERIDIANS = (math.sin(math.radians(40)), math.sin(math.radians(75)))


def mix(a, b, t):
    return tuple(a[i] + (b[i] - a[i]) * t for i in range(3))


def sample(x, y):
    top, bottom = (58, 58, 64), (26, 26, 30)
    color = mix(top, bottom, y / SIZE)
    dx, dy = x - C, y - C
    d = math.hypot(dx, dy)
    if d > R + RIM / 2:
        return color
    if abs(d - R) <= RIM / 2:
        return (245, 247, 250)
    light, deep = (92, 170, 255), (22, 86, 196)
    color = mix(light, deep, min(1.0, math.hypot(dx + 30, dy + 34) / (R * 1.6)))
    white = (236, 244, 255)
    half = LINE / 2
    if abs(dy) <= half or abs(dx) <= half:
        return white
    for s in TILT:
        if abs(abs(dy) - R * s) <= half:
            return white
    for s in MERIDIANS:
        a = R * s
        e = math.sqrt((dx / a) ** 2 + (dy / R) ** 2)
        if abs(e - 1) * a <= half:
            return white
    return color


def main():
    rows = []
    step = 1.0 / SUB
    for py in range(SIZE):
        row = bytearray(b"\0")
        for px in range(SIZE):
            acc = [0.0, 0.0, 0.0]
            for sy in range(SUB):
                for sx in range(SUB):
                    c = sample(px + (sx + 0.5) * step, py + (sy + 0.5) * step)
                    acc[0] += c[0]
                    acc[1] += c[1]
                    acc[2] += c[2]
            n = SUB * SUB
            row += bytes(int(round(v / n)) for v in acc)
        rows.append(bytes(row))
    raw = b"".join(rows)

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)

    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", SIZE, SIZE, 8, 2, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")
    with open(sys.argv[1], "wb") as f:
        f.write(png)


main()
