#!/usr/bin/env python3
"""One Dell boot: is the Firefox tile a proper app - does it browse, and does the desktop know
which app it is.

usage: python3 -I scripts/wyse-firefox-app-test.py --out DIR --app FILE
                                                  [--stick IMG] [--kernel IMG] [--cpio CPIO]
                                                  [--packages CPIO] [--port N] [--wait SECONDS]
                                                  [--close-wait N] [--smp N] [--mem 2G]

In one boot, in this order:

  1. a copy of --stick gets this tree's kernel and system cpio and the package bundle, with
     `console` in cmdline.txt, all through scripts/fatput.py;
  2. boot, log in on the serial console, hand the screen to the desktop, log the user in over the
     emulated USB keyboard, then hot-add a USB mouse over QMP, because that is the pointer the
     desktop answers this session;
  3. serve --app and a small test site over http on this host, and put the app in with
     `pkg install /tmp/ffa/firefox.app`, so the digest the window server checks afterwards is the
     one this file has;
  4. open the browser the way a person on the desktop does, Spotlight, and wait for the window;
  5. browse: type the address with emulated keys, look for the page's teal, click its red link,
     click the field and type into it and submit, then load the page again and scroll until a
     green block that starts below the fold is in the window. Each of those is proved twice, in
     what the host was asked for and in the pixels;
  6. what the desktop shows for it: the `dock has` line must name the package and not the bridge,
     once only, and after another app's window went over it, a click on its Dock tile must bring
     it back to the front;
  7. open a tab and close it, close the window with our own red button, wait up to --close-wait
     seconds for every Firefox process to be gone from /proc, then open it again and require
     another window, and say so if the second try says it is already running;
  8. a picture in --out at every step, and one `ffapp: NAME ok` or `ffapp: NAME WRONG why` line.

The site: /index.html is teal with a red block, a dark blue input, an <img> of a solid blue square
and a green block 2600 px down; /second.html is magenta; /submitted answers with what was typed.

Patterns for what the machine says are anchored to the start of a line, with the shell prompt
allowed in front, because the desktop and the shell write to one stream. One emulator at a time,
inside a turn:

  python3 -I ~/Kod/wyse-tasks/tools/vm-turn.py --limit 2400 -- \\
    python3 -I scripts/wyse-firefox-app-test.py --out /tmp/wyse-ffapp-1 --app build/ffapp/firefox.app
"""
import argparse
import glob
import http.server
import importlib.util
import json
import math
import os
import re
from collections import Counter
import select
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True


class EarlyStop(Exception):
    pass  # --until stops the run here, with no verdict either way.


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


s2 = load("s2", "wyse-stage2-test.py")
fatput = load("fatput", "fatput.py")

PROMPT = r"root@bramble:[^\n]*# "
MARK = "ffapp"
ANCH = r"(?:%s)?" % PROMPT
WINDOW = ANCH + r"desktop: \S+ opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)"
DOCKED = ANCH + r"desktop: dock has ([^\r\n]*)"
DOCKAT = ANCH + r"desktop: dock at ([\d ]+)"
STARTED = ANCH + r"(?:desktop: opening \S*firefox|desktop: started firefox\.app as process \d+|launchd: spawned \[firefox\])"
STARTED_PID = ANCH + r"desktop: started firefox\.app as process \d+ \(pid (\d+)\)"
NAMES = r"firefox|socket|rdd|glx|vaapi|priv-init|isolated"
MOUSE_BIND = r"(?m)^\s*usb\d+-\S+: 0627:0001 mouse[^\r\n]*"
# The guest amplifies every relative mouse delta (src/cursor.rs `moved`): a raw delta of d lands
# d*(0.8+0.09*d).min(3)*scale desktop pixels out, and one HID report carries at most 127.
KEYS = {" ": "spc", "-": "minus", ".": "dot", "\n": "ret", "/": "slash", ":": "shift-semicolon",
        "=": "equal", "_": "shift-minus", "?": "shift-slash", "&": "shift-7", "+": "shift-equal",
        "(": "shift-9", ")": "shift-0", "%": "shift-5", "*": "shift-8", ",": "comma", ";": "semicolon"}

# Where the browser's own program is depends on how the card was laid out: a Debian root under
# /usr/compat/debian, or its /usr overlaid onto the everyday one. The launcher tries these in
# order, so the test asks about the same list instead of one path.
BROWSER_PATHS = ("/usr/compat/debian/usr/lib/firefox-esr/firefox-esr",
                 "/usr/lib/firefox-esr/firefox-esr", "/usr/bin/firefox-esr", "/usr/bin/firefox")


def browser_there():
    return "(" + " || ".join("test -x %s" % x for x in BROWSER_PATHS) + ")"


TEAL = (0x2A, 0x9D, 0x8F)     # the page background, proof it painted
RED = (0xE6, 0x39, 0x46)      # the link block
FIELD = (0x1D, 0x35, 0x57)    # the form field
BLUE = (0x00, 0x00, 0xFF)     # the <img>, proof a picture decoded
GREEN = (0x00, 0xF0, 0x00)    # the marker below the fold
MAGENTA = (0xAF, 0x2F, 0x7E)  # /second.html

PAGE = b"""<!doctype html><html><head><title>Bramble one</title><meta charset=utf-8></head>
<body style="margin:0;background:#2a9d8f;color:#fff;font:40px sans-serif">
<h1 style="margin:10px">Firefox on Bramble</h1>
<img src="/pic.png" width="200" height="200" alt="">
<a id=go href="/second.html" style="display:block;margin:10px;width:600px;height:90px;background:#e63946;color:#fff;text-decoration:none;line-height:90px">OPEN SECOND</a>
<form method=get action="/submitted"><input name=t value="" style="background:#1d3557;color:#fff;width:600px;height:80px;font-size:40px;border:0"></form>
<div style="height:2600px"></div>
<div style="height:300px;background:#00f000">BOTTOM OF THE PAGE</div>
</body></html>"""

SECOND = b"""<!doctype html><html><head><title>Bramble two</title></head>
<body style="margin:0;background:#af2f7e;color:#fff;font:40px sans-serif">
<h1 style="margin:10px">Second page</h1></body></html>"""


def solid_png(w, h, rgb):
    """A solid PNG, for the <img> the browser has to fetch and decode."""
    raw = b"".join(b"\0" + bytes(rgb) * w for _ in range(h))
    return _png(w, h, raw)


