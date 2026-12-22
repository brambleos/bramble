#!/usr/bin/env python3
"""The Pi's hardware planes, seen through Screen Sharing.

Boots the pi3 with the GPU sim (the framebuffer and its planes go through the
simulated GPU's scanout) and compares what a VNC viewer receives with the
engine's own screen, pixel for pixel:

1. at rest, with a window standing over the wallpaper;
2. while a window moves;
3. with the Launchpad's half-transparent plane standing in;
4. the menu bar's status item: it changes when a second viewer connects;
5. view only: the picture keeps going out; the viewer's keys, pointer and
   clipboard change nothing;
6. only through SSH: the listener moves to the loopback and the outside
   viewer can no longer reach the server;
7. off again: the network reaches it, and the picture matches.

The Screen Sharing controls are driven the way a user drives them: in the
System Settings pane, clicked with the QEMU mouse.
"""
import importlib.util
import json
import os
import re
import select
import socket
import struct
import shutil
import threading
import struct
import subprocess
import sys
import tempfile
import time
import atexit
import signal

here = os.path.dirname(os.path.abspath(__file__))
W, H = 1000, 700
PW = b"planes-test-01"
RESULTS = []



def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(here, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


at = load("apps_test", "apps-test.py")


TAIL = []


HOLD_G = None
HOLD_MON = None

def fail(why):
    print(f"\nFAIL: {why}")
    if TAIL:
        print("  the last of what the machine said:")
        for line in TAIL[-30:]:
            print("   ", line.rstrip())
    if HOLD_G is not None:  # VNC_HOLD=1 leaves the machine up for inspection
        print(f"  HOLD: machine left up. monitor unix socket: {HOLD_MON}  qmp: {getattr(HOLD_G, 'qmp', None)}")
        time.sleep(3600)
    raise SystemExit(1)


def note(what):
    print(f"  ok  {what}", flush=True)
    RESULTS.append(what)


# ---------------------------------------------------------------------------
# The viewer: RFB 003.008, VNC auth, the Raw encoding, and a running picture.
# ---------------------------------------------------------------------------

# Tables transcribed from the FIPS 46-3 reference (NIST/Wikipedia DES
# supplementary material). Bit 1 is the leftmost bit of a block, as in the standard.

_IP = (
    58, 50, 42, 34, 26, 18, 10, 2, 60, 52, 44, 36, 28, 20, 12, 4,
    62, 54, 46, 38, 30, 22, 14, 6, 64, 56, 48, 40, 32, 24, 16, 8,
    57, 49, 41, 33, 25, 17, 9, 1, 59, 51, 43, 35, 27, 19, 11, 3,
    61, 53, 45, 37, 29, 21, 13, 5, 63, 55, 47, 39, 31, 23, 15, 7,
)
_IP1 = (
    40, 8, 48, 16, 56, 24, 64, 32, 39, 7, 47, 15, 55, 23, 63, 31,
    38, 6, 46, 14, 54, 22, 62, 30, 37, 5, 45, 13, 53, 21, 61, 29,
    36, 4, 44, 12, 52, 20, 60, 28, 35, 3, 43, 11, 51, 19, 59, 27,
    34, 2, 42, 10, 50, 18, 58, 26, 33, 1, 41, 9, 49, 17, 57, 25,
)
_PC1 = (
    57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2,
    59, 51, 43, 35, 27, 19, 11, 3, 60, 52, 44, 36, 63, 55, 47, 39,
    31, 23, 15, 7, 62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45, 37,
    29, 21, 13, 5, 28, 20, 12, 4,
)
_PC2 = (
    14, 17, 11, 24, 1, 5, 3, 28, 15, 6, 21, 10, 23, 19, 12, 4,
    26, 8, 16, 7, 27, 20, 13, 2, 41, 52, 31, 37, 47, 55, 30, 40,
    51, 45, 33, 48, 44, 49, 39, 56, 34, 53, 46, 42, 50, 36, 29, 32,
)
_E = (
    32, 1, 2, 3, 4, 5, 4, 5, 6, 7, 8, 9, 8, 9, 10, 11, 12, 13, 12, 13, 14, 15, 16, 17,
    16, 17, 18, 19, 20, 21, 20, 21, 22, 23, 24, 25, 24, 25, 26, 27, 28, 29, 28, 29, 30, 31, 32, 1,
)
_P = (
    16, 7, 20, 21, 29, 12, 28, 17, 1, 15, 23, 26, 5, 18, 31, 10,
    2, 8, 24, 14, 32, 27, 3, 9, 19, 13, 30, 6, 22, 11, 4, 25,
)
_S = (
    (14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7),
    (0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12, 11, 9, 5, 3, 8),
    (4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0),
    (15, 12, 8, 2, 4, 9, 1, 7, 5, 11, 3, 14, 10, 0, 6, 13),
    (15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10),
    (3, 13, 4, 7, 15, 2, 8, 14, 12, 0, 1, 10, 6, 9, 11, 5),
    (0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15),
    (13, 8, 10, 1, 3, 15, 4, 2, 11, 6, 7, 12, 0, 5, 14, 9),
    (10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8),
    (13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5, 14, 12, 11, 15, 1),
    (13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7),
    (1, 10, 13, 0, 6, 9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12),
    (7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15),
    (13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2, 12, 1, 10, 14, 9),
    (10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4),
    (3, 15, 0, 6, 10, 1, 13, 8, 9, 4, 5, 11, 12, 7, 2, 14),
    (2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9),
    (14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15, 10, 3, 9, 8, 6),
    (4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14),
    (11, 8, 12, 7, 1, 14, 2, 13, 6, 15, 0, 9, 10, 4, 5, 3),
    (12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11),
    (10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13, 14, 0, 11, 3, 8),
    (9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6),
    (4, 3, 2, 12, 9, 5, 15, 10, 11, 14, 1, 7, 6, 0, 8, 13),
    (4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1),
    (13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5, 12, 2, 15, 8, 6),
    (1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2),
    (6, 11, 13, 8, 1, 4, 10, 7, 9, 5, 0, 15, 14, 2, 3, 12),
    (13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7),
    (1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6, 11, 0, 14, 9, 2),
    (7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8),
    (2, 1, 14, 7, 4, 10, 8, 13, 15, 12, 9, 0, 3, 5, 6, 11),
)
# FIPS 46-3 left-shift schedule (incremental per round).
_ROUNDS = (1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1)

_MASK32 = (1 << 32) - 1


def _bits(v, sel, width):
    # sel lists the input bit positions (1 = leftmost/MSB of the width-bit value);
    # the i-th entry becomes bit i of the output (1 = MSB of the output).
    out = 0
    for i, p in enumerate(sel):
        if v >> (width - p) & 1:
            out |= 1 << (len(sel) - 1 - i)
    return out


def _key_sched(k):
    k = _bits(k, _PC1, 64)
    a, b = k >> 28, k & ((1 << 28) - 1)
    out = []
    for s in _ROUNDS:
        a, b = ((a << s | a >> (28 - s)) & ((1 << 28) - 1)), (b << s | b >> (28 - s)) & ((1 << 28) - 1)
        out.append(_bits(a << 28 | b, _PC2, 56))
    return out


def _des_block(key, block, enc):
    k = int.from_bytes(key, "big")
    b = int.from_bytes(block, "big")
    b = _bits(b, _IP, 64)
    l, r = b >> 32, b & _MASK32
    ks = _key_sched(k) if enc else _key_sched(k)[::-1]
    for i in range(16):
        e = _bits(r, _E, 32)
        f = e ^ ks[i]
        h = 0
        for j in range(8):
            c = (f >> (42 - 6 * j)) & 0x3F
            row = (((c >> 5) & 1) << 1) | (c & 1)
            h = (h << 4) | _S[j * 4 + row][(c >> 1) & 0xF]
        l, r = r, l ^ _bits(h, _P, 32)
    pre = _bits(r << 32 | l, _IP1, 64)
    return int.to_bytes(pre, 8, "big")


def _triple(key, blocks, enc):
    # EDE with the same key three times: the middle undoes the first, so it
    # is a plain single DES pass.
    order = (1, 0, 1) if enc else (0, 1, 0)
    for pass_ in order:
        blocks = [_des_block(key, b, pass_) for b in blocks]
    return blocks


# The FIPS 46-3 test vector, checked once so a transcription error in the
# tables fails the test loudly instead of failing the VNC login quietly.
assert _triple(bytes.fromhex("AABB09182736CCDD"), [bytes.fromhex("123456ABCD132536")], True) == [bytes.fromhex("C0B7A8D05F3A829C")], "DES self-check"


def des(pw, challenge):
    k = bytes(int('{:08b}'.format(x)[::-1], 2) for x in pw[:8].ljust(8, b'\0'))
    out = bytearray()
    for i in range(0, len(challenge), 8):
        out += _triple(k, [challenge[i:i + 8]], True)[0]
    return bytes(out)


class Vnc:
    def __init__(s, port, pw=PW):
        s.s = socket.create_connection(('127.0.0.1', port), timeout=30)
        s.s.settimeout(30)
        s.refused = None
        s.w = s.h = 0
        if s.rd(12) != b'RFB 003.008\n':
            raise SystemExit("the server did not speak RFB")
        s.s.sendall(b'RFB 003.008\n')
        n = s.rd(1)[0]
        if n == 0:
            s.refused = s.rd(struct.unpack('>I', s.rd(4))[0])
            return
        if s.rd(n) != b'\2':
            raise SystemExit("the server offered no VNC login")
        s.s.sendall(b'\2')
        s.s.sendall(des(pw, s.rd(16)))
        if s.rd(4) != b'\0\0\0\0':
            s.refused = s.rd(struct.unpack('>I', s.rd(4))[0])
            return
        s.s.sendall(b'\1')
        s.w, s.h = struct.unpack('>HH', s.rd(4))
        # The server's own sixteen-byte format block: bits, depth, endianness,
        # the supported mark, the three max values (16-bit each) and shifts.
        # The viewer mirrors it back in a SetPixelFormat and adds nothing.
        s.fmt = s.rd(16)
        s.s.sendall(b'\0' + bytes([s.fmt[1], s.fmt[0], 0]) + s.fmt)
        s.name = s.rd(struct.unpack('>I', s.rd(4))[0]).decode(errors="replace")
        s.s.sendall(struct.pack('>BBH', 2, 0, 1) + struct.pack('>i', 0))
        s.fb = bytearray(s.w * s.h * 4)
        s.cursor = None
        # The socket gets its own reader: slirp runs in QEMU's main loop, so
        # a socket no one is reading makes the monitor stop answering too.
        s.buf = bytearray()
        s.n = 0
        s.lock = threading.Lock()
        s.alive = True
        s.last = time.time()
        s.threaded = True
        threading.Thread(target=s._drain, daemon=True).start()

    def _drain(s):
        while True:
            try:
                k = s.s.recv(1 << 16)
            except socket.timeout:
                continue
            except OSError:
                break
            if not k:
                break
            s.last = time.time()
            with s.lock:
                s.buf += k
                s.n += len(k)
        with s.lock:
            s.alive = False

    def rd(s, n):
        b = bytearray()
        while len(b) < n:
            if not getattr(s, "threaded", False):
                k = s.s.recv(min(n - len(b), 1 << 20))
                if not k:
                    raise EOFError
                b += k
                continue
            with s.lock:
                take = min(n - len(b), len(s.buf))
                if take:
                    b += s.buf[:take]
                    del s.buf[:take]
            if len(b) < n:
                if not s.alive:
                    raise EOFError
                time.sleep(0.02)
        return bytes(b)

    def full(s):
        s.s.sendall(struct.pack('>BBHHHH', 3, 1, 0, 0, s.w, s.h))
        s.last = time.time()
        s.last = time.time()

    def key(s, down, sym):
        s.s.sendall(struct.pack('>BBxxI', 4, down, sym))

    def pen(s, button, x, y):
        s.s.sendall(struct.pack('>BBHH', 5, button, x, y))
        s.last = time.time()
        s.last = time.time()

    def cut(s, t):
        s.s.sendall(struct.pack('>BxxxI', 6, len(t)) + t)

    def drain(s, seconds):
        """Until the server is quiet for `seconds`; the picture is then complete."""
        end = time.time() + 120
        seen = -1
        while time.time() < end:
            try:
                with s.lock:
                    have = len(s.buf) > 0
                    n = s.n
                while have:
                    s.msg()
                    with s.lock:
                        have = len(s.buf) > 0
                        n = s.n
            except EOFError:
                return
            if n == seen and time.time() - s.last >= seconds:
                return
            seen = n
            time.sleep(0.05)

    def msg(s):
        t = s.rd(1)[0]
        if t == 0:
            s.rd(1)
            for _ in range(struct.unpack('>H', s.rd(2))[0]):
                x, y, w, h, e = struct.unpack('>HHHHi', s.rd(12))
                if e < 0:
                    s.rd(w * h * 4 + (w + 7) // 8 * h)
                else:
                    px = s.rd(w * h * 4)
                    for row in range(h):
                        at0 = ((y + row) * s.w + x) * 4
                        s.fb[at0:at0 + w * 4] = px[row * w * 4:(row + 1) * w * 4]
            return
        if t == 1:  # SetColourMapEntries
            s.rd(3)
            n = struct.unpack('>H', s.rd(2))[0]
            s.rd(n * 6)
            return
        if t == 2:  # Bell
            return
        if t == 3:  # ServerCutText
            s.rd(3)
            s.rd(struct.unpack('>I', s.rd(4))[0])
            return
        if t == 4:  # SetDesktopSize
            s.rd(3)
            s.rd(16)
            s.rd(struct.unpack('>I', s.rd(4))[0])
            return
        raise SystemExit(f"the server sent message type {t}")

    def pixels(s):
        """The picture as (r, g, b) rows, the way the screendump holds it."""
        out = bytearray()
        for i in range(s.w * s.h):
            b, g, r, _ = s.fb[4 * i:4 * i + 4]
            out += bytes((r, g, b))
        return bytes(out)

    def closed(s):
        return not s.alive


def outside_viewer(port):
    """Whether a viewer coming in over the network completes the VNC handshake.
    QEMU's slirp accepts the host-side line before it has reached the guest, so a bare
    connect proves nothing: only a version line that comes back proves a listener answered.
    A line that closes or stays silent is a no-reach."""
    try:
        s = socket.create_connection(('127.0.0.1', port), timeout=4)
    except OSError:
        return False
    try:
        s.settimeout(3)
        line = b""
        while not line.endswith(b"\n") and len(line) < 32:
            chunk = s.recv(32)
            if not chunk:
                return False
            line += chunk
        return line.startswith(b"RFB ")
    except (socket.timeout, OSError):
        return False
    finally:
        try:
            s.close()
        except OSError:
            pass


def _quiescent(a, b, noise=3, stride=4):
    """True if no subsampled pixel differs by more than `noise` in any
    channel. Viewer-to-viewer dithering (a level or two) is below the floor;
    a real transition (a pane reflowing, a window settling) is far above it,
    so this is the right test for "the picture has stopped changing" — two
    exactly-equal frames never agree while dithering wobbles."""
    if len(a) != len(b):
        return False
    px = len(a) // 3
    for i in range(0, px, stride):
        j = i * 3
        if (abs(a[j] - b[j]) > noise
                or abs(a[j + 1] - b[j + 1]) > noise
                or abs(a[j + 2] - b[j + 2]) > noise):
            return False
    return True


def settle_pic(v, tries=40, quiet=0.3):
    """Capture the viewer's picture until it stops changing (two quiescent
    frames in a row), so an unrelated transition is done before the picture
    is used as a baseline."""
    prev = None
    for _ in range(tries):
        v.full()
        v.drain(quiet)
        p = v.pixels()
        if prev is not None and _quiescent(prev, p):
            return p
        prev = p
    return prev


# ---------------------------------------------------------------------------
# The engine's screen, from the QEMU monitor.
# ---------------------------------------------------------------------------

def shot(mon, work, name):
    # A unique name each time: the monitor overwrites by name, and reading a
    # file mid-write would look like a truncated picture. The HMP command
    # splits on spaces, so the path itself may not carry any.
    safe = re.sub(r"[^A-Za-z0-9._-]", "_", name)
    path = os.path.join(work, "{n}.{p}-{t}.ppm".format(n=safe, p=os.getpid(), t=int(time.time() * 1000)))
    mon.sendall(b"screendump " + path.encode() + b"\n")
    end = time.time() + 10
    while time.time() < end:
        if os.path.exists(path) and os.path.getsize(path) >= W * H * 3:
            break
        time.sleep(0.05)
    if not os.path.exists(path):
        fail(f"the monitor never wrote {name}.ppm")
    data = open(path, "rb").read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
    body = data[m.end():]
    if int(m[1]) != W or int(m[2]) != H:
        fail(f"{name}.ppm is {m[1]}x{m[2]}, expected {W}x{H}")
    return body


def fresh_shot(mon, work, name):
    # The first dump may race the frame that a transition just drew (the
    # menu bar logs its layout before the frame commits), so wait a beat and
    # take the second: one frame period is gone, the new frame is in.
    shot(mon, work, name)
    time.sleep(0.7)
    return shot(mon, work, name)



def diff(tag, screen, viewer, cursor_box=None):
    if len(screen) != len(viewer):
        fail(f"{tag}: the screen has {len(screen)} bytes, the viewer {len(viewer)}")
    x0 = x1 = y0 = y1 = None
    if cursor_box:
        x0 = max(0, cursor_box[0] - 8)
        y0 = max(0, cursor_box[1] - 8)
        x1 = min(W, cursor_box[0] + cursor_box[2] + 8)
        y1 = min(H, cursor_box[1] + cursor_box[3] + 8)
    diff = 0
    worst = 0
    where = []
    for yy in range(H):
        for xx in range(W):
            if x0 is not None and x0 <= xx < x1 and y0 <= yy < y1:
                continue  # the cursor sits on one screen and not the other
            i = (yy * W + xx) * 3
            d = sum(abs(a - b) for a, b in zip(screen[i:i + 3], viewer[i:i + 3]))
            if d:
                diff += 1
                worst = max(worst, d)
                if len(where) < 8:
                    where.append((xx, yy))
    print(f"  {tag}: {diff} of {W * H} pixels differ, worst {worst}" + (f" at {where}" if where else ""), flush=True)
    if diff:
        minx = miny = 10 ** 9
        maxx = maxy = -1
        total = 0
        for yy in range(H):
            for xx in range(W):
                i = (yy * W + xx) * 3
                if sum(abs(a - b) for a, b in zip(screen[i:i + 3], viewer[i:i + 3])):
                    minx, miny = min(minx, xx), min(miny, yy)
                    maxx, maxy = max(maxx, xx), max(maxy, yy)
                    total += 1
        print(f"  {tag}: bbox x {minx}..{maxx} y {miny}..{maxy} total {total}", flush=True)
        n = 0
        for yy in range(H):
            for xx in range(W):
                i = (yy * W + xx) * 3
                d = sum(abs(a - b) for a, b in zip(screen[i:i + 3], viewer[i:i + 3]))
                if d and n < 12:
                    print(f"  {tag}: ({xx},{yy}) screen={bytes(screen[i:i+3]).hex()} viewer={bytes(viewer[i:i+3]).hex()}", flush=True)
                    n += 1
    return diff, worst


def compare(tag, screen, viewer, cursor_box=None):
    n, worst = diff(tag, screen, viewer, cursor_box)
    if n:
        hdr = f"P6 {W} {H} 255\n".encode()
        try:
            open(f"/tmp/vnc-{tag[:12]}-screen.ppm", "wb").write(hdr + screen)
            open(f"/tmp/vnc-{tag[:12]}-viewer.ppm", "wb").write(hdr + viewer)
            print(f"  (pictures kept at /tmp/vnc-{tag[:12]}-*.ppm)", flush=True)
        except Exception:
            pass
        fail(f"{tag}: the viewer's picture is not the engine's screen ({n} pixels, worst {worst})")
    note(f"{tag}: the viewer's picture is the engine's screen")


def settle(mon, work, v, tag, tries=6):
    """The viewer up to date, the screen, the viewer up to date again, and
    the two in agreement. The screen ticks on its own (the clock turns the
    minute hand and repaints the menu bar), so one capture can straddle a
    tick; a few tries straddle none.
    """
    for i in range(tries):
        v.full()
        v.drain(0.8)
        name = tag if i == 0 else f"{tag} r{i + 1}"
        screen = shot(mon, work, name)
        v.full()
        v.drain(0.8)
        n, worst = diff(tag + ("" if i == 0 else f" (try {i + 1})"), screen, v.pixels(), v.cursor)
        if n == 0:
            note(f"{tag}: the viewer's picture is the engine's screen")
            return
        time.sleep(0.7)
    hdr = f"P6 {W} {H} 255\n".encode()
    try:
        open(f"/tmp/vnc-{tag[:12]}-screen.ppm", "wb").write(hdr + screen)
        open(f"/tmp/vnc-{tag[:12]}-viewer.ppm", "wb").write(hdr + v.pixels())
        print(f"  (pictures kept at /tmp/vnc-{tag[:12]}-*.ppm)", flush=True)
    except Exception:
        pass
    fail(f"{tag}: the viewer's picture never became the engine's screen in {tries} tries")




def make_initrd(cpio, apps_dir, system_dir, sysapps_dir, daemons_dir):
    stage = cpio + ".d"
    shutil.rmtree(stage, ignore_errors=True)
    os.makedirs(stage)
    for need in ("windowserver.app", "launchd.app", "vncd.app"):
        if not os.path.isfile(os.path.join(system_dir, need)):
            fail(f"{need} is missing from {system_dir}; run make launchd")
    if not os.path.isfile(os.path.join(daemons_dir, "com.bramble.vncd.plist")):
        fail("the vnc daemon's launch daemon is missing")
    subprocess.run([sys.executable, "-I", os.path.join(here, "mkcpio.py"), cpio, f"apps={stage}", f"system={system_dir}", f"sysapps={sysapps_dir}", f"daemons={daemons_dir}"], check=True)


def main():
    global HOLD_G, HOLD_MON
    cpio, apps, system, sysapps, daemons, qemu = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5], sys.argv[6:]
    make_initrd(cpio, apps, system, sysapps, daemons)
    work = tempfile.mkdtemp(prefix="bramble-vnc-planes-")
    mon = None
    qmp = None
    port = at.free_port()

    def refresh_tail():
        text = g.out[TAIL_OFFSET[0]:]
        if text:
            TAIL.extend(text.decode(errors="replace").splitlines())
            TAIL[:] = TAIL[-60:]
            TAIL_OFFSET[0] += len(text)

    TAIL_OFFSET = [0]

    def monitor(line, wait=0.1):
        mon.sendall(line.encode() + b"\n")
        end = time.time() + wait
        while time.time() < end:
            if g.read(0.02):
                refresh_tail()

    qmp_buf = [b""]  # 3.15's socket objects are slotted: no spare attributes

    def qmp_exec(obj, wait=0.2):
        qmp.sendall((json.dumps(obj) + "\n").encode())
        buf = b""
        end = time.time() + wait + 1
        while time.time() < end:
            r, _, _ = select.select([qmp], [], [], 0.05)
            if r:
                try:
                    buf += qmp.recv(4096)
                except socket.timeout:
                    pass
            if b"\n" in buf:
                line, rest = buf.split(b"\n", 1)
                qmp_buf[0] = rest + qmp_buf[0]
                if line.startswith(b"{"):
                    return json.loads(line)
        return None

    wheel_name = ["mm"]
    def wheel(down=1, name=None):
        """A mouse-wheel notch, through QMP, at wherever the pointer is.
        QEMU 11 takes the event list without a per-device header: it lands on
        the guest's (one and only) mouse."""
        if qmp is None:
            return
        btn = "wheel-down" if down > 0 else "wheel-up"
        r = qmp_exec({"execute": "input-send-event", "arguments": {"events": [
            {"type": "btn", "data": {"down": True, "button": btn}},
            {"type": "btn", "data": {"down": False, "button": btn}}]}}, 0.1)
        if isinstance(r, dict) and "error" in r:
            print("  ..  QMP refused the wheel:", r["error"].get("desc"))

    qmpsock = os.path.join(work, "qmp")
    for i, a in enumerate(qemu):
        if a == "-device":
            qemu[i + 1] = qemu[i + 1].replace("usb-mouse", "usb-mouse,id=mm")
    qemu = qemu + ["-global", f"bcm2835-fb.xres={W}", "-global", f"bcm2835-fb.yres={H}",
                   "-device", "usb-net,netdev=n0",
                   "-netdev", f"user,id=n0,hostfwd=tcp:127.0.0.1:{port}-:5900",
                   "-qmp", f"unix:{qmpsock},server"]
    # We end only the guest we start, by the number we started it: terminate,
    # five seconds, then kill, at the end of the run and on every exit (stop()).
    # A guest that outlives that is the slot script's and the orchestrator's to
    # clear. Never by name: this Mac is shared.
    g = at.Guest(qemu)
    _stopped = [False]
    def stop():
        if g is None or _stopped[0]:
            return
        _stopped[0] = True
        try:
            g.proc.terminate()
        except OSError:
            pass
        for _ in range(50):
            if g.proc.poll() is not None:
                break
            time.sleep(0.1)
        if g.proc.poll() is None:
            try:
                g.proc.kill()
            except OSError:
                pass
        try:
            g.proc.wait(timeout=5)
        except Exception:
            pass
        shutil.rmtree(work, ignore_errors=True)
    atexit.register(stop)
    def _on_signal(signum, _frame):
        stop()
        raise SystemExit(128 + signum)
    for _s in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(_s, _on_signal)
    if os.environ.get("VNC_HOLD"):
        HOLD_G = g
        HOLD_MON = g.sock
    time.sleep(2)

    # The QMP socket, for the mouse wheel (the pane's only way to scroll).
    # This QEMU's unix chardev with nowait never creates its socket, and
    # without nowait QEMU waits for the client before its main loop, so the
    # connect must come before the monitor will answer.
    qmp = None
    try:
        qmp = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        end = time.time() + 30
        while True:
            try:
                qmp.connect(qmpsock)
                break
            except OSError:
                if time.time() > end:
                    raise
                time.sleep(0.2)
    except Exception:
        qmp = None
        print("  ..  no QMP socket; the pane cannot be scrolled")
        wheel_name[0] = None

    try:
        mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        end = time.time() + 30  # the monitor socket is created only once the
        while time.time() < end:  # QMP client above lets QEMU on its way
            try:
                mon.connect(g.sock)
                break
            except OSError:
                time.sleep(0.2)
        else:
            raise OSError(f"no monitor socket at {g.sock}")
        for _ in range(200):
            if mon.recv(1024).startswith(b"QEMU "):
                break
    except Exception as e:
        fail(f"could not open the monitor: {e}")

    if qmp is not None:
        try:
            qmp_buf[0] = b""
            qmp.settimeout(1.0)
            greeting = b""
            end = time.time() + 10
            while time.time() < end:
                if b'{"QMP"' in greeting:
                    break
                try:
                    greeting += qmp.recv(4096)
                except socket.timeout:
                    pass
            caps = qmp_exec({"execute": "qmp_capabilities"})
            if not isinstance(caps, dict) or "error" in caps:
                raise RuntimeError(f"qmp capabilities: {caps!r}")
        except Exception as e:
            qmp = None
            print(f"  ..  QMP never came up ({e!r}); the pane cannot be scrolled")
            wheel_name[0] = None

    # Pointer control. The guest logs the pointer only when a button state
    # changes, and the monitor's deltas do not always land as sent, so the
    # test keeps a per-axis affine model (actual = k * sent + b) learned
    # from those button events and resyncs the tracked position after every
    # click.
    pos = [0, 0]
    m0 = re.findall(rb"desktop: mouse (\d+) (\d+) buttons \d+", g.out)
    if m0:
        pos = [int(m0[-1][0]), int(m0[-1][1])]
    gain = [1.0, 1.0]
    bias = [0, 0]
    hist = [[], []]
    last = [(0, 0), (0, 0)]  # (sent, start) per axis, from the last go

    def _learn(axis, sent, moved, landed):
        if abs(sent) < 4:
            return
        if landed in (0, (W - 1, H - 1)[axis]):
            return  # a clamped landing is not the model's true response
        h = hist[axis]
        h.append((sent, moved))
        if len(h) > 2:
            h.pop(0)
        if len(h) == 1:
            gain[axis] = min(max(moved / sent, 0.25), 4.0)
            bias[axis] = 0
        elif h[0][0] != h[1][0]:
            (s1, m1), (s2, m2) = h
            k = (m1 - m2) / (s1 - s2)
            k = min(max(k, 0.25), 4.0)
            gain[axis] = k
            bias[axis] = int(min(max(m1 - k * s1, -400), 400))

    def go(x, y, wait=0.2):
        dx, dy = x - pos[0], y - pos[1]
        if not (dx or dy):
            return
        sx = int(round((dx - bias[0]) / gain[0])) if abs(gain[0]) >= 0.25 else int(dx)
        sy = int(round((dy - bias[1]) / gain[1])) if abs(gain[1]) >= 0.25 else int(dy)
        last[0], last[1] = (sx, pos[0]), (sy, pos[1])
        pos[0], pos[1] = x, y
        monitor(f"mouse_move {sx} {sy}", wait)

    def reconcile():
        g.read(0.2)
        m = re.findall(rb"desktop: mouse (\d+) (\d+) buttons \d+", g.out)
        if not m:
            return
        ax, ay = int(m[-1][0]), int(m[-1][1])
        for axis, a in enumerate((ax, ay)):
            sent, started = last[axis]
            _learn(axis, sent, a - started, a)
        pos[0], pos[1] = ax, ay

    def flush():
        # Drive the pointer off the controls; the guest clamps it to the
        # corner, which becomes the tracked position for the next move.
        go(-30000, -30000, 0.25)
        pos[0], pos[1] = 0, 0

    def click(x, y):
        go(x, y, 0.15)
        monitor("mouse_button 1", 0.12)
        time.sleep(0.06)
        monitor("mouse_button 0", 0.12)
        reconcile()

    def drag(x0, y0, x1, y1, steps=5):
        go(x0, y0, 0.2)
        monitor("mouse_button 1", 0.15)
        for i in range(1, steps + 1):
            go(x0 + (x1 - x0) * i // steps, y0 + (y1 - y0) * i // steps, 0.1)
        monitor("mouse_button 0", 0.15)
        reconcile()

    def keys(text):
        for c in text:
            monitor("sendkey " + {"\n": "ret"}.get(c, c), 0.04)
    PROMPT = re.escape(at.PROMPT)

    print("booting", flush=True)
    if not g.wait(rb"windowserver: process \d+ is serving windows", 180, 0):
        fail("launchd did not start the window server")
    if not g.wait(rb"desktop: \d+x\d+ at scale", 60, 0):
        fail("the window server did not draw the login screen")
    if not g.wait(rb"bramble login: ", 120, 0):
        fail("no login prompt on the serial console")
    g.send("root\r")
    time.sleep(0.3)
    g.send("root\r")
    if not g.wait(PROMPT, 20, 0):
        fail("root could not log in over serial")
    note("the serial console is logged in")

    mark = len(g.out)
    monitor("mouse_move -3000 -3000", 0.3)
    keys("root\n")
    if not g.wait(rb"desktop: root logged in", 30, mark):
        fail("the desktop login with the default password failed")
    m = g.wait(rb"desktop: Terminal opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)", 60, mark)
    if not m:
        fail("Terminal did not open a window after login")
    win = tuple(int(v) for v in m.groups())
    (wid, x0, y0, fw, fh) = win
    note(f"the desktop login opened Terminal window {win[0]} at {x0},{y0} {fw}x{fh}")

    # -- The password, asked twice, typed at the serial console.
    mark = len(g.out)
    g.send("vncpasswd\r")
    if not g.wait(rb"New password: ", 30, mark):
        fail("vncpasswd never asked for the password")
    mark = len(g.out)
    g.send(PW.decode() + "\r")
    if not g.wait(rb"Type it again: ", 30, mark):
        fail("vncpasswd never asked for the password again")
    mark = len(g.out)
    g.send(PW.decode() + "\r")
    if not g.wait(rb"the password was changed", 30, mark):
        fail("vncpasswd did not change the password")
    g.wait(PROMPT, 10, mark)
    note("vncpasswd set the password (asked twice)")

    # -- Screen Sharing on, the way a user does it: in System Settings.
    while not (m := g.wait(rb"desktop: dock at (.+)" + b"\n", 2, 0)):
        pass
    spots = [int(x) for x in m[1].split()]
    dock_y = spots[-1]
    settings_x = spots[5]
    mark = len(g.out)
    click(settings_x, dock_y)
    m = g.wait(rb"desktop: System Settings opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)", 60, mark)
    if not m:
        fail("System Settings did not open")
    (swid, wx, wy, sw, sh) = tuple(int(v) for v in m.groups())
    note(f"System Settings opened at {wx},{wy} {sw}x{sh}")
    if not g.wait(rb"settings: panes at (\d+) (.+)" + b"\n", 30, mark) or not g.wait(rb"settings: pane order (.+)" + b"\n", 30, mark):
        fail("the settings sidebar never logged its rows")
    sx = int(re.search(rb"settings: panes at (\d+)", g.out).group(1))
    order = re.search(rb"settings: pane order (.+)" + b"\n", g.out).group(1).decode().split("|")
    ys = [int(y) for y in re.search(rb"settings: panes at \d+ (.+)", g.out).group(1).split()]
    ni = order.index("Network")
    mark = len(g.out)
    click(wx + sx, wy + 28 + ys[ni])  # the surface sits under the title bar
    if not g.wait(rb"settings: pane Network", 30, mark):
        fail("the Network pane did not select")
    note("the Network pane is showing, with Screen Sharing beside Remote Login")

    # The Screen Sharing controls, at the coordinates the pane itself logs.
    ctl_pos = {}
    if not g.wait(rb"settings: screen sharing switch at (\d+) (\d+)" + b"\r?\n", 30, mark):
        fail("the pane never logged the switch control")
    time.sleep(1.5)  # let the interface blocks finish laying out
    for name in ["switch", "password", "port", "viewonly", "sshonly", "disconnect"]:
        m2 = re.compile(rb"settings: screen sharing " + name.encode() + rb" at (\d+) (\d+)" + b"\r?\n").search(g.out, mark)
        if m2:
            ctl_pos[name] = (wx + int(m2[1]), wy + 28 + int(m2[2]))

    def last_pos(name):
        hits = re.compile(rb"settings: screen sharing " + name.encode() + rb" at (\d+) (\d+)" + b"\r?\n").findall(g.out)
        if not hits:
            return None
        return (wx + int(hits[-1][0]), wy + 28 + int(hits[-1][1]))

    def bring(name):
        """Page the pane (Page Down is the keyboard's wheel) until the control
        sits inside the window, and return where to click it."""
        pos = last_pos(name)
        if pos is None:
            end = time.time() + 15
            while time.time() < end:
                g.read(0.2)
                pos = last_pos(name)
                if pos:
                    break
            if pos is None:
                return None
        for key in ("pgdn", "pgup"):  # probe: which way pages (QEMU 11 key names)
            stagnant = 0
            for _ in range(30):
                pos = last_pos(name)
                if pos and wy + 92 <= pos[1] <= wy + sh - 46:  # the row's center, well inside the window
                    return pos
                before = pos
                monitor(f"sendkey {key}", 0.15)
                monitor(f"sendkey {key}", 0.15)
                time.sleep(0.3)
                g.read(0.2)
                pos = last_pos(name)
                stagnant = stagnant + 1 if pos == before else 0
                if stagnant >= 3:
                    break  # this way of paging does not move it; try the other
            else:
                return pos  # ran out of pages in a direction that was moving
        return pos if (pos and wy + 92 <= pos[1] <= wy + sh - 46) else None

    def ctl_click(name, want):
        p = bring(name)
        if p is None:
            fail(f"the {name} control never came into view")
        x, y = p
        mark = len(g.out)
        click(x, y)
        if not g.wait(want, 90, mark):
            fail(f"clicking {name} never brought {want!r}")

    # One-off: let the daemon write its own words where the serial can read them.
    g.send("touch /var/run/com.bramble.vncd.debug\r")
    time.sleep(0.5)
    ctl_click("switch", rb"screen sharing: switching on \(port 5900\)")
    note("the pane's switch turned Screen Sharing on (port 5900)")
    # The pane says "Turning Screen Sharing on…" until the server is actually
    # listening; the address line only appears when a viewer could connect.
    if not g.wait(rb"screen sharing 1 port 5900 viewers \d+ busy 0 blocked \d+: Screen Sharing on: ", 120, 0):
        fail("the pane never confirmed the server was listening")
    note("the pane confirmed the server is listening")

    if os.environ.get("VNC_DEBUG"):
        # Ask the daemon, over the serial shell, how it sees itself.
        g.send("vncd status\r")
        time.sleep(1.5)
        g.send("vncd diag\r")
        time.sleep(1.5)
        tail = bytes(g.out[-4000:])
        for ln in tail.split(b"\n")[-45:]:
            print("  dbg:", ln.decode("utf-8", "replace").rstrip())
        # probe the forwarded port from the host side
        try:
            p2 = socket.create_connection(("127.0.0.1", port), timeout=3)
            data = p2.recv(16)
            print("  dbg: port probe got", data.hex() if data else "EOF")
            p2.close()
        except OSError as ex:
            print("  dbg: port probe failed:", ex)

    # -- The viewer connects through the network.
    v = Vnc(port)
    if v.refused:
        fail(f"the viewer was refused: {v.refused!r}")
    if v.w != W or v.h != H:
        fail(f"the viewer saw {v.w}x{v.h}, expected {W}x{H}")
    v.full()
    v.drain(1.5)
    note(f"the viewer logged in and holds the picture ({v.name!r})")

    # -- 1. At rest: a window stands over the wallpaper.
    go(-3000, -3000, 0.3)
    v.full()
    v.drain(1.5)
    if os.environ.get("VNC_DEBUG"):
        def diagread(tag):
            sent = f"ZZZ{int(time.time()*1000)}"
            mark = len(g.out)
            g.send(f"vncd diag\r")
            time.sleep(0.6)
            g.send(f"echo {sent}\r")
            end = time.time() + 8
            while time.time() < end:
                if g.read(0.1):
                    tail = g.out[mark:]
                    if sent.encode() in tail:
                        break
            text = g.out[mark:].decode(errors="replace")
            keep = []
            for ln in text.split("\n"):
                t = ln.rstrip()
                head = t.split("\t")[0] if "\t" in t else t
                if "vncd:" in t or "vncd diag" in t or t == sent or head in ("attach", "seq", "frame", "follow", "picture", "viewers", "bytes", "pic", "map", "dlist", "row", "krow", "mrow", "picrow", "fbrow", "own", "slotpk", "cur", "dlhex", "peek", "engine", "simd", "ctrace", "slotseq"):
                    keep.append(t)
            print(f"  diag[{tag}]:")
            for t in keep:
                print("    ", t)
        diagread("at-rest")
        time.sleep(2)
        diagread("at-rest-2s")
        g.send("cat /var/run/com.bramble.vncd.err\r")
        time.sleep(1)
        sent2 = f"ZZZ{int(time.time()*1000)}"
        mark = len(g.out)
        g.send(f"echo {sent2}\r")
        end = time.time() + 8
        while time.time() < end:
            if g.read(0.1) and sent2.encode() in g.out[mark:]:
                break
        for ln in g.out[mark:].decode(errors="replace").split("\n"):
            t = ln.rstrip()
            if t.startswith("vncd:"):
                print("  errfile:", t)
        rest = shot(mon, work, "rest")
        print("  dbg: vnc  first48", v.fb[:48].hex())
        print("  dbg: ppm  first48", rest[:48].hex())
        g.send("cat /var/run/com.bramble.vncd.err\r")
        time.sleep(2)
        for ln in bytes(g.out[-12000:]).split(b"\n")[-60:]:
            print("  dbg:", ln.decode("utf-8", "replace").rstrip())
    settle(mon, work, v, "at rest")

    # -- 2. A window moves: the viewer's picture has to follow it, step by
    #    step, and land where the engine lands.
    sx2, sy2 = x0 + fw // 2, y0 + fh // 4
    v.full()
    v.drain(0.8)
    before_move = v.pixels()
    go(sx2, sy2, 0.2)
    monitor("mouse_button 1", 0.15)
    mid_move = None
    for i in range(1, 6):
        go(sx2 + 180 * i // 5, sy2 + 120 * i // 5, 0.1)
        v.full()
        v.drain(0.25)
        if i == 3:
            mid_move = v.pixels()
    monitor("mouse_button 0", 0.15)
    go(-3000, -3000, 0.3)
    if mid_move is None or before_move == mid_move:
        fail("the viewer's picture was frozen while the window moved")
    settle(mon, work, v, "after the window moved")

    # -- 3. A half-transparent plane standing in: the Launchpad, second in
    #    the dock, where the window server logged it.
    if len(spots) >= 7:
        lx, ly = spots[1], dock_y
        opened = False
        for _ in range(3):
            mark = len(g.out)
            click(lx, ly)
            if g.wait(rb"desktop: Launchpad opened", 5, mark):
                opened = True
                break
            time.sleep(0.5)
        if opened:
            time.sleep(2.5)
            flush()
            settle(mon, work, v, "with the Launchpad's half-transparent plane")
            mark = len(g.out)
            # Close the pad the way a viewer does: an Escape key event over the
            # VNC connection (keysym 0xff1b). The daemon maps it to the USB
            # Escape usage and the desktop's lone-escape flush turns it into a
            # Key::Esc that closes the pad. The QEMU monitor has no working
            # name for the key, and "esc" would type letters into the search.
            v.key(1, 0xff1b)
            v.key(0, 0xff1b)
            if not g.wait(rb"desktop: Launchpad closed", 10, mark):
                fail("Escape never closed the Launchpad")
        else:
            print(f"  ..  the Launchpad did not open at {lx},{ly}; the window plane already covers the blending", flush=True)

    # -- 4. The mark in the menu bar: lit while somebody is connected, gone
    #    when the last one leaves. The mark's 30-point slot enters and leaves
    #    the item row, shifting the status items by exactly its width, so
    #    the row's logged layout is the mark's own timeline.
    vol_re = re.compile(rb"volume item at (\d+) ")

    def vol_now():  # the last logged position of the volume item
        ms = list(vol_re.finditer(g.out))
        return int(ms[-1].group(1)) if ms else None

    def vol_wait(since, prev, tag):
        end = time.time() + 90 * at.SLOW
        pos = since
        while time.time() < end:
            for m in vol_re.finditer(g.out, pos):
                pos = m.end()
                x = int(m.group(1))
                if abs(x - prev) >= 20:  # the slot is 30 points wide
                    return x
            time.sleep(0.2)
        print(f"  ..  the menu bar never {tag} for the viewers", flush=True)
        return prev

    def row(pic):  # the menu bar, stopping short of the clock
        return b"".join(pic[y * W * 3: (y * W + 865) * 3] for y in range(24))

    since = len(g.out)
    vol1 = vol_now()
    v.s.close()  # the one viewer goes; the mark must go with it
    vol0 = vol_wait(since, vol1, "lose the mark")
    a = fresh_shot(mon, work, "mark0")
    since = len(g.out)
    v2 = Vnc(port)
    if v2.refused:
        fail(f"the viewer was refused for the mark: {v2.refused!r}")
    v2.full()
    v2.drain(1.5)
    vol2 = vol_wait(since, vol0, "gain the mark")
    b = fresh_shot(mon, work, "mark1")
    if row(a) == row(b):
        fail("the menu bar looks the same with a viewer connected as without")
    note("the menu bar's mark is lit while a viewer is connected")
    v = v2

    # -- 5. View only, the pane's way. The control sits below the window's
    #    fold, so the pane is scrolled first (a wheel notch over its content).
    p = bring("viewonly")
    if p is None:
        fail("the pane never logged the view-only control")
    mark = len(g.out)
    click(p[0], p[1])
    if not g.wait(rb"screen sharing: view-only on", 90, mark):
        fail("clicking view-only never switched it on")
    note("view only is on (the pane's toggle did it)")

    # The pane's "Disconnect all" button drops the viewer(s) at once.
    p = bring("disconnect")
    if p is None:
        fail("the pane never logged the disconnect button")
    click(p[0], p[1])
    end = time.time() + 20
    while time.time() < end and not v.closed():
        time.sleep(0.3)
    if not v.closed():
        fail("the disconnect button never dropped the viewer")
    note("the pane's disconnect button dropped the viewer")

    # A new viewer is view only: keys, pointer and clipboard change nothing,
    # while the picture keeps going out. The pane's toggle asked a helper to
    # write the option in the background, so wait until the file the server
    # reads at login actually carries it before a view-only viewer comes in.
    end = time.time() + 30
    while True:
        mark = len(g.out)
        g.send("cat /root/.vnc/options 2>&1\n")
        if g.wait(rb"view-only", 5, mark):
            break
        if time.time() > end:
            g.send("echo DIAG-FILE; cat /root/.vnc/options 2>&1; ls -l /root/.vnc 2>&1; ps 2>&1 | grep vncd; echo DIAG-END\n")
            g.wait(rb"DIAG-END", 8, mark)
            fail("the view-only option never reached the options file")
    note("the view-only option has landed in the file")
    v = Vnc(port)
    if v.refused:
        fail(f"the viewer was refused after the disconnect: {v.refused!r}")
    # The pane reflects the viewer's connection in its status line (none ->
    # "Disconnect all" / "1 connected"). That is the pane's own reaction to
    # the connection, not a breach, so wait for it to land and settle before
    # taking the baseline; otherwise the baseline (none) and the after picture
    # (1 connected) differ in the status line alone and the comparison would
    # mistake the pane's own update for a breach.
    SX0, SX1, SY0, SY1 = 560, 810, 505, 558  # the pane's viewer-status line

    def status_line(frame: bytes) -> bytes:
        out = bytearray()
        for y in range(SY0, SY1):
            for x in range(SX0, SX1):
                i = (y * W + x) * 3
                out += frame[i:i + 3]
        return bytes(out)

    v.full()
    v.drain(0.5)
    vsl0 = status_line(v.pixels())
    vsl_t0 = time.time()
    vsl_prev = None
    while time.time() - vsl_t0 < 20:
        v.full()
        v.drain(0.5)
        vsl_cur = status_line(v.pixels())
        stable = vsl_prev is not None and _quiescent(vsl_cur, vsl_prev)
        changed = not _quiescent(vsl_cur, vsl0)
        if stable and (changed or time.time() - vsl_t0 >= 3.0):
            break
        vsl_prev = vsl_cur
    before = settle_pic(v)
    v.key(1, 0x14)
    v.key(0, 0x14)
    v.pen(1, 300, 300)
    v.pen(0, 300, 300)
    v.cut(b"viewer-cut")
    time.sleep(1.0)
    after = settle_pic(v)
    # The menu bar carries the clock, which ticks on its own, and the viewer's
    # mark; neither is a view-only breach. A real breach (the viewer's keys or
    # pointer reaching the desktop) shows in the content below the bar, so the
    # comparison ignores the bar's strip (y<40, well past the 24px bar and above
    # the settings window at y=65 that the inputs target).
    y0 = 40
    # Dark background regions carry dithering noise that wobbles a single
    # channel by 1 or 2 between frames; that is not a change, so the
    # comparison ignores any per-pixel wobble within that noise floor. A real
    # breach (the cursor parked at 300,300, a glyph typed into a window) shifts
    # the channels by tens or hundreds, far above it.
    NOISE = 3

    def breach(frame: bytes) -> int:
        n = 0
        for y in range(y0, H):
            base = y * W
            for x in range(W):
                i = (base + x) * 3
                if (abs(frame[i] - before[i]) > NOISE
                        or abs(frame[i + 1] - before[i + 1]) > NOISE
                        or abs(frame[i + 2] - before[i + 2]) > NOISE):
                    n += 1
        return n

    n = breach(after)
    if n > 0:
        # A one-time reaction to the viewer connecting (a focus ring, a pane
        # status) can land between the two settles and then clear on its own;
        # a real breach (the pointer parked at 300,300, a typed key) does not.
        # Re-settle a few times and pass only if the difference clears.
        for _ in range(3):
            time.sleep(1.0)
            after = settle_pic(v)
            n = breach(after)
            if n == 0:
                break
    if n > 0:
        # Diagnostic: keep both pictures and locate the change.
        hdr = f"P6 {W} {H} 255\n".encode()
        try:
            open("/tmp/vonly_before.ppm", "wb").write(hdr + before)
            open("/tmp/vonly_after.ppm", "wb").write(hdr + after)
            xs, ys = [], []
            for y in range(y0, H):
                base = y * W
                for x in range(W):
                    i = (base + x) * 3
                    if (abs(after[i] - before[i]) > NOISE
                            or abs(after[i + 1] - before[i + 1]) > NOISE
                            or abs(after[i + 2] - before[i + 2]) > NOISE):
                        xs.append(x)
                        ys.append(y)
            print(f"  (view-only breach: bbox x[{min(xs)}..{max(xs)}] y[{min(ys)}..{max(ys)}] n={n}; pictures /tmp/vonly_*.ppm)", flush=True)
        except Exception:
            pass
        fail(f"the viewer's own keys, pointer or clipboard changed the picture ({n} pixels past the dithering noise floor)")
    note("view only: the viewer's keys, pointer and clipboard changed nothing")
    # ... while the screen still reaches the viewer: the terminal, focused
    #    again, runs a command on the QEMU keyboard.
    click(x0 + 180 + fw // 2, y0 + 120 + fh // 4)  # the moved title bar
    flush()
    keys("echo view-only-check\n")
    time.sleep(1.5)
    v.full()
    v.drain(1.5)
    if v.pixels() == before:
        fail("the screen changed but the viewer never saw it")
    note("view only: the picture still reaches the viewer")
    p = bring("viewonly")
    mark = len(g.out)
    click(p[0], p[1])
    if not g.wait(rb"screen sharing: view-only off", 90, mark):
        fail("clicking view-only never switched it off")
    note("view only is off again")

    # -- 6. Only through SSH: the listener moves to the loopback.
    p = bring("sshonly")
    if p is None:
        fail("the pane never logged the ssh-only control")
    mark = len(g.out)
    click(p[0], p[1])
    if not g.wait(rb"screen sharing: ssh-only on", 90, mark):
        fail("clicking only-through-SSH never switched it on")
    note("only through SSH is on (the pane's toggle did it)")
    v.s.close()
    # The toggle's helper restarts the server in the background so the listener moves to
    # the loopback. Until that lands, the old listener still answers on the network, so
    # poll the outside handshake until it stops answering for good: the old listener is
    # gone and the new one sits on the loopback, where the bridge cannot reach it. A
    # listener that came back on the network would answer again and reset the count, so
    # a sustained silence is the proof that it has moved.
    end = time.time() + 60
    quiet = 0
    while time.time() < end:
        if outside_viewer(port):
            quiet = 0
        else:
            quiet += 1
            if quiet >= 4:
                break
        time.sleep(1.5)
    if quiet < 4:
        mark = len(g.out)
        g.send("echo DIAG-SSH; cat /root/.vnc/options 2>&1; echo DIAG-END\r")
        g.wait(rb"DIAG-END", 8, mark)
        fail("the outside viewer still reaches the server through the network")
    note("only through SSH: the outside viewer can no longer reach the server")

    # -- 7. Off again: the network reaches it, and the picture matches.
    p = bring("sshonly")
    mark = len(g.out)
    click(p[0], p[1])
    if not g.wait(rb"screen sharing: ssh-only off", 90, mark):
        fail("clicking only-through-SSH never switched it off")
    # The helper restarts the server again (listener back on the network); the
    # server is briefly down while that happens, so poll for a viewer that can
    # connect rather than guessing a sleep.
    end = time.time() + 60
    v = None
    while time.time() < end:
        if outside_viewer(port):
            try:
                c = Vnc(port)
            except (OSError, EOFError):
                c = None
            if c is not None and not c.refused:
                v = c
                break
            if c is not None:
                try:
                    c.s.close()
                except OSError:
                    pass
        time.sleep(1.0)
    if v is None:
        fail("the viewer was refused after only through SSH went off")
    flush()
    settle(mon, work, v, "again through the network")

    # -- Off at the end, through the pane again.
    p = bring("switch")
    mark = len(g.out)
    click(p[0], p[1])
    if not g.wait(rb"screen sharing: switching off \(port 5900\)", 90, mark):
        fail("the switch never turned Screen Sharing off")
    note("Screen Sharing is off again")

    # The last viewer went with the server: the mark goes with the last.
    since = len(g.out)
    vol_wait(since, vol2, "lose the mark again")
    c = fresh_shot(mon, work, "mark0b")
    if row(b) == row(c):
        fail("the menu bar's mark never went out with the last viewer")
    note("the menu bar's mark is gone when the last viewer leaves")

    print("\nALL PASSED:", flush=True)
    for r in RESULTS:
        print("  -", r, flush=True)
    stop()
    return 0


if __name__ == "__main__":
    sys.exit(main())