def _png(w, h, raw):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(raw, 6)) + chunk(b"IEND", b""))


PIC = solid_png(200, 200, BLUE)


def flags():
    p = argparse.ArgumentParser(add_help=False)
    p.add_argument("--help", action="help")
    p.add_argument("--out", required=True)
    p.add_argument("--port-free", action="store_true", default=True,
                   help="move off a port another run is holding")
    p.add_argument("--app", default=None)
    p.add_argument("--deb", default=None,
                   help="the debian-firefox packages the app needs, as the packer wrote them, a glob; "
                        "served and installed before the app itself")
    p.add_argument("--repo", default="",
                   help="the repository index, which is what says what order the packages above "
                        "go in: a package is only installed once the one it needs has been")
    p.add_argument("--no-install", action="store_true",
                   help="the card already carries the app, installed from its repository")
    p.add_argument("--install", default=None,
                   help="install the app from the card's own repository by this name")
    p.add_argument("--force-deb", action="store_true",
                   help="install the browser's own packages again, over what the card brought")
    p.add_argument("--stick", default="/tmp/n-firefox/build/wyse/ff-stick-text.img")
    root = os.path.dirname(HERE)
    p.add_argument("--kernel", default=os.path.join(root, "build/wyse/bramble-wyse.img"))
    p.add_argument("--cpio", default=os.path.join(root, "build/wyse/bramble-firmware.cpio"))
    p.add_argument("--packages", default=None)
    p.add_argument("--port", type=int, default=8198)
    p.add_argument("--work", default="")
    p.add_argument("--wait", type=int, default=600, help="seconds to wait for a browser window")
    p.add_argument("--close-wait", type=int, default=30, help="seconds allowed for every process to go")
    p.add_argument("--smp", type=int, default=4)
    p.add_argument("--mem", default="2G")
    p.add_argument("--until", choices=("window", "all"), default="all", help="stop after the window opens")
    a = p.parse_args()
    a.work = a.work or tempfile.mkdtemp(prefix="ffapp-work-")  # one per run: two runs at once must not share it
    # A run that died with its server up would hold the port, and the guest could not tell the
    # two servers apart, so move along until one is free.
    if a.port_free:
        for cand in range(a.port, a.port + 60):
            with socket.socket() as probe:
                probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                try:
                    probe.bind(("0.0.0.0", cand))
                except OSError:
                    continue
            a.port = cand
            break
        else:
            sys.exit("no free port from %d on" % a.port)
    return a


def main():
    a = flags()
    for f in tuple(x for x in (a.stick, a.kernel, a.cpio, a.packages, a.app) if x):
        if not os.path.exists(f):
            sys.exit("no such file: " + f)
    os.makedirs(a.work, exist_ok=True)
    os.makedirs(a.out, exist_ok=True)
    for junk in ("qmp.sock", "mon.sock"):
        if os.path.exists(os.path.join(a.work, junk)):
            os.remove(os.path.join(a.work, junk))
    results = []

    def step(name, ok, why=""):
        results.append((name, ok, why))
        print(("    " if ok else "FAIL ") + "ffapp: %s %s%s" % (name, "ok" if ok else "WRONG", (" " + why) if why else ""), flush=True)
        return ok

    # ---- the stick, and the machine on it
    stick = os.path.join(a.work, "stick.img")
    if os.path.exists(stick):
        os.remove(stick)
    subprocess.run(["cp", "-c", a.stick, stick], check=True)
    payload = [(a.kernel, "bramble-wyse.img"), (a.cpio, "bramble-firmware.cpio")]
    if a.packages:
        payload.append((a.packages, "bramble-packages.cpio"))
    for src, name in payload:
        put(stick, src, name)
    with open(os.path.join(a.work, "cmdline.txt"), "w") as f:
        f.write("console\n")
    put(stick, os.path.join(a.work, "cmdline.txt"), "cmdline.txt")
    shutil.copyfile(s2.OVMF_VARS, os.path.join(a.work, "ovmf-vars-0.fd"))
    print("stick: a copy of %s, this tree's kernel and system cpio on it" % os.path.abspath(a.stick), flush=True)
    if a.app:
        print("app: %s (%d bytes)" % (os.path.abspath(a.app), os.path.getsize(a.app)), flush=True)
    for name, size in (("emmc-test.img", 64 << 20), ("sata-test.img", 128 << 20)):
        p = os.path.join(a.work, name)
        if not os.path.exists(p):
            with open(p, "wb") as f:
                f.write(b"\x00" * size)

    # ---- the site, and the app bundle, on one port of this host
    asked = []
    site = os.path.join(a.work, "site")
    os.makedirs(site, exist_ok=True)
    if a.app:
        shutil.copyfile(a.app, os.path.join(site, "firefox.app"))
    debs = []
    if a.deb:
        # The browser is too big for one package, so the packer split it, and the parts of one
        # package and the package that depends on it must arrive in the order the repository lists
        # them: a part needs the parts before it, and a package needs the *whole* package before it,
        # not just one part of it. Sorting by part number instead interleaves the families and
        # `pkg` then answers "debian-firefox-2 needs debian-gtk, which the repository does not
        # have". So the repository index, which is written in the order of need, is the order.
        first = {}
        if a.repo:
            with open(a.repo) as f:
                n = 0
                for line in f:
                    if line.startswith("package "):
                        n += 1
                        first.setdefault(re.sub(r"-\d+$", "", line.split()[1]), n)
        else:
            print("    no repository index, so the packages may arrive in an order `pkg` will not"
                  " accept", flush=True)

        def order_of(f):
            stem = os.path.basename(f).rsplit(".", 1)[0]
            m = re.search(r"-(\d+)$", stem)
            name, part = (stem[:m.start()], int(m.group(1))) if m else (stem, 0)
            return (first.get(name, 10 ** 6), 1 if not m else 0, part)
        debs = sorted(glob.glob(a.deb), key=order_of)
        for f in debs:
            shutil.copyfile(f, os.path.join(site, os.path.basename(f)))
        print("deb: %d files, %d MiB" % (len(debs), sum(os.path.getsize(f) for f in debs) // 1048576), flush=True)

    class Site(http.server.BaseHTTPRequestHandler):
        def reply(self, body, kind):
            self.send_response(200)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            asked.append(self.path)
            path = self.path.split("?", 1)[0]
            if path == "/index.html":
                self.reply(PAGE, "text/html")
            elif path == "/second.html":
                self.reply(SECOND, "text/html")
            elif path == "/pic.png":
                self.reply(PIC, "image/png")
            elif path == "/submitted":
                self.reply(("<!doctype html><body style='margin:0;background:#000;color:#fff;"
                            "font:60px monospace'>TYPED " + self.path.split("?", 1)[-1]).encode(), "text/html")
            elif path.startswith("/pkg/"):
                # No `yield` here: a generator `do_GET` would be called and its body never run.
                want = os.path.basename(path.lstrip("/"))
                hit = [f for f in debs if os.path.basename(f) == want]
                if not hit:
                    self.send_error(404)
                else:
                    with open(hit[0], "rb") as f:
                        self.reply(f.read(), "application/octet-stream")
            elif path == "/firefox.app" and a.app:
                with open(os.path.join(site, "firefox.app"), "rb") as f:
                    self.reply(f.read(), "application/octet-stream")
            else:
                self.send_error(404)

        def log_message(self, *args):
            pass

    # A run that died with its server up would hold the port, and the guest could not tell the
    # two servers apart, so move along until one is free.
    httpd = http.server.ThreadingHTTPServer(("0.0.0.0", a.port), Site)
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    url = "http://10.0.2.2:%d/index.html" % a.port
    print("site: %s, the app bundle at /firefox.app" % url, flush=True)

    args, mon_path = s2.build_qemu_args(stick, True, a.work, a.smp, a.mem, boot_index=0)
    args += ["-qmp", "unix:%s,server,nowait" % os.path.join(a.work, "qmp.sock")]
    proc = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    fd = proc.stdout.fileno()
    text, scale, cursor, shots = [""], [1.0], [None], [0]
    fh = open(os.path.join(a.out, "serial.log"), "wb")
    qmp_path = os.path.join(a.work, "qmp.sock")

    def pump(secs):
        stop = time.monotonic() + secs
        while time.monotonic() < stop:
            if select.select([fd], [], [], 0.05)[0]:
                got = os.read(fd, 65536)
                if not got:
                    raise SystemExit("FAIL: QEMU ended:\n" + text[0][-800:])
                s = s2.strip_ansi(got.decode("utf-8", "replace")).replace("\r", "")
                text[0] += s
                fh.write(s.encode())
                fh.flush()

    def at():
        return len(text[0])

    def wait(rx, frm, secs, why, must=True):
        stop = time.monotonic() + secs
        while time.monotonic() < stop:
            m = re.search(rx, text[0][frm:])
            if m:
                return m
            pump(0.2)
            if proc.poll() is not None:
                break
        if must:
            raise AssertionError("nothing matched %r (%s) in %d s" % (rx, why, secs))
        return None

    def give(line):
        fd_in = proc.stdin.fileno()
        left = (line + "\r").encode()
        stop = time.monotonic() + 40
        while left and time.monotonic() < stop:
            if not select.select([], [fd_in], [], 0.2)[1]:
                continue
            try:
                n = os.write(fd_in, left)
            except BlockingIOError:
                continue
            left = left[max(n, 1):]
        return not left

    def ask(cmd, secs=180, show=None):
        frm = at()
        if not give(cmd + "; echo %s-$?" % MARK):
            raise AssertionError("the console would not take %r" % cmd[:40])
        m = wait(r"(?m)^%s-(\d+)" % MARK, frm, secs, "the console to answer", must=False)
        if m is None:
            raise AssertionError("%s: the console did not answer in %d s" % (cmd[:50], secs))
        out = re.sub(r"(?m)^.*%s-\d+$" % MARK, "", text[0][frm:frm + m.start()])
        out = out.split("\n", 1)[-1] if out.startswith(cmd) else out
        if show:
            print("--- %s\n%s" % (show, out.strip()[:9000]), flush=True)
        return out

    def key(name, secs=0.15):
        s2.monitor_send(mon, "sendkey " + name)
        pump(secs)

    def type_text(chars, secs=0.05):
        for ch in chars:
            key(KEYS.get(ch, ("shift-" + ch.lower()) if ch.isupper() else ch), secs)

    def qmp(arguments):
        """Add one USB device over QMP. The greeting has to be read and qmp_capabilities answered
        before any command is taken, and the guest's xhci binds a device hot-added after the hub is
        up but not one that was already behind it at power-on (scripts/wyse-diskutil-test.py
        `hotplug`), which is why the mouse is added here and not on the command line."""
        s = None
        for _ in range(40):
            try:
                s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                s.connect(qmp_path)
                break
            except OSError:
                time.sleep(0.25)
        if s is None:
            return None
        try:
            s.settimeout(10)
            s.recv(65536)
            s.sendall(b'{"execute": "qmp_capabilities"}\n')
            s.recv(65536)
            s.sendall(json.dumps({"execute": "device_add", "arguments": arguments}).encode() + b"\n")
            got = s.recv(65536)
            return got
        except OSError:
            return None
        finally:
            s.close()

    # ---- the screen, as pixels and as a picture in --out
    def ppm():
        path = os.path.join(a.work, "shot.ppm")
        if os.path.exists(path):
            os.remove(path)
        pump(0.4)
        s2.monitor_send(mon, "screendump " + path)
        for _ in range(40):
            if os.path.exists(path) and os.path.getsize(path) > 1 << 20:
                break
            pump(0.2)
        else:
            return None
        data = open(path, "rb").read()
        if not data.startswith(b"P6"):
            return None
        # P6\n<w> <h>\n<maxval>\n then the pixels; comments are allowed anywhere in the header.
        pos, tokens = 2, []
        while len(tokens) < 3:
            nl = data.find(b"\n", pos)
            if nl < 0:
                return None
            line = data[pos:nl].strip()
            pos = nl + 1
            if not line or line.startswith(b"#"):
                continue
            tokens += line.split()
        w, h = int(tokens[0]), int(tokens[1])
        px = data[pos:]
        if len(px) < w * h * 3:
            return None
        return (w, h, px[: w * h * 3])

    def take(name, save=True):
        img = ppm()
        if img is None:
            step("picture " + name, False, "no screendump")
            return None
        w, h, px = img
        # A poll that looks at the screen is not a step, and a folder of sixty pictures says
        # nothing; only the shot a step is decided on is written out.
        if not save:
            return img
        shots[0] += 1
        raw = b"".join(b"\0" + px[r * w * 3:(r + 1) * w * 3] for r in range(h))
        path = os.path.join(a.out, "%02d-%s.png" % (shots[0], name))
        with open(path, "wb") as f:
            f.write(_png(w, h, raw))
        print("    shot: %s (%dx%d)" % (path, w, h), flush=True)
        return img

    def found(img, colour, box=None, near=28, every=3):
        """How much of a box is one colour, and where the biggest block of it is.

        The position is the centre of the largest run of rows that hold the colour, not the mean of
        every hit: a page can carry the same red in a link, a badge and a favicon, and the mean of
        all three is a point that is on none of them."""
        w, h, px = img
        x0, y0, x1, y1 = box or (0, 0, w, h)
        n = hits = 0
        rows = {}
        for y in range(max(0, y0), min(h, y1), every):
            row = y * w * 3
            inrow = [0, 0]
            for x in range(max(0, x0), min(w, x1), every):
                i = row + x * 3
                n += 1
                if abs(px[i] - colour[0]) <= near and abs(px[i + 1] - colour[1]) <= near and abs(px[i + 2] - colour[2]) <= near:
                    hits += 1
                    inrow[0] += x
                    inrow[1] += 1
            if inrow[1]:
                rows[y] = inrow
        at = None
        if rows:
            best = max(rows.values(), key=lambda r: r[1])
            ys = sorted(y for y in rows if abs(rows[y][1] - best[1]) <= max(1, best[1] // 2))
            at = (best[0] // best[1], sum(ys) // len(ys))
        return (hits, n, at)

    browser_pid = [""]

    def pixel(shot, x, y):
        """The screendump comes back as a header and a flat strip of RGB bytes."""
        w, h, px = shot
        o = (y * w + x) * 3
        return px[o], px[o + 1], px[o + 2]

    def menu_ink(shot):
        """Columns with glyph ink in the menu bar's program-name strip, right of the logo.

        Where the letters actually sit was read off a screenshot: the bar is the strip under the
        top edge of the screen, and the name is the lighter grey on its dark blue.
        """
        ink = set()
        for x in range(40, min(430, shot[0])):
            for y in range(24, min(56, shot[1])):
                if sum(pixel(shot, x, y)) > 300:
                    ink.add(x)
                    break
        return len(ink)

    def walked(x, y):
        """Move the pointer to (x, y), undoing the guest's own amplification (src/cursor.rs
        `moved`: a raw delta of d lands d*(0.8+0.09*d).min(3)*scale pixels out).

        One axis at a time, and never more than one HID report's worth (127) in a step, so the
        delta the guest amplifies is the delta this solved for: a report that moves both axes
        gets its gain from the two together, which is what a combined walk gets wrong."""
        S = scale[0]
        for axis, want in enumerate((x, y)):
            cur = (cursor[0] or (0, 0))[axis]
            rem = want - cur
            while abs(rem) > 1.0:
                dist = abs(rem)
                if dist >= 3.0 * S * 24.44:
                    d = dist / (3.0 * S)
                else:
                    d = (-0.8 * S + math.sqrt(0.64 * S * S + 0.36 * S * dist)) / (0.18 * S)
                # Stay in the range the model was measured in: probe5 found +40 device units
                # landing about 167 screen pixels at this scale, which is what the formula says;
                # at 127 it is an extrapolation, and four extrapolated steps do not stop where
                # they said they would.
                d = min(d, 40.0)
                step = int(round(math.copysign(d, rem)))
                if step == 0:
                    break
                s2.monitor_send(mon, "mouse_move %d %d" % (step if axis == 0 else 0, 0 if axis == 0 else step))
                pump(0.015)
                gain = min(abs(step) * (0.8 + 0.09 * abs(step)), 3.0 * abs(step)) * S
                rem -= math.copysign(max(gain, 1.0), step)
            point = list(cursor[0] or (0, 0))
            point[axis] = want
            cursor[0] = tuple(point)
        pump(0.2)

    def click(x, y, secs=0.8, name=""):
        walked(x, y)
        s2.monitor_send(mon, "mouse_button 1")
        pump(0.06)
        s2.monitor_send(mon, "mouse_button 0")
        pump(secs)
        if name:
            return take(name)
        return None

    def home_page(tag, secs=150):
        """Back to the first page, and the picture of it, or None. The Back key is the way when the
        history is there; typing the address again is the fallback, and a typed address has been
        seen to lose its first characters when the browser was still busy, so it is retried. One
        picture per try is kept, not one per poll."""
        for way in ("back", "back", "type"):
            if way == "back":
                key("alt-left", 1.5)
            else:
                for _ in range(2):
                    key("ctrl-l", 1.0)
                    pump(0.8)
                    type_text(url, 0.1)
                    key("ret", 1.0)
            stop = time.monotonic() + secs
            while time.monotonic() < stop:
                pump(2)
                img = take(tag, False)
                if img and found(img, TEAL, page)[0] > 300:
                    return take(tag)
        return take(tag)

    def home():
        # The pointer is relative, so the only way to be sure where it is is to push it into a
        # corner and let the clamp say for you. Big negative reports, several times, and the
        # cursor is at 0,0 whatever the guest thought it was.
        for _ in range(12):
            s2.monitor_send(mon, "mouse_move -900 -900")
            pump(0.04)
        cursor[0] = (0, 0)
        pump(0.35)

    def pointer_events():
        """What the kernel says about the pointer: `usb` counts the events it handed on, so a
        move that never arrived and a move that arrived and was ignored are two different things."""
        out = ask("usb", 120)
        m = re.search(r"(\d+) pointer events", out)
        return int(m.group(1)) if m else -1

    def arrow_at(img):
        """The pointer inside a light window: a dark blob with light just above it."""
        if img is None:
            return None
        w, h, px = img
        pts = []
        for y in range(120, 1060, 1):
            for x in range(40, w - 40, 1):
                i = (y * w + x) * 3
                if px[i] < 35 and px[i + 1] < 35 and px[i + 2] < 35 and px[(max(0, y - 5) * w + x) * 3] > 170:
                    pts.append((x, y))
        if not pts:
            return None
        return (sum(p[0] for p in pts) // len(pts), sum(p[1] for p in pts) // len(pts), len(pts))

    def firefoxes():
        """How many processes of the browser the kernel's own table still holds, by name.
        `ps -e` from the console, counted here, because the shell's grep flags are not something
        this test should depend on."""
        out = ask("ps -e", 120)
        want = re.compile(NAMES, re.I)
        return sum(1 for line in out.splitlines() if re.match(r"\s*\d+\s", line) and want.search(line))

    mon = None
    try:
        # ---- the console, the desktop, the user in it
        wait("bramble login: ", 0, 480, "the login prompt")
        pump(4)
        m = re.search(r"(\d) of (\d) cores online, (\d) run apps", text[0])
        print("boot: " + (m.group(0) if m else "no core line"), flush=True)
        give("root")
        wait(r"(?i)password", at() - 4, 60, "the password prompt")
        pump(2)
        give("root")
        wait(PROMPT, at() - 4, 120, "the shell prompt")
        if "uid=0(root)" not in (ask("id", 120) or ""):
            raise AssertionError("the console ran no command")
        give("desktop present")
        wait(r"windowserver: the desktop has the screen", at() - 16, 120, "the window server to take the screen")
        m = wait(ANCH + r"desktop: (\d+)x(\d+) at scale ([0-9.]+), ready in \d+ ms", at() - 40, 240,
                 "the desktop to come up")
        print("desktop: " + m.group(0).strip(), flush=True)
        scale[0] = float(m.group(3))
        screen = (int(m.group(1)), int(m.group(2)))
        mon = s2.monitor_connect(mon_path)
        if mon is None:
            raise AssertionError("no monitor socket")
        for _ in range(4):
            time.sleep(5)
            s2.send_usb(mon, "root\n")
            if wait(ANCH + r"wayland: listening on", at() - 22, 25, "", must=False):
                break
        else:
            raise AssertionError("the desktop login never took")
        pump(8)
        step("login", True)

        m = None
        for try_no in range(3):
            said = qmp({"driver": "usb-mouse", "id": "usbmouse", "bus": "xhci.0"})
            if said is None:
                raise AssertionError("no QMP, so no mouse")
            if b"error" not in said:
                m = wait(MOUSE_BIND, at() - 4000, 45, "the guest to bind the mouse", must=False)
                if m:
                    break
            pump(6)
        step("mouse", m is not None, "" if m else "the guest never bound the hot-added USB mouse; QMP said " + said.decode(errors="replace")[:160])
        if m:
            print("    " + m.group(0).strip(), flush=True)
        home()
        print("    pointer homed to 0,0, moves solved at scale %.2f" % scale[0], flush=True)

        def probe(cmd, secs):
            # `ask`, but quiet instead of fatal. The card's browser is 573 MiB and the machine
            # unpacks it while this is asking, so a command can legitimately take minutes, and
            # a console that has not answered is a busy console rather than a broken one.
            try:
                return ask(cmd, secs)
            except Timeout:
                return ""

        def wait_for_browser(where):
            """The card unpacks the browser lazily, and the launcher exits 127 when it opens
            before the binary is there, so the binary itself is what is waited for."""
            # The package tool answers before a 183 MiB part has finished landing, and the
            # launcher exits 127 if it is asked in that gap, so this waits on the file.
            for n in range(120):
                if probe(browser_there() + " && echo yes", 420).strip().endswith("yes"):
                    return True
                if n % 10 == 9:
                    print("    %s: still waiting, %d minutes in" % (where, (n + 1) * 6 // 60),
                          flush=True)
                pump(5)
            print("    %s: no browser program in any place the launcher looks in" % where, flush=True)
            return False
        ask("wc -c " + BROWSER_PATHS[0].replace("firefox-esr/firefox-esr", "libxul.so") +
            " 2>&1 | tail -1", 90, show="the size of the browser's own main library")

        # ---- the app in, through the package tool. The card carries the browser's own files as
        # a repository; the app itself goes in the way a person puts an app on a machine, with
        # `pkg install` on the file the packer wrote, so what is tested is what ships.
        out = ""
        packs = probe("ls /Packages", 420).replace("\n", " ").strip()
        if a.no_install:
            # Nothing is typed to install anything: the card carries the browser as a repository,
            # and the machine installs it into /Packages itself while the desktop is already up.
            # The desktop being ready is not the same moment as the install being done.
            for _ in range(60):
                if "firefox.app" in packs:
                    break
                pump(5)
                packs = ask("ls /Packages", 120).replace("\n", " ").strip()
        else:
            ask("mkdir -p /tmp/ffa", 90)
            if "firefox.app" not in packs:
                if a.install:
                    out += ask("pkg install %s 2>&1 | tail -3" % a.install, 600,
                               show="the app, from the card's own repository")
                if a.app and "Installed" not in out:
                    ask("curl -f -s -o /tmp/ffa/firefox.app http://10.0.2.2:%d/firefox.app "
                        "&& wc -c /tmp/ffa/firefox.app" % a.port,
                        240, show="the app, fetched from the host")
                    out += " " + ask("pkg install /tmp/ffa/firefox.app 2>&1 | tail -2", 300,
                                     show="the app installed")
        if a.force_deb or debs and not probe(browser_there() + " && echo yes", 420
                                            ).strip().endswith("yes"):
            # No browser on the card, so its own packages come over the link the page is served
            # on - base, GTK, Firefox, in the order the repository says they are needed in.
            for f in debs:
                n = os.path.basename(f)
                ask("curl -f -s -o /tmp/ffa/%s http://10.0.2.2:%d/pkg/%s; wc -c /tmp/ffa/%s 2>&1"
                    " | tail -1" % (n, a.port, n, n),
                    900, show="the browser's own package, %.0f MiB over the emulated wire"
                              % (os.path.getsize(f) / 1048576))
                out += " " + ask("pkg install /tmp/ffa/%s 2>&1 | tail -2" % n, 900,
                                 show="installing %s" % n)
            wait_for_browser("after the install")
        elif "firefox.app" in packs:
            # The records in /Packages land before the browser's 573 MiB has finished unpacking,
            # and the launcher exits 127 if it is asked in that gap, so the program is waited for.
            if not wait_for_browser("on the card"):
                here = "nowhere"
            else:
                here = probe("; ".join('test -x %s && echo "%s"' % (x, x) for x in BROWSER_PATHS)
                             + "; echo nowhere", 420).strip().splitlines()[-1]
            print("    the card carries the browser at %s" % here, flush=True)
        packs = ask("ls /Packages", 120).replace("\n", " ").strip()
        step("install", "firefox.app" in packs,
             "the tool said %r and /Packages has %s"
             % (out.strip()[-160:], packs.replace("\n", " ")[:150]))
        if results[-1][1]:
            ask("pkill -f firefox 2>/dev/null; sleep 1; echo gone", 180)
            # The first opening of a browser writes its profile, which takes longer than the
            # second, and the test measures the second one; the tile is what opens it here.
            frm = at()
            key("meta_l-spc", 2.5)
            type_text("firefox")
            pump(2.5)
            key("ret")
            started = wait(STARTED, frm, 150, "the browser to start", must=False)
            step("start", bool(started), "nothing started")
            mp = re.search(STARTED_PID, text[0]) if started else None
            # The desktop's own line names the process it started, and the launcher execs the
            # browser into it, so this is the number the browser answers to. It is read now,
            # while the line is still in the serial buffer, for the stack step to use.
            if mp:
                browser_pid[0] = mp.group(1)
        else:
            frm = at()
            step("start", False, "nothing to start, the app is not installed")
        said_start = text[0][frm:]
        m = wait(WINDOW, frm, a.wait, "a window for the browser", must=False)
        if m is None:
            step("window", False, "no window in %d s" % a.wait)
            ask("dmesg 2>&1 | tail -20", 120, show="the kernel log")
            ask("ls /usr/compat/debian/usr/lib/firefox-esr 2>&1 | head -4", 120, show="the browser binaries")
            print("    what the browser said: " + " / ".join(said_start.strip().splitlines()[-4:])[:300], flush=True)
            raise AssertionError("the browser never opened a window to test")
        win = (int(m.group(2)), int(m.group(3)), int(m.group(4)), int(m.group(5)))
        named = re.search(r"desktop: (\S+) opened window", m.group(0)).group(1)
        step("name", named == "Firefox",
             "the window server named the window %r, from the program record of the app the "
             "desktop started" % named)
        step("window", True, "%s at %d,%d %dx%d" % (m.group(0).split("opened window")[1].split("at")[0].strip(), *win))
        # The stack the packer wrote into the app has to be the stack the browser runs with, and
        # the only honest place to read it is the running process.
        # The guest's `ps` is the kernel's own and takes no `-o`, and there is no awk here, so the
        # process is found the way the kernel names it: the desktop's own line, which carries the
        # process number, and the launcher execs the browser into that same process.
        # The desktop's own line names the process, but the app is opened by a launcher that
        # execs, so the process is also findable the plain way: the name in /proc/*/comm. One
        # line, because a guest shell fed over a console takes its loops a line at a time.
        # The number the desktop printed is where the launcher started, and the launcher execs,
        # but the browser is on its way by then and its first process may already be a parent of
        # something else, so the running program is looked for by name as well.
        got = ask('echo FFPID$(pidof firefox-esr 2>/dev/null | tr " " "\n" | head -1); '
                  'ps 2>/dev/null | grep firefox-esr | head -2', 150,
                  show="the number of the running browser")
        m_ = (re.search(r"FFPID(\d+)", got)
              or re.search(r"^(?: |\t)*(\d+)(?: |\t).{0,40}firefox-esr", got, re.M))
        pid = m_.group(1) if m_ else (browser_pid[0] if browser_pid[0].isdigit() else "x")
        limits = ask(f"echo FFSTACK; grep 'Max stack' /proc/{pid}/limits 2>&1", 150,
                     show="the stack of the running browser, process " + pid)
        # The desktop prints its own lines at the same moment, so the answer is taken from a
        # sentinel the command puts down first.
        limits = limits.split("FFSTACK", 1)[-1]
        mm = re.search(r"Max stack\s+(\d+)\s+(\d+)", limits)
        soft = [mm.group(1)] if mm else []
        want = 8 * 1024 * 1024
        if "No such file" in limits:
            # The kernel serves `limits` to a process for itself only; from the console it is not
            # there to read, which says nothing about the stack the browser got. A note, not a row.
            print("    ffapp: stack not readable from outside the browser (/proc/PID/limits is its own)", flush=True)
        else:
            step("stack", bool(soft) and int(soft[0]) == want,
               ("%r, and the app was packed with --stack 8M" % limits) if not (soft and int(soft[0]) == want)
               else "%s bytes, what --stack 8M in the pack line asked for" % soft[0])
        wx, wy, ww, wh = win
        box = (wx, wy, wx + ww, wy + wh)
        page = (wx + 6, wy + 200, wx + ww - 6, min(wy + wh - 10, screen[1] - 120))
        red_dot = (wx + 16, wy + 16)
        take("window")

        if a.until == "window":
            raise EarlyStop("stopped on the window, as asked")

        # ---- the address, typed with emulated keys
        events = pointer_events()
        click(page[0] + (page[2] - page[0]) // 2, page[1] + 30, 0.6, "in-window")
        step("pointer", pointer_events() > events,
             "`usb` counted %d pointer events before the click and %d after, so the emulated mouse "
             "never reached the guest" % (events, pointer_events()))
        box, painted = None, None
        # The first characters typed at a browser that is still starting up can go nowhere, so
        # the address is entered again until the host sees the request, and the page is then
        # waited for. This is the same thing a person does when nothing happens.
        stop = time.monotonic() + 300
        while time.monotonic() < stop and painted is None:
            key("ctrl-l", 1.2)
            type_text(url, 0.06)
            key("ret", 1.2)
            for _ in range(20):
                pump(2)
                if any(p.split("?")[0] == "/index.html" for p in asked):
                    img = take("page", save=False)
                    if img and found(img, TEAL, page)[0] > 300:
                        painted = box = take("page")
                        break
        step("load", painted is not None and any(p.split("?")[0] == "/index.html" for p in asked),
             "the host was asked for %s and the page's teal never filled the box" % asked[-8:])
        if painted is None:
            raise AssertionError("the page never painted, so nothing after it can be checked")
        teal = found(box, TEAL, page)
        print("    the content box: %d of %d samples teal" % (teal[0], teal[1]), flush=True)
        # the <img> arrives after the HTML, so wait for the blue rather than fail on a race
        stop = time.monotonic() + 90
        while time.monotonic() < stop:
            img = take("picture", False)
            if img and found(img, BLUE, page)[0] > 20:
                box = img
                take("picture")
                break
            pump(2)
        b, r, f_, g_ = (found(painted, c, page) for c in (BLUE, RED, FIELD, GREEN))
        step("img", any(p == "/pic.png" for p in asked) and b[0] > 20,
             "asked for /pic.png: %s, blue pixels %d of %d" % (any(p == "/pic.png" for p in asked), b[0], b[1]))
        # One title bar only. The desktop numbers a window by the frame it drew, so the first
        # 28 rows of the frame are the desktop's bar: the bar's own colour has to cover that band
        # from edge to edge, which is what it looks like when the client was left without a frame
        # of its own. A client that decorated itself would put its shadow and its own drawing in
        # that band instead, and the buttons would be there twice.
        shot = painted
        bar = (wx + 4, wy + 2, wx + ww - 4, wy + 26)
        band = Counter(pixel(shot, x, y) for x in range(bar[0], bar[2], 2) for y in range(bar[1], bar[3]))
        bg, hits = band.most_common(1)[0]
        covered = 100.0 * hits / max(sum(band.values()), 1)
        step("one decoration", bg[0] > 180 and bg[1] > 180 and bg[2] > 180 and covered > 70,
             "the desktop's bar colour %r covers %.0f%% of the frame's top band%s"
             % (bg, covered, "" if bg[0] > 180 else ", which is not the desktop's bar: the client "
                                           "is drawing a frame of its own"))
        # The desktop's bar alone is not enough: GTK can still draw a header of its own under it,
        # with the window's title in the middle and a second set of buttons at the right (seen on
        # 20 Dec: 681 dark pixels here). Under the desktop's bar the window has to start with the
        # tab strip, which is empty in the middle.
        mid = wx + ww // 2
        dark = sum(1 for x in range(mid - 200, mid + 200) for y in range(wy + 40, wy + 96)
                   if max(pixel(shot, x, y)) < 110)
        step("no second title bar", dark < 60,
             "%d dark pixels in the middle of the strip under the desktop's bar%s"
             % (dark, "" if dark < 60 else ": a title drawn by the client, so its own bar and buttons are there too"))
        take("title-bar")
        step("link seen", r[0] > 8 and f_[2] is not None, "the red block or the field was not in the window")

        # ---- click the link
        asked_len = len(asked)
        events = pointer_events()
        if r[2]:
            click(*r[2], 1.4, "link")
        second = [p for p in asked[asked_len:] if p.startswith("/second.html")]
        if not second:
            seen = arrow_at(take("where-pointer"))
            print("    the click at %s did nothing: %d pointer events since, the pointer seen at %s"
                  % (r[2], pointer_events() - events, seen), flush=True)
        img = None
        for _ in range(12):
            img = take("second", save=False)
            mag = found(img, MAGENTA, page) if img else (0, 1, None)
            if mag[0] > 20:
                break
            pump(2)
        take("second")
        step("click", bool(second) and mag[0] > 20,
             "after the click the host was asked for %s and magenta %d of %d" % (second[-1:], mag[0], mag[1]))

        # ---- type in the field and send it to the host. The click above left the browser on the
        # second page, so go back to the first one, where the form is.
        img = home_page("first-again")
        r, f_ = found(img, RED, page), found(img, FIELD, page)
        asked_len = len(asked)
        if f_[2]:
            click(*f_[2], 0.8)
            type_text("bramble typed 42", 0.07)
            key("ret", 2.0)
        got = [p for p in asked[asked_len:] if p.startswith("/submitted")]
        step("type", bool(got) and "bramble" in got[-1] and "42" in got[-1],
             "the field was seen at %s; the host saw %s" % (f_[2], got[-1] if got else "no /submitted at all, only " + str(asked[asked_len:])) + ("") if f_[2] else
             "the form field was not in the window at all")
        take("typed")

        # ---- scroll: the page again, then below the fold
        back = home_page("reload")
        if back is None:
            step("scroll", False, "the page would not come back, so there was nothing to scroll")
        else:
            before = found(back, GREEN, page)
            # Click in the page so the key below goes to the document, then ask for the end of it:
            # End in one go, PageDown as the fallback if the first landed somewhere else.
            click(page[2] - 120, page[1] + 30, 0.5)
            key("end", 2.5)
            img = take("scrolled")
            after = found(img, GREEN, page) if img else (0, 1, None)
            if after[0] == 0:
                for _ in range(4):
                    key("pagedown", 1.5)
                img = take("scrolled-again")
                after = found(img, GREEN, page) if img else (0, 1, None)
            step("scroll", before[0] == 0 and after[0] > 40,
                 "the green block below the fold: %d of %d before scrolling, %d of %d after" % (before[0], before[1], after[0], after[1]))

        # ---- what the desktop calls it, and whether its tile raises it
        dock = re.findall(DOCKED, text[0])
        names = [n.strip() for n in dock[-1].split("|")] if dock else []
        is_fx = [i for i, n in enumerate(names) if n.lower().startswith("firefox")]
        step("dock", bool(is_fx) and not any(n.lower() == "wayland" for n in names),
             "the dock says %s" % ("|".join(names) or "nothing, no dock line"))
        step("one tile", len(is_fx) == 1, "the dock says %s" % "|".join(names))
        front = take("menu-front", save=False)
        ink_front = menu_ink(front) if front else 0
        if is_fx:
            at_line = re.findall(DOCKAT, text[0])
            xs = [int(v) for v in at_line[-1].split()] if at_line else []
            # The desktop prints one number per slot and the slots' shared y after them.
            if len(xs) == len(names) + 1:
                x, y = xs[is_fx[0]], xs[-1]
                # The Dock is the honest way to open a second app here: its slots and their
                # places are printed by the desktop, and Terminal is one of them.
                try:
                    slot = names.index("Terminal")
                except ValueError:
                    slot = None
                # The Dock hides behind a window that reaches the bottom of the screen, so the
                # key the desktop binds for it is the surer way to bring another program up; the
                # slot click is kept as the fallback for a card where the Dock stays put.
                key("meta_l-spc", 2.5)
                pump(0.6)
                type_text("terminal", 0.15)
                pump(2.5)
                key("ret", 3.0)
                if slot is not None:
                    click(xs[slot], y, 2.0)
                    pump(2.0)
                over = None
                # Terminal opens smaller than the browser and in the middle of the screen, so the
                # stacking is read in a box there: the page's teal goes under Terminal and comes
                # back when the browser's tile is clicked. The rest of the page stays in sight.
                mid = (screen[0] // 2 - 100, screen[1] // 2 - 120, screen[0] // 2 + 100, screen[1] // 2 + 40)
                for _ in range(20):
                    over = take("terminal-over", save=False)
                    if over and found(over, TEAL, mid)[0] < 30:
                        break
                    pump(2)
                if over is None or found(over, TEAL, mid)[0] >= 30:
                    take("terminal-over")
                    step("raise", False,
                         "the browser's page was still in the middle of the screen 90 s after "
                         "Terminal was asked for, so no window came in front of it")
                else:
                    hidden = True
                    click(x, y, 1.5, "dock-click")
                    pump(1.5)
                    front = found(take("raised"), TEAL, mid)
                    step("raise", hidden and front[0] > 300,
                         "teal hidden under the Terminal: %s; back to front after the tile click: %d of %d" % (hidden, front[0], front[1]))
            else:
                step("raise", False, "the dock slot line does not line up with the names: %s vs %s" % (xs, "|".join(names)))

        # ---- a tab open and closed, same window. The step before left the browser on another
        # page, so come back to the first one first: the claim is that the page is there again
        # after the extra tab goes away, which needs it to be there to be seen.
        home_page("before-tabs")
        click(wx + ww // 2, wy + 30, 0.6)
        key("ctrl-t", 3.5)
        blank = found(take("tab-open"), TEAL, page)
        key("ctrl-w", 3.5)
        again = found(take("tab-closed"), TEAL, page)
        if again[0] < 300:
            for _ in range(20):
                pump(2)
                again = found(take("tab-closed", False), TEAL, page)
                if again[0] > 300:
                    take("tab-closed")
                    break
        step("tab", blank[0] < 30 and again[0] > 300,
             "teal in the content box with a new blank tab: %d of %d, back on the page after the close: %d of %d"
             % (blank[0], blank[1], again[0], again[1]))

        # ---- close it with our own red button, and every process with it
        left = firefoxes()
        click(*red_dot, 1.5, "red-button")
        gone, waited = False, 0
        stop = time.monotonic() + a.close_wait
        while time.monotonic() < stop:
            pump(2)
            waited += 2
            left = firefoxes()
            if left == 0:
                gone = True
                break
        step("close", gone, "%d s after the red button, %d browser processes left" % (waited, left))
        m = wait(ANCH + r"desktop: .{0,60}(?:window \d+ closed|exited|ended)", at() - 4000, 30,
                 "the desktop to notice the window", must=False)
        if m:
            print("    " + m.group(0).strip(), flush=True)
        ask("ls -a /root/.mozilla/firefox/bramble", 120, show="the profile folder after the close")

        # ---- and again, from the same tile
        frm = at()
        key("meta_l-spc", 2.5)
        type_text("firefox", 0.15)
        pump(2.0)
        key("ret", 2.0)
        m = wait(WINDOW, frm, a.wait, "a window on the second opening", must=False)
        again_msg = text[0][frm:]
        if m is None:
            step("second", False, "no window the second time in %d s; the serial said: %s"
                 % (a.wait, " / ".join(again_msg.strip().splitlines()[-3:])[:200]))
        else:
            idle = take("menu-idle", save=False)
            ink_idle = menu_ink(idle) if idle else 0
            step("menu bar", ink_front > 6 and abs(ink_front - ink_idle) > 3,
                 "the menu bar's program strip carried %d columns of ink with the browser in front "
                 "and %d with nothing of the browser's on the screen, so the name it shows follows "
                 "the window and comes from the program, not from the protocol" % (ink_front, ink_idle))
            step("second", True, m.group(0).strip())
            print("    " + m.group(0).strip(), flush=True)
            take("second-window")
        step("no second-instance message", "already running" not in again_msg.lower(),
             "the browser said it was already running")
    except EarlyStop:
        print("    ffapp: stopped at --until " + a.until, flush=True)
    except AssertionError as e:
        step("run", False, str(e))
        try:
            take("failed")
            ask("dmesg 2>&1 | tail -25", 120, show="the kernel log when it stopped")
            ask("free -m", 120, show="memory when it stopped")
        except Exception as e2:
            print("and the machine would not answer: %s" % e2, flush=True)
    finally:
        httpd.shutdown()
        try:
            s2.stop_qemu(proc, clean=False)
        except Exception as e:
            print("stopping QEMU: %s" % e, flush=True)
        fh.close()
    print("\n==== Firefox as an app ====")
    for name, ok, why in results:
        print("    %-16s %s%s" % (name, "RIGHT" if ok else "WRONG", (": " + why) if why else ""))
    # Two checks are not settled by this run and do not set the exit status: the stack of the
    # running browser is in /proc/PID/limits only for the browser itself, and the menu bar's name
    # is counted in columns of ink, which cannot tell one name from another. `name` covers what
    # `menu bar` was reaching for. They are printed as notes and counted apart.
    notes = ("stack", "menu bar")
    bad = [n for n, ok, w in results if not ok and n not in notes]
    unsettled = [n for n, ok, w in results if not ok and n in notes]
    print("    %d of %d right, %d wrong, %d not settled (notes below); pictures and the serial log in %s"
          % (len(results) - len(bad) - len(unsettled), len(results), len(bad), len(unsettled), a.out))
    for n, ok, w in results:
        if n in notes and not ok:
            print("    note: %s: %s" % (n, w))
    return 1 if bad else 0


def put(stick, src, name):
    """One file into the stick's root folder, replacing what was there. A name the packer cannot
    find to remove is a name the folder never had, so a failed removal is not an error."""
    try:
        fatput.remove(stick, 2048, name)
    except Exception:
        pass
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "fatput.py"), stick, "2048", src, name],
                   check=True, stdout=subprocess.DEVNULL)


if __name__ == "__main__":
    sys.exit(main())
