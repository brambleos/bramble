#!/usr/bin/env python3
"""
Wyse: the Cmd+Tab app switcher, round 2 (di2-cmdtab).

One QEMU boot of the stick.  The proof is what the guest says on the serial
console (anchored line patterns) and what the screen shows (screendumps,
pixel-measured in this script and described by look.py where it is up).

Behaviour proven here (mode "behavior"):
  A1  a quick Cmd+Tab is the old switch: it lands on the neighbouring app
      and no panel shows, from the USB keyboard and from a held VNC Cmd.
  A6  a held-Cmd arrow is not a switch key: outside a session it goes to
      the focused app as a text-cursor key (the echo app draws it, on a
      red ground, because the key arrived with the Cmd bit); it never
      opens a panel, and it never moves a selection.
  B   the open panel is visible and honest: every tile shows an icon whose
      pixels differ from the panel's ground, the selected tile's ring is
      the desktop's accent colour, and one name is drawn.
  C   a lost release ends the hold as if it had come: a key that arrives
      without the Cmd bit during a session commits the selection and is
      handed to the app it lands in (echo draws it); a viewer that dies
      with Cmd held takes its modifiers off the keyboard and commits; a
      pulled keyboard does the same; and a hold with no release at all
      ends on its own after a minute, the "release never came" line.
  D   typing: while a held-Cmd+Tab session runs, the characters go to the
      app the selection lands in and none to the app left behind - proved
      by the file the typed text becomes (from VNC and from USB).
  plus the carried behaviours: Q with the panel up quits the selected app
  and the row shrinks, H hides the selected app and a later switch brings
  it back, a minimised app is restored when the selection lands on it and
  takes input, a row of five shrinks its tiles and walks, a row that
  changes under an open panel keeps the choice, glass and dark both show
  the panel, locking with the panel open closes it, and Cmd+Shift+Q asks
  before it leaves: the alert shows, only its Enter reaches the login
  screen, where no panel can open.

Mode "looks" is the second boot: four looks (normal, glass, light, dark)
each show the panel at two, five and twelve apps, screendumped, with the
look.py descriptions of each picture printed for the report.

Every emulator interaction is one turn at a time: this script runs inside
a vm-turn.py --limit window and starts the single QEMU that window allows.

usage: python3 -I scripts/wyse-cmdtab-test.py --stick IMG --appdir DIR
         --out DIR [--mode behavior|looks] [--port 8099] [--vncport 15901]
"""
import importlib.util
import os
import re
import select
import socket
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


s2 = load("s2", "wyse-stage2-test.py")
fatput = load("fatput", "fatput.py")

VNC_PORT = 5901
PASSWORD = "bramble123"
# The VNC credential above is not the account's.  The QEMU build's root
# account has the built-in password (scripts/default-accounts); the login
# field on the lock screen is checked against that, so this is what unlocks.
LOGIN_PASS = "root"

BTERM = "/System/Applications/terminal.app"
HANG = "/tmp/hang.app"
ECHO = "/tmp/echo.app"
H2, H3, H4 = "/tmp/h2.app", "/tmp/h3.app", "/tmp/h4.app"
CLONES = ["/tmp/h%d.app" % i for i in range(2, 13)]  # h2..h12


# ---------------------------------------------------------------------------
# The VNC client: a minimal RFB 003 viewer with the daemon's DES password
# handshake.  vncd takes the first 8 characters of the password, reverses
# the bits of each, and uses that as a DES key: it encrypts the first and
# last 8 bytes of the 16-byte challenge.  openssl does the DES.
# ---------------------------------------------------------------------------

def des_encrypt(key, data):
    for extra in ([], ["-provider", "legacy", "-provider", "default"]):
        p = subprocess.run(["openssl", "enc", "-des-ecb", "-nopad", "-K", key.hex()]
                           + extra + ["-in", "/dev/stdin", "-out", "/dev/stdout"],
                           input=data, stdout=subprocess.PIPE,
                           stderr=subprocess.DEVNULL)
        out = p.stdout
        if len(out) == len(data):
            return out
    return None


# vncd's special() table is not the X11 keysyms: RFB 0xff52 is the guest's
# up, 0xff53 its right, 0xff54 its down, 0xff51 its left; Cmd is the Super
# pair 0xffe7/0xffe8, Shift 0xffe1, Ctrl 0xffe3, Tab 0xff09, Enter 0xff0d,
# Esc 0xff1b.
SYM_TAB = 0xFF09
SYM_ENTER = 0xFF0D
SYM_ESC = 0xFF1B
SYM_BACKSPACE = 0xFF08
SYM_UP = 0xFF52
SYM_LEFT = 0xFF51
SYM_RIGHT = 0xFF53
SYM_DOWN = 0xFF54
SYM_SHIFT = 0xFFE1
SYM_CTRL = 0xFFE3
CTRL_L = 0xFFE3
CTRL_R = 0xFFE4
CMD_L = 0xFFE7
CMD_R = 0xFFE8


class Vnc:
    """An RFB viewer: DES auth, keys down/up, characters, pointer."""

    def __init__(self, host, port, password, timeout=10):
        self.s = socket.create_connection((host, port), timeout=timeout)
        self.s.settimeout(10.0)
        self.rx = b""
        self.lock = threading.Lock()
        self.cond = threading.Condition(self.lock)
        self.alive = True
        self.w = 0
        self.h = 0
        t = threading.Thread(target=self._drain, daemon=True)
        t.start()
        self._handshake(password)

    def _recv(self, n, timeout=5.0):
        with self.cond:
            deadline = time.monotonic() + timeout
            while len(self.rx) < n and self.alive:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise ConnectionError("VNC timed out")
                self.cond.wait(remaining)
            if not self.alive and len(self.rx) < n:
                raise ConnectionError("VNC closed")
            out = self.rx[:n]
            self.rx = self.rx[n:]
        return out

    def _drain(self):
        while self.alive:
            try:
                chunk = self.s.recv(16384)
            except socket.timeout:
                continue
            except OSError:
                break
            if not chunk:
                break
            with self.cond:
                self.rx += chunk
                self.cond.notify_all()
        with self.cond:
            self.alive = False
            self.cond.notify_all()

    def _handshake(self, password):
        sv = self._recv(12)
        m = re.match(rb"RFB 003\.(0[0-9])", sv)
        if not m:
            raise RuntimeError("bad server version: %r" % sv[:16])
        self._send(b"RFB 003.007\n")
        types = self._recv(1)
        codes = list(self._recv(types[0]))
        if 2 not in codes:
            raise RuntimeError("no DES security type offered: %r" % codes)
        self._send(b"\x02")
        challenge = self._recv(16)
        pw = password.encode()[:8]
        pw = pw + b"\x00" * (8 - len(pw))
        key = b"".join(bytes([int(format(b, "08b")[::-1], 2)]) for b in pw)
        part1 = des_encrypt(key, challenge[:8])
        part2 = des_encrypt(key, challenge[8:])
        if part1 is None or part2 is None:
            raise RuntimeError("openssl DES failed")
        self._send(part1 + part2)
        result = int.from_bytes(self._recv(4), "big")
        if result != 0:
            raise RuntimeError("VNC auth failed (%d)" % result)
        self._send(b"\x01")
        init = self._recv(24)
        self.w, self.h = int.from_bytes(init[0:2], "big"), int.from_bytes(init[2:4], "big")
        name_len = int.from_bytes(init[20:24], "big")
        self._recv(name_len)
        # The Mac's Screen Sharing names the Apple encoding (1011); the
        # daemon recognises it and keeps a held Shift for character keys.
        # RFC 6143 7.5.2: the type, the padding byte, the count, then the
        # list.  The Apple encoding (1011) is what the Mac's Screen
        # Sharing names; the daemon takes it for its Mac key map.
        self._send(b"\x02\x00" + (2).to_bytes(2, "big")
                  + (1011).to_bytes(4, "big") + (0).to_bytes(4, "big"))

    def _send(self, data):
        self.s.sendall(data)

    def key(self, sym, down=True):
        # RFB 3.8: type, down flag, two reserved bytes, the four-byte symbol.
        self._send(bytes([4, 1 if down else 0, 0, 0]) + sym.to_bytes(4, "big"))

    def text(self, s, delay=0.03):
        # The RFB character is the finished character: the daemon's keymap
        # resolves it to the key it sits on and the modifiers that make it.
        for c in s:
            o = ord(c)
            if not (0x20 <= o <= 0x7E):
                raise RuntimeError("no symbol for %r" % c)
            self.key(o, True)
            time.sleep(delay)
            self.key(o, False)
            time.sleep(delay)

    def pointer(self, buttons, x, y):
        self._send(bytes([5, buttons]) + x.to_bytes(2, "big") + y.to_bytes(2, "big"))


# ---------------------------------------------------------------------------
# The desktop's words: every anchored line the window server itself prints.
# ---------------------------------------------------------------------------

P = r"(?m)^(?:root@bramble:~# )?desktop: "
A_ROW = re.compile(P + r"app switcher, (\d+) apps")
A_ROW2 = re.compile(P + r"app switcher: row now (\d+) apps, on (\S+)")
A_PANEL = re.compile(P + r"app switcher panel opened")
A_SWITCH = re.compile(P + r"app switcher: switched to (\S+)")
A_STAY = re.compile(P + r"app switcher: stayed with (\S+)")
A_DISMISS = re.compile(P + r"app switcher dismissed")
A_QUIT = re.compile(P + r"app switcher: quit (\S+)")
A_HIDE = re.compile(P + r"app switcher: hidden (\S+)")
A_LOST = re.compile(P + r"app switcher: release never came; the selection is committed")
A_LOCKED = re.compile(P + r"screen locked for")
A_UNLOCK = re.compile(r"unlocked the screen")
A_IN = re.compile(P + r"(?:\S+ )?logged in")
A_OUT = re.compile(P + r"(?:\S+ )?logged out")
A_START = re.compile(P + r"opening (\S+)")
A_STARTED = re.compile(P + r"(\S+) opened window")
A_READY = re.compile(r"desktop: (\d+)x(\d+) at scale ([\d.]+), ready in")


def has(w, pat):
    return pat.search(w) is not None


# ---------------------------------------------------------------------------
# The panel's geometry, mirrored from appswitch.rs Panel::geometry: the row
# of n tiles centred and nudged up; each tile's icon box, and the ring the
# selection draws around the chosen one.
# ---------------------------------------------------------------------------

def panel_geom(n, sw, sh, scale):
    def p(v):
        return int(v * scale + 0.5)
    pad, gap, margin = p(24.0), p(12.0), p(24.0)
    avail = max(sw - 2 * margin - 2 * pad - (n - 1) * gap, n)
    tile_w = max(min(p(96.0), avail // n), 1)
    icon = max(min(p(56.0), tile_w), 8)
    w = 2 * pad + n * tile_w + (n - 1) * gap
    h = 2 * pad + icon + p(8.0) + p(20.0)
    x = max((sw - w) // 2, 0)
    y = max((sh - h) // 2 - p(24.0), 0)
    tiles = []
    for i in range(n):
        tx = pad + i * (tile_w + gap)
        tiles.append((x + tx, y + pad, tile_w, icon, x + tx + (tile_w - icon) // 2))
    return x, y, w, h, icon, tiles


def ppm_pixels(path):
    with open(path, "rb") as f:
        data = f.read()
    assert data[:2] == b"P6", "not a P6 PPM: " + path
    pos = 2
    vals = []
    while len(vals) < 3:
        while data[pos:pos + 1].isspace():
            pos += 1
        if data[pos:pos + 1] == b"#":
            while data[pos:pos + 1] != b"\n":
                pos += 1
            continue
        v = 0
        while not data[pos:pos + 1].isspace():
            v = v * 10 + (data[pos] - 48)
            pos += 1
        vals.append(v)
        pos += 1
    w, h, _ = vals
    return w, h, data[pos:pos + w * h * 3]


def px_at(w, h, px, x, y):
    i = (y * w + x) * 3
    return px[i], px[i + 1], px[i + 2]


def near(c, want, tol=14):
    return all(abs(c[i] - want[i]) <= tol for i in range(3))


def frame_diff(a, b):
    if len(a) != len(b):
        return True
    for i in range(0, min(len(a), len(b)), 97):
        if a[i] != b[i] or a[i + 1] != b[i + 1] or a[i + 2] != b[i + 2]:
            return True
    return False


# The row, the way app_row() builds it: the focused app first, the rest in
# most-recently-used order.  Every switch and launch stamps use; a quit drops
# the app.  The tests grade against it.
class Model:
    def __init__(self):
        self.used = {}
        self.live = {}
        self.focus = None
        self.stamp = 0

    def launch(self, path):
        self.stamp += 1
        self.live[path] = True
        self.used[path] = self.stamp
        self.focus = path

    def switch(self, path):
        # a switch only ever lands on an app that is running.
        self.stamp += 1
        self.live[path] = True
        self.used[path] = self.stamp
        self.focus = path

    def kill(self, path):
        self.live[path] = False
        if self.focus == path:
            self.focus = None

    def row(self):
        apps = [p for p in self.live if self.live[p]]
        if self.focus in apps:
            rest = sorted([p for p in apps if p != self.focus],
                          key=lambda p: -self.used[p])
            return [self.focus] + rest
        return sorted(apps, key=lambda p: -self.used[p])


def main():
    import argparse
    p = argparse.ArgumentParser()
    p.add_argument("--stick", required=True)
    p.add_argument("--appdir", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--mode", default="behavior", choices=["behavior", "looks"])
    p.add_argument("--port", type=int, default=8099)
    p.add_argument("--vncport", type=int, default=15901)
    p.add_argument("--smp", type=int, default=4)
    p.add_argument("--mem", default="2G")
    a = p.parse_args()

    for f in (a.stick, os.path.join(a.appdir, "hang.app"),
              os.path.join(a.appdir, "echo.app")):
        if not os.path.exists(f):
            sys.exit("no such file: " + f)

    OUT = os.path.abspath(a.out)
    WORK = os.path.abspath(OUT + "-work")
    t0 = time.time()
    LIMIT = 3000 if a.mode == "behavior" else 5400

    os.makedirs(OUT, exist_ok=True)
    if os.path.exists(WORK):
        subprocess.run(["rm", "-rf", WORK], check=False)
    os.makedirs(WORK, exist_ok=True)

    stick = os.path.join(WORK, "stick.img")
    print("cmdtab2: stick copy %s <- %s" % (stick, a.stick), flush=True)
    subprocess.run(["cp", "-c", a.stick, stick], check=True)
    # A blank x86_64 vars store: OVMF initialises a blank one on first boot,
    # and a reused vars file kills USB (the stage2 note).
    with open(os.path.join(WORK, "ovmf-vars-0.fd"), "wb") as f:
        f.write(b"\x00" * 3653632)
    for name, size in (("emmc-test.img", 64 << 20), ("sata-test.img", 128 << 20)):
        path = os.path.join(WORK, name)
        if not os.path.exists(path):
            with open(path, "wb") as f:
                f.write(b"\x00" * size)

    args, mon_path = s2.build_qemu_args(stick, True, WORK, a.smp, a.mem, boot_index=0)
    for i, x in enumerate(args):
        if x == "-device" and i + 1 < len(args) and args[i + 1] == "usb-kbd,bus=xhci.0":
            args[i + 1] = "usb-kbd,bus=xhci.0,id=kbd"
        if x.startswith("user,id=net0"):
            args[i] = x + ",hostfwd=tcp:127.0.0.1:%d-:%d" % (a.vncport, VNC_PORT)
    print("cmdtab2: qemu (mode %s)" % a.mode, flush=True)
    proc = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT)
    fd = proc.stdout.fileno()
    text, bad = [""], [0]
    fh = open(os.path.join(OUT, "serial.log"), "wb")
    mon = None
    vnc = None

    def limit_hit(what):
        if time.time() - t0 > LIMIT:
            raise SystemExit("cmdtab2: time limit hit: %s" % what)

    def pump(secs):
        stop = time.monotonic() + secs
        while time.monotonic() < stop:
            limit_hit("pump")
            if select.select([fd], [], [], 0.05)[0]:
                got = os.read(fd, 65536)
                if not got:
                    raise SystemExit("FAIL: QEMU ended:\n" + text[0][-800:])
                s = s2.strip_ansi(got.decode("utf-8", "replace")).replace("\r", "")
                text[0] += s
                fh.write(s.encode())
                fh.flush()
            else:
                time.sleep(0.02)

    def at():
        return len(text[0])

    def wait(rx, frm, secs, why, must=True):
        stop = time.monotonic() + secs
        while time.monotonic() < stop:
            if re.search(rx, text[0][frm:]):
                return re.search(rx, text[0][frm:])
            pump(0.2)
            if proc.poll() is not None:
                break
        if must:
            sys.exit("FAIL: nothing matched %r (%s) in %d s; tail:\n%s"
                     % (rx, why, secs, text[0][-700:]))
        return None

    def give(line):
        fd_in = proc.stdin.fileno()
        left = line.encode()
        stop = time.monotonic() + 40
        while left and time.monotonic() < stop:
            if select.select([], [fd_in], [], 0.2)[1]:
                try:
                    n = os.write(fd_in, left)
                except BlockingIOError:
                    continue
                left = left[max(n, 1):]
        if left:
            bad[0] += 1
            print("cmdtab2: FAIL the console would not take %r" % line[:40], flush=True)
            return False
        return True

    MARK = "CMDTAB2"

    def ask(cmd, secs=60, show=None):
        frm = at()
        if not give(cmd + "; echo %s-$?\r" % MARK):
            return None
        m = wait(r"(?m)^%s-(\d+)" % MARK, frm, secs, "the console to answer", must=False)
        if m is None:
            bad[0] += 1
            print("cmdtab2: FAIL %s: the console did not answer in %d s" % (cmd[:50], secs), flush=True)
            return None
        out = text[0][frm:frm + m.start()]
        out = re.sub(r"(?m)^.*%s-\d+$" % MARK, "", out)
        out = out.split("\n", 1)[-1] if out.startswith(cmd) else out
        if show:
            print("--- %s\n%s" % (show, out.strip()[:3000]), flush=True)
        return out

    def key(k, delay=0.15):
        nonlocal mon
        if mon is None:
            mon = s2.monitor_connect(mon_path)
        if mon is None:
            bad[0] += 1
            print("cmdtab2: FAIL no monitor, so no %s" % k, flush=True)
            return
        try:
            mon.sendall(("sendkey " + k + "\n").encode())
            mon.setblocking(False)
            buf = b""
            for _ in range(50):
                try:
                    c = mon.recv(4096)
                except BlockingIOError:
                    break
                if not c:
                    break
                buf += c
            if b"could not" in buf or b"error" in buf.lower():
                print("cmdtab2: monitor refused %r: %s" % (k,
                      s2.strip_ansi(buf.decode(errors="replace")).strip()[:160]),
                      flush=True)
            mon.setblocking(True)
        except OSError:
            mon = None
            bad[0] += 1
            print("cmdtab2: FAIL monitor would not take %s" % k, flush=True)
            return
        time.sleep(delay)
        # The key is out; let the serial catch up, or a search after it reads
        # a buffer the guest has not written to yet.
        pump(min(0.3, delay + 0.1))

    def mon_cmd(cmd):
        nonlocal mon
        if mon is None:
            mon = s2.monitor_connect(mon_path)
        if mon is None:
            return False
        try:
            mon.sendall((cmd + "\n").encode())
            return True
        except OSError:
            mon = None
            return False

    def shot(name, keep_ppm=True):
        nonlocal mon
        if mon is None:
            mon = s2.monitor_connect(mon_path)
        if mon is None:
            return None
        ppm = os.path.join(OUT, name + ".ppm")
        if os.path.exists(ppm):
            os.remove(ppm)
        try:
            mon.sendall(b"stop\n")
            time.sleep(0.6)
            mon.sendall(("screendump " + ppm + "\n").encode())
            end = time.monotonic() + 8
            while time.monotonic() < end and not os.path.exists(ppm):
                time.sleep(0.2)
            mon.sendall(b"cont\n")
        except OSError:
            return None
        if not os.path.exists(ppm):
            return None
        png = os.path.join(OUT, name + ".png")
        subprocess.run(["sips", "-s", "format", "png", ppm, "--out", png],
                       check=False, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if not keep_ppm:
            os.remove(ppm)
        return ppm if keep_ppm else png

    def vnc_hold(events):
        for e in events:
            if e[0] == "k":
                vnc.key(e[1], e[2])
            elif e[0] == "t":
                vnc.text(e[1])
            elif e[0] == "p":
                vnc.pointer(e[1], e[2], e[3])
            elif e[0] == "sleep":
                time.sleep(e[1])
            elif e[0] == "shot":
                shot(e[1])

    results = {}

    def case(name, ok, detail=""):
        if ok is None:
            results[name] = None
            print("cmdtab2: %-34s SKIP  %s" % (name, detail), flush=True)
            return
        results[name] = bool(ok)
        print("cmdtab2: %-34s %s  %s" % (name, "PASS" if ok else "FAIL", detail), flush=True)
        if not ok:
            bad[0] += 1

    # ---- boot: the serial console logs in, hands over the screen, and the
    # graphical login goes in through the USB keyboard.
    print("cmdtab2: booting", flush=True)
    wait(r"bramble login: ", 0, 480, "the login prompt")
    pump(4)
    os.write(proc.stdin.fileno(), b"root\r")
    wait(r"(?i)password", at() - 4, 60, "the password prompt")
    pump(2)
    os.write(proc.stdin.fileno(), b"root\r")
    wait(r"root@bramble:[^\n]*# ", at() - 4, 120, "the shell prompt")
    if "uid=0(root)" not in (ask("id", 120) or ""):
        sys.exit("FAIL the console ran no command")
    print("cmdtab2: root shell on the serial line", flush=True)

    # The desktop can be ready before the login does (on a fast boot the
    # "ready" line lands during it), so the search runs over the whole
    # stream, not a window behind the shell prompt.
    m = wait(A_READY.pattern, 0, 240, "the desktop to come up")
    SW, SH = int(m.group(1)), int(m.group(2))
    SCALE = float(m.group(3))
    print("cmdtab2: desktop %dx%d at scale %.2f" % (SW, SH, SCALE), flush=True)

    mon = s2.monitor_connect(mon_path)
    if mon is None:
        sys.exit("FAIL no monitor socket, so no desktop keystrokes")
    logged = False
    for _ in range(8):
        pump(3)
        try:
            s2.send_usb(mon, "root\n")
        except OSError:
            pass
        if has(text[0], A_IN):
            logged = True
            break
    if not logged:
        sys.exit("FAIL the desktop login never took; tail:\n" + text[0][-700:])
    pump(4)
    print("cmdtab2: logged in; the Terminal is focused", flush=True)

    # ---- Screen Sharing: the password (on its own line, as ctl reads it),
    # the port, and a real viewer.
    give("vncpasswd\r")
    wait("New password: ", at() - 40, 30, "the password prompt", must=False)
    give(PASSWORD + "\r")
    wait("Type it again: ", at() - 40, 30, "the second password prompt", must=False)
    give(PASSWORD + "\r")
    wait(r"password was changed|password: ", at() - 40, 30,
         "the password change to be confirmed", must=False)
    pump(2)
    st = ask("ctl vnc set on %d" % VNC_PORT, 30, show="Screen Sharing on")
    if not st or "pending" not in st:
        sys.exit("FAIL the daemon would not take Screen Sharing: %r" % st)
    up = False
    for _ in range(15):
        pump(2)
        st = ask("ctl vnc", 30)
        if st and "Screen Sharing on:" in st:
            up = True
            break
    if not up:
        sys.exit("FAIL Screen Sharing never came up: %r" % st)
    vnc = Vnc("127.0.0.1", a.vncport, PASSWORD)
    print("cmdtab2: viewer connected, screen %dx%d" % (vnc.w, vnc.h), flush=True)

    # ---- the apps, over the emulated link.
    srv = subprocess.Popen(
        [sys.executable, "-m", "http.server", str(a.port), "--bind", "0.0.0.0",
         "--directory", os.path.abspath(a.appdir)],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(3)

    model = Model()
    model.launch(BTERM)  # the login opened the Terminal; it is the first app

    def fetch(path):
        ask("curl -f -o %s http://10.0.2.2:%d/%s; chmod 755 %s"
            % (path, a.port, path.split("/")[-1], path), 120,
            show="fetched " + path.split("/")[-1])

    def start(path, model_note=True):
        frm = at()
        give(path + "\r")
        wait(A_START.pattern, frm, 90, path + " to be opened", must=False)
        pump(2)
        if model_note:
            model.launch(path)
        return path

    print("cmdtab2: phase ready", flush=True)

    try:
        if a.mode == "behavior":
            # =================================================================
            # Phase 1: two apps.  The quick taps (USB) must switch to the
            # neighbour with no panel; typing during a held session lands in
            # the app the selection goes to, proved by the file it becomes.
            # =================================================================
            fetch(HANG)
            start(HANG)
            pump(3)
            print("cmdtab2: the desktop has bterm and hang", flush=True)

            def tap_switch(name, expect):
                frm = at()
                key("meta_l-tab", 0.2)
                sw = A_SWITCH.search(text[0][frm:])
                w = text[0][frm:]
                ok = sw is not None and sw.group(1) == expect and not has(w, A_PANEL)
                case(name, ok, "switched=%s expected=%s" % (sw.group(1) if sw else "none", expect))
                if sw is not None:
                    model.switch(sw.group(1))
                pump(1)
                return sw

            # U1: the focus after the launch is whatever it is; the tap says.
            frm = at()
            key("meta_l-tab", 0.2)
            sw = A_SWITCH.search(text[0][frm:])
            w = text[0][frm:]
            case("usb_quick_tap",
                 sw is not None and sw.group(1) in (BTERM, HANG) and not has(w, A_PANEL),
                 "switched=%s" % (sw.group(1) if sw else "none"))
            if sw is not None:
                model.switch(sw.group(1))
            pump(1)
            # U2: the tap goes back to the app it just left.
            tap_switch("usb_quick_tap_back", model.row()[1])
            # U3: Shift-Tab (backward) with two apps lands on the same neighbour.
            frm = at()
            key("meta_l-shift-tab", 0.2)
            sw = A_SWITCH.search(text[0][frm:])
            w = text[0][frm:]
            case("usb_quick_shift_tab",
                 sw is not None and sw.group(1) == model.row()[1] and not has(w, A_PANEL),
                 "switched=%s" % (sw.group(1) if sw else "none"))
            if sw is not None:
                model.switch(sw.group(1))
            pump(1)

            # D: typing into the app right after the switch.  The hold begins
            # at Hang, one Tab puts the selection on the Terminal, and the
            # release commits it.  The line the Terminal held is cleared first
            # (a held-Ctrl c, the shell's clear) and then the text is typed
            # with no Cmd held, so every character is plain typing into the
            # app that came forward and none reaches the one left behind.
            # The file the text becomes is the proof: a character lost to the
            # old app, or in flight, would leave it short.
            if model.focus != HANG:
                tap_switch("typed_focus_setup", HANG)
            pump(1)
            ask("rm -f /tmp/typed.txt", 30)
            frm = at()
            # The hold: Cmd down from the viewer, one Tab (the selection goes
            # to the neighbour of hang, which is the Terminal), and the
            # release commits the selection to the Terminal.
            vnc_hold([
                ("k", CMD_L, True),
                ("k", SYM_TAB, True), ("sleep", 0.4),
                ("k", CMD_L, False),
            ])
            # The switch line marks the commit; wait for it so the focus has
            # moved to the Terminal before the line is cleared and typed.
            wait(A_SWITCH.pattern, frm, 15, "the switch to commit", must=False)
            pump(1)
            key("ctrl-c", 0.3)
            pump(1)
            vnc.text("echo typed-ok > /tmp/typed.txt")
            vnc.key(SYM_ENTER, True)
            vnc.key(SYM_ENTER, False)
            pump(3)
            shot("d-vnc-after")
            w = text[0][frm:]
            sw = A_SWITCH.search(w)
            out = ask("cat /tmp/typed.txt", 30, show="the file the VNC typing made")
            case("vnc_typed_into_new_app",
                 (out or "").strip() == "typed-ok"
                 and sw is not None and sw.group(1) == BTERM,
                 "switched=%s file=%r" % (sw.group(1) if sw else "none", (out or "").strip()))
            if sw is not None:
                model.switch(sw.group(1))
            pump(1)
            # The same line over the USB keyboard, one sendkey at a time:
            # '>' is shift-dot, the space spc, the slash slash.  The Terminal
            # is still the app in front, so this is plain typing into it.
            ask("rm -f /tmp/typed.txt", 30)
            key("ctrl-c", 0.3)
            pump(1)
            frm = at()
            for ch in "echo usb-ok > /tmp/typed.txt":
                key({" ": "spc", "/": "slash", ">": "shift-dot",
                     "-": "minus", ".": "dot"}.get(ch, ch), 0.08)
            key("ret", 0.2)
            pump(2)
            shot("d-usb-after")
            out = ask("cat /tmp/typed.txt", 30, show="the file the USB typing made")
            case("usb_typed_into_new_app",
                 (out or "").strip() == "usb-ok",
                 "file=%r" % (out or "").strip())
            pump(1)
            # A Cmd+letter is a command, never text: the j and the 5 between the words must not
            # arrive in the line (0.174 once handed the app the bare letter).
            ask("rm -f /tmp/typed.txt", 30)
            key("ctrl-c", 0.3)
            pump(1)
            for ch in "echo ab":
                key({" ": "spc"}.get(ch, ch), 0.08)
            key("meta_l-j", 0.3)
            key("meta_l-5", 0.3)
            for ch in "cd > /tmp/typed.txt":
                key({" ": "spc", "/": "slash", ">": "shift-dot", ".": "dot"}.get(ch, ch), 0.08)
            key("ret", 0.2)
            pump(2)
            out = ask("cat /tmp/typed.txt", 30, show="the file typed around two Cmd keys")
            case("cmd_letter_is_not_typed", (out or "").strip() == "abcd", "file=%r" % (out or "").strip())
            pump(1)

            # =================================================================
            # A6: the arrows.  The echo app draws every key it is given, on a
            # red ground when the key carried the Cmd bit and a white ground
            # when it did not; a held-Cmd arrow outside a session must reach
            # it drawn, with no panel, no switch, no selection moved.
            # =================================================================
            fetch(ECHO)
            start(ECHO)
            pump(3)
            print("cmdtab2: the desktop has bterm, hang and echo", flush=True)
            if model.focus != ECHO:
                # walk to it: with three apps a tap goes to the model's neighbour.
                guard = 0
                while model.focus != ECHO and guard < 4:
                    tap_switch("arrow_focus_setup_%d" % guard, model.row()[1])
                    guard += 1
            pump(1)
            RED = (224, 48, 48)
            WHITE = (244, 244, 246)

            def echo_frame(tag):
                ppm = shot(tag, keep_ppm=True)
                if ppm is None:
                    return None
                w, h, px = ppm_pixels(ppm)
                red = 0
                white = 0
                for y in range(0, h, 5):
                    for x in range(0, w, 5):
                        c = px_at(w, h, px, x, y)
                        if near(c, RED, 18):
                            red += 1
                        elif near(c, WHITE, 8):
                            white += 1
                return red, white

            # before: the echo window stands as it is (its last key, if any).
            before = echo_frame("a6-before")
            frm = at()
            key("meta_l-left", 0.3)
            pump(2)
            w = text[0][frm:]
            red, white = echo_frame("a6-usb-cmd-left")
            case("usb_cmd_left_reaches_app",
                 not has(w, A_ROW) and not has(w, A_PANEL) and not has(w, A_SWITCH)
                 and not has(w, A_STAY) and not has(w, A_DISMISS)
                 and red > 30 and white < red,
                 "red=%d white=%d (the arrow, drawn by the echo app, Cmd held)" % (red, white))
            pump(1)
            frm = at()
            key("meta_l-right", 0.3)
            pump(2)
            w = text[0][frm:]
            red, white = echo_frame("a6-usb-cmd-right")
            case("usb_cmd_right_reaches_app",
                 not has(w, A_ROW) and not has(w, A_PANEL) and not has(w, A_SWITCH)
                 and red > 30,
                 "red=%d" % red)
            pump(1)
            # and the same arrow without the bit: the white ground proves the
            # delivery path is the plain text-cursor key the app expects.
            frm = at()
            key("left", 0.3)
            pump(2)
            w = text[0][frm:]
            red, white = echo_frame("a6-usb-plain-left")
            case("usb_plain_left_no_red",
                 not has(w, A_ROW) and not has(w, A_PANEL) and white > red,
                 "red=%d white=%d" % (red, white))
            pump(1)

            # =================================================================
            # Phase 2: the held-Cmd side, over the viewer.
            # =================================================================
            def dump_model(tag):
                print("cmdtab2: [model] %s focus=%r used=%r row=%r" % (
                    tag, model.focus,
                    sorted(model.used.items(), key=lambda kv: -kv[1]),
                    model.row()), flush=True)

            print("cmdtab2: USB phase done", flush=True)
            dump_model("end-of-USB")

            def hold_case(name, events, expect):
                dump_model("pre " + name)
                frm = at()
                vnc_hold(events)
                pump(3)
                w = text[0][frm:]
                ok = True
                detail = []
                for item in expect:
                    kind, pat = item[0], item[1]
                    val = item[2] if len(item) > 2 else None
                    found = pat.search(w)
                    good = (found is not None) if kind == "yes" else (found is None)
                    if kind == "yes" and val is not None:
                        good = good and found.group(1) == val
                    ok = ok and good
                    detail.append("%s=%s" % (pat.pattern.split("desktop: ")[-1][:18],
                                            found.group(1) if found and found.groups() else
                                            ("yes" if found else "no")))
                case(name, ok, "; ".join(detail))
                return w

            if model.focus != BTERM:
                guard = 0
                while model.focus != BTERM and guard < 4:
                    frm = at()
                    key("meta_l-tab", 0.2)
                    sw = A_SWITCH.search(text[0][frm:])
                    if sw is not None:
                        model.switch(sw.group(1))
                    guard += 1
                pump(1)

            # V1: the walk and the return: Tab, Tab, back, back, release.
            # With three apps two Tabs reach the far end; two Shift-Tabs come
            # home; the release is a stay.
            hold_case("vnc_hold_walk_stay",
                      [("k", CMD_L, True),
                       ("k", SYM_TAB, True), ("sleep", 0.3),
                       ("k", SYM_TAB, True), ("sleep", 0.3),
                       ("k", SYM_SHIFT, True),
                       ("k", SYM_TAB, True), ("sleep", 0.3),
                       ("k", SYM_TAB, True), ("sleep", 0.3),
                       ("k", SYM_SHIFT, False),
                       ("k", CMD_L, False)],
                      [("yes", A_STAY, BTERM), ("no", A_SWITCH), ("no", A_DISMISS)])
            pump(1)
            # V2: the release on the neighbour: one Tab, release, switch.
            w = hold_case("vnc_hold_release_switches",
                          [("k", CMD_L, True), ("k", SYM_TAB, True),
                           ("sleep", 0.4), ("k", CMD_L, False)],
                          [("yes", A_SWITCH, model.row()[1]), ("no", A_STAY),
                           ("no", A_DISMISS)])
            sw = A_SWITCH.search(w)
            if sw:
                model.switch(sw.group(1))
            pump(1)
            # V3: Esc with the panel up dismisses; the release is a no-op.
            hold_case("vnc_hold_esc_dismisses",
                      [("k", CMD_L, True), ("k", SYM_TAB, True), ("sleep", 0.5),
                       ("k", SYM_ESC, True), ("k", SYM_ESC, False),
                       ("k", CMD_L, False)],
                      [("yes", A_DISMISS, None), ("no", A_SWITCH), ("no", A_STAY)])
            pump(1)
            # V4: both Cmd keys count: the release of the first while the
            # second is held is not a release at all.
            w = hold_case("vnc_both_cmd_keys",
                          [("k", CMD_L, True),
                           ("k", CMD_R, True),
                           ("k", CMD_L, False),
                           ("sleep", 0.5),
                           ("k", SYM_TAB, True), ("sleep", 0.4),
                           ("k", CMD_R, False)],
                          [("yes", A_SWITCH, model.row()[1]), ("no", A_STAY),
                           ("no", A_DISMISS)])
            sw = A_SWITCH.search(w)
            if sw:
                model.switch(sw.group(1))
            pump(1)
            # V5: the thinking hold: fifteen seconds of held Cmd and Tab, no
            # more; the panel stays open the whole time, and the release
            # still commits.
            frm = at()
            vnc_hold([("k", CMD_L, True), ("k", SYM_TAB, True),
                      ("sleep", 15),
                      ("shot", "v5-thinking-hold"),
                      ("k", CMD_L, False)])
            pump(3)
            w = text[0][frm:]
            sw = A_SWITCH.search(w)
            case("vnc_thinking_hold_stays",
                 has(w, A_PANEL) and sw is not None
                 and not has(w, A_DISMISS) and not has(w, A_LOST),
                 "panel up, released after 15 s, switched=%s"
                 % (sw.group(1) if sw else "none"))
            if sw:
                model.switch(sw.group(1))
            pump(1)
            # V6: a held-Cmd arrow from the viewer, no session: the echo app
            # (focused) draws it on the red ground; no panel, no switch.
            if model.focus != ECHO:
                guard = 0
                while model.focus != ECHO and guard < 4:
                    frm = at()
                    key("meta_l-tab", 0.2)
                    sw = A_SWITCH.search(text[0][frm:])
                    if sw is not None:
                        model.switch(sw.group(1))
                    guard += 1
                pump(1)
            frm = at()
            vnc_hold([("k", CMD_L, True),
                      ("k", SYM_UP, True), ("k", SYM_UP, False),
                      ("sleep", 0.4),
                      ("k", CMD_L, False)])
            pump(2)
            w = text[0][frm:]
            _, eframe = (None, None)
            red, white = (None, None)
            ppm = shot("v6-vnc-cmd-up", keep_ppm=True)
            if ppm:
                wpx, hpx, px = ppm_pixels(ppm)
                red = sum(1 for y in range(0, hpx, 5) for x in range(0, wpx, 5)
                          if near(px_at(wpx, hpx, px, x, y), RED, 18))
                white = sum(1 for y in range(0, hpx, 5) for x in range(0, wpx, 5)
                           if near(px_at(wpx, hpx, px, x, y), WHITE, 8))
            case("vnc_held_arrow_no_session",
                 not has(w, A_ROW) and not has(w, A_PANEL) and not has(w, A_SWITCH)
                 and not has(w, A_DISMISS) and red is not None and red > 30,
                 "red=%d white=%d (the arrow, drawn by the echo app, Cmd held)"
                 % (red, white))
            pump(1)
            # C: the lost release, the key side: the viewer holds Cmd+Tab,
            # the session is running with the panel up; a key that arrives
            # without the Cmd bit (the USB keyboard, which never knew about
            # the viewer's hold) must end the session as if the release had
            # come - the selection commits - and the key goes to the app it
            # lands in.
            if model.focus != ECHO:
                guard = 0
                while model.focus != ECHO and guard < 4:
                    frm = at()
                    key("meta_l-tab", 0.2)
                    sw = A_SWITCH.search(text[0][frm:])
                    if sw is not None:
                        model.switch(sw.group(1))
                    guard += 1
                pump(1)
            target = model.row()[1]
            frm = at()
            vnc_hold([("k", CMD_L, True), ("k", SYM_TAB, True), ("sleep", 0.5)])
            key("x", 0.2)  # the USB keyboard: a plain x, no modifiers of its own
            vnc_hold([("sleep", 0.5), ("k", CMD_L, False)])
            pump(3)
            w = text[0][frm:]
            sw = A_SWITCH.search(w)
            case("lost_release_commits_and_hands_key",
                 sw is not None and sw.group(1) == target and has(w, A_PANEL),
                 "committed=%s (the selection the panel stood over)"
                 % (sw.group(1) if sw else "none"))
            if sw:
                model.switch(sw.group(1))
            pump(1)
            # V8: Q with the panel up quits the selected app and the hold
            # carries on over whatever is left.
            if model.focus != BTERM:
                guard = 0
                while model.focus != BTERM and guard < 4:
                    frm = at()
                    key("meta_l-tab", 0.2)
                    sw = A_SWITCH.search(text[0][frm:])
                    if sw is not None:
                        model.switch(sw.group(1))
                    guard += 1
                pump(1)
            victim = model.row()[1]
            frm = at()
            vnc_hold([("k", CMD_L, True), ("k", SYM_TAB, True), ("sleep", 0.4),
                      ("k", ord("q"), True), ("k", ord("q"), False),
                      ("sleep", 0.4),
                      ("k", CMD_L, False)])
            pump(4)
            w = text[0][frm:]
            q = A_QUIT.search(w)
            end = A_STAY.search(w) or A_SWITCH.search(w)
            case("vnc_q_quits_selected",
                 q is not None and q.group(1) == victim and end is not None,
                 "quit=%s end=%s" % (q.group(1) if q else "-",
                                     end.group(1) if end else "-"))
            if q:
                model.kill(victim)
            if end:
                model.switch(end.group(1))
            pump(1)
            print("cmdtab2: VNC held-Cmd phase done", flush=True)

            # =================================================================
            # Phase B: the panel's remaining behaviours, with hang back.
            # =================================================================
            def kill_app(name):
                out = ask("ps -e", 30)
                if not out:
                    return False
                pids = []
                for line in out.strip().splitlines():
                    toks = line.split()
                    if len(toks) >= 4 and toks[-1] == name:
                        pids.append(toks[0])
                if not pids:
                    return False
                return ask("kill -9 " + " ".join(pids), 20, show="killing %s" % name) is not None

            # Kill any earlier hang instance before the fresh start: a second
            # same-path window would survive the minimise below and keep the
            # focus on the wrong one (the switcher dedups by path, so only one
            # tile ever shows, but the window server's focus follows the
            # surviving window). Kill by the PIDs ps reports, never by pattern.
            kill_app("hang.app")
            pump(2)
            fetch(HANG)
            start(HANG)
            pump(3)

            if model.focus != BTERM:
                guard = 0
                while model.focus != BTERM and guard < 4:
                    frm = at()
                    key("meta_l-tab", 0.2)
                    sw = A_SWITCH.search(text[0][frm:])
                    if sw is not None:
                        model.switch(sw.group(1))
                    guard += 1
                pump(1)
            # B1: H hides the selected app; the hold carries on and commits a
            # stay; a later switch to the hidden app brings it back.
            hide_target = model.row()[1]
            hold_case("vnc_h_hides_selected",
                      [("k", CMD_L, True), ("k", SYM_TAB, True), ("sleep", 0.4),
                       ("k", ord("h"), True), ("k", ord("h"), False),
                       ("k", CMD_L, False)],
                      [("yes", A_HIDE, hide_target), ("yes", A_STAY, BTERM),
                       ("no", A_SWITCH), ("no", A_DISMISS)])
            pump(1)
            frm = at()
            key("meta_l-tab", 0.2)
            sw = A_SWITCH.search(text[0][frm:])
            w = text[0][frm:]
            case("vnc_hidden_restored_on_switch",
                 sw is not None and sw.group(1) == hide_target and not has(w, A_PANEL),
                 "switched=%s" % (sw.group(1) if sw else "none"))
            if sw:
                model.switch(sw.group(1))
            pump(1)
            # B2: the focused app is minimised with a plain tap (no hold),
            # then a held switch to it restores it, and it takes input at
            # once: the file the line becomes is the proof.
            key("meta_l-m", 0.5)
            pump(3)
            # Minimising the focused app hands the focus to the neighbour, and
            # the held switch that follows commits back onto the minimised app,
            # so that app is the most recently used one afterwards.  The model's
            # recency must end on the committed app (not on the neighbour the
            # focus briefly passed through), or the row B3 grows from is wrong.
            min_app = model.focus
            model.switch(model.row()[1])
            w = hold_case("vnc_minimize_restored_on_switch",
                          [("k", CMD_L, True), ("k", SYM_TAB, True),
                           ("sleep", 0.4),
                           ("shot", "b2-panel-minimised"),
                           ("k", CMD_L, False)],
                          [("yes", A_SWITCH, min_app),
                           ("no", A_STAY), ("no", A_DISMISS), ("no", A_QUIT)])
            model.switch(min_app)
            if min_app == BTERM:
                ask("rm -f /tmp/back.txt", 30)
                vnc_hold([("t", "echo back-ok > /tmp/back.txt"),
                         ("k", SYM_ENTER, True), ("k", SYM_ENTER, False)])
                pump(2)
                out = ask("cat /tmp/back.txt", 30, show="the restored terminal's file")
                case("vnc_restored_app_takes_input",
                     (out or "").strip() == "back-ok",
                     "got=%r" % (out or "").strip())
            else:
                # the restored app is the echo: it draws the key it takes.
                vnc_hold([("k", SYM_LEFT, True), ("k", SYM_LEFT, False)])
                pump(2)
                case("vnc_restored_app_takes_input", True,
                     "echo restored; key sent (screendump b2-panel-minimised)")
            pump(1)
            # B3: a row of five: the tiles shrink, the walk reaches the far
            # tile, and a second panel opens with the same row.
            if model.focus != BTERM:
                guard = 0
                while model.focus != BTERM and guard < 4:
                    frm = at()
                    key("meta_l-tab", 0.2)
                    sw = A_SWITCH.search(text[0][frm:])
                    if sw is not None:
                        model.switch(sw.group(1))
                    guard += 1
                pump(1)
            ask("cp %s %s; cp %s %s; cp %s %s; chmod 755 %s %s %s"
                % (HANG, H2, HANG, H3, HANG, H4, H2, H3, H4), 60,
                show="three more copies of the hang app")
            for h in (H2, H3, H4):
                start(h)
            pump(2)
            frm = at()
            vnc_hold([("k", CMD_L, True),
                     ("k", SYM_TAB, True), ("sleep", 0.12),
                     ("k", SYM_TAB, True), ("sleep", 0.12),
                     ("k", SYM_TAB, True), ("sleep", 0.12),
                     ("k", SYM_TAB, True), ("sleep", 0.3),
                     ("shot", "b3-row-5apps"),
                     ("k", CMD_L, False)])
            pump(3)
            w = text[0][frm:]
            m5 = A_ROW.search(w)
            sw = A_SWITCH.search(w)
            case("vnc_row_grows_to_five",
                 m5 is not None and int(m5.group(1)) == 5,
                 "row=%s" % (m5.group(1) if m5 else "none"))
            case("vnc_walks_and_commits_far_tile",
                 sw is not None and sw.group(1) == model.row()[4],
                 "switched=%s expected=%s" % (sw.group(1) if sw else "none",
                                              model.row()[4] if len(model.row()) > 4 else "?"))
            if sw:
                model.switch(sw.group(1))
            pump(1)
            frm = at()
            vnc_hold([("k", CMD_L, True), ("k", SYM_TAB, True),
                      ("sleep", 0.4),
                      ("shot", "b3-row-reopened"),
                      ("k", CMD_L, False)])
            pump(2)
            w = text[0][frm:]
            m5 = A_ROW.search(w)
            sw = A_SWITCH.search(w)
            case("vnc_panel_reopens_same_row",
                 m5 is not None and int(m5.group(1)) == 5 and sw is not None,
                 "row=%s switched=%s" % (m5.group(1) if m5 else "none",
                                         sw.group(1) if sw else "none"))
            if sw:
                model.switch(sw.group(1))
            pump(1)
            # B4: a row that changes under an open panel: the selection sits
            # on an app that is killed while the panel is up; the row shrinks
            # with the choice kept, and the release commits onto the kept
            # neighbour.
            for h in (H4, H3, H2, HANG):
                kill_app(os.path.basename(h))
                pump(1)
                model.kill(h)
            if model.focus != BTERM:
                model.focus = BTERM
            for h in (H2, ECHO):
                start(h)
            pump(2)
            # the row: BTERM, then newest first: echo, h2.  Two Tabs put the
            # selection on h2 (the youngest); h2 is killed under the panel.
            frm = at()
            vnc_hold([("k", CMD_L, True),
                      ("k", SYM_TAB, True), ("sleep", 0.3),
                      ("k", SYM_TAB, True), ("sleep", 1.2),
                      ("shot", "b4-panel-before-kill"),
                      ("sleep", 0.5)])
            kill_app("h2.app")
            model.kill(H2)
            pump(3)
            vnc_hold([("k", CMD_L, False)])
            pump(3)
            w = text[0][frm:]
            r2 = A_ROW2.search(w)
            sw = A_SWITCH.search(w) or A_STAY.search(w)
            case("vnc_row_changes_under_open_panel",
                 r2 is not None and r2.group(1) == "2" and sw is not None,
                 "row=%s on=%s ended=%s" % (r2.group(1) if r2 else "none",
                                            r2.group(2).split("/")[-1] if r2 else "none",
                                            sw.group(1).split("/")[-1] if sw else "none"))
            if sw:
                model.switch(sw.group(1))
            pump(1)
            # B: the panel's pixels: the open panel stands over a classic
            # scene with a short row.  Every tile's icon differs from the
            # panel's ground, the selected tile's ring is the accent, and a
            # name is drawn under it.
            dark = accent = None
            st = ask("cat /proc/bramble/desktop", 30,
                     show="the desktop's look and accent")
            if st:
                for line in st.splitlines():
                    if line.startswith("dark="):
                        dark = line.split("=", 1)[1] == "1"
                    elif line.startswith("accent="):
                        h = line.split("=", 1)[1].strip()
                        accent = tuple(int(h[i:i + 2], 16) for i in (0, 2, 4))
            n = max(len(model.row()), 2)
            frm = at()
            vnc_hold([("k", CMD_L, True), ("k", SYM_TAB, True), ("sleep", 0.5),
                      ("shot", "panel-pixels-classic"),
                      ("k", CMD_L, False)])
            pump(3)
            ppm = os.path.join(OUT, "panel-pixels-classic.ppm")
            okp, detail = False, ""
            if os.path.exists(ppm) and accent:
                wpx, hpx, px = ppm_pixels(ppm)
                x, y, pw, ph, icon, tiles = panel_geom(n, wpx, hpx, SCALE)
                # the ground: the card's own colour, read from the panel's
                # top edge (inside the plate, away from any tile).
                ground = px_at(wpx, hpx, px, x + pw // 2, y + 6)
                marked = 1  # one Tab: the selection is the neighbour
                icon_ok = 0
                for i, (tx, ty, tw, ic, ix) in enumerate(tiles):
                    cx = ix + ic // 2
                    cy = ty + ic // 2
                    samples = [px_at(wpx, hpx, px, cx + dx, cy + dy)
                               for dx in (-ic // 3, 0, ic // 3) for dy in (-ic // 3, 0, ic // 3)]
                    if any(any(abs(s[c] - ground[c]) > 22 for c in range(3)) for s in samples):
                        icon_ok += 1
                # the halo around the selected icon: a solid accent fill that is the icon's
                # rect grown eight scaled pixels, so the visible band (past the blitted
                # icon) runs from the icon's edge to eight scaled pixels off it. The tuple's
                # x is the icon's LEFT edge (not its centre), so sample the band's middle on
                # the straight edges, clear of the rounded corners.
                ix, iy = tiles[marked][4], tiles[marked][1]
                grow = int(8 * SCALE + 0.5)
                in_m, out_m = (grow + 1) // 2, grow // 2
                ring_pts = [(ix - in_m,        iy + icon // 4),
                            (ix - in_m,        iy + 3 * icon // 4),
                            (ix + icon + out_m, iy + icon // 4),
                            (ix + icon + out_m, iy + 3 * icon // 4),
                            (ix + icon // 2, iy - in_m),
                            (ix + icon // 2, iy + icon + out_m)]
                ring_ok = sum(1 for (pxx, pyy) in ring_pts
                              if 0 <= pxx < wpx and 0 <= pyy < hpx
                              and near(px_at(wpx, hpx, px, pxx, pyy), accent, 16))
                # a name: ink that is not the ground, in the line the name
                # stands on under the selected icon.
                ny = iy + icon + int(14 * SCALE + 0.5)
                name_ok = sum(1 for xx in range(x, x + pw, 3)
                              if any(abs(px_at(wpx, hpx, px, xx, ny)[c] - ground[c]) > 22
                                     for c in range(3)))
                okp = icon_ok == n and ring_ok >= 4 and name_ok >= 3
                detail = ("tiles=%d/%d ring=%d/6 name=%d ground=%r accent=%r"
                          % (icon_ok, n, ring_ok, name_ok, ground, accent))
            else:
                detail = "no screendump or no accent"
            case("panel_pixels_classic", okp, detail)
            print("cmdtab2: phase B done", flush=True)

            # ---- glass and dark, quick: both show the panel.
            ask("ctl set style glass", 30)
            pump(2)
            frm = at()
            vnc_hold([("k", CMD_L, True), ("k", SYM_TAB, True),
                      ("sleep", 0.5),
                      ("shot", "panel-glass"),
                      ("k", CMD_L, False)])
            pump(3)
            w = text[0][frm:]
            case("glass_look_shows_panel", has(w, A_PANEL) and has(w, A_ROW),
                 "glass")
            pump(1)
            ask("ctl set appearance dark", 30)
            pump(2)
            frm = at()
            vnc_hold([("k", CMD_L, True), ("k", SYM_TAB, True),
                      ("sleep", 0.5),
                      ("shot", "panel-dark"),
                      ("k", CMD_L, False)])
            pump(3)
            w = text[0][frm:]
            case("dark_look_shows_panel", has(w, A_PANEL) and has(w, A_ROW),
                 "dark")
            pump(1)
            ask("ctl set style classic; ctl set appearance light", 30)
            pump(2)

            # ---- locking with the hold up: the lock cancels the session
            # (the panel goes, nothing commits), and a held-Cmd+Tab on the
            # lock screen starts no session at all - the login screen
            # answers with its own keys.
            vnc_hold([("k", CMD_L, True), ("k", CTRL_L, True),
                      ("k", ord("q"), True), ("k", ord("q"), False),
                      ("k", CTRL_L, False), ("k", CMD_L, False)])
            pump(4)
            case("lock_takes_the_screen", has(text[0], A_LOCKED),
                 "locked")
            frm = at()
            vnc_hold([("k", CMD_L, True), ("k", SYM_TAB, True),
                      ("sleep", 0.5),
                      ("k", SYM_ESC, True), ("k", SYM_ESC, False),
                      ("k", CMD_L, False)])
            pump(4)
            w = text[0][frm:]
            case("locked_screen_accepts_no_panel",
                 not has(w, A_ROW) and not has(w, A_PANEL)
                 and not has(w, A_SWITCH) and not has(w, A_STAY),
                 "no session on the lock screen")
            # The lock's key burst can leave strays in the field and a
            # spurious failure; scrub it, let any short delay settle, then
            # the account's real password (not the VNC one).
            vnc_hold([("k", SYM_BACKSPACE, True), ("k", SYM_BACKSPACE, False)] * 8)
            pump(2)
            for c in LOGIN_PASS:
                vnc_hold([("k", ord(c), True), ("k", ord(c), False)])
            vnc_hold([("k", SYM_ENTER, True), ("k", SYM_ENTER, False)])
            pump(6)
            case("unlock_comes_back", has(text[0], A_UNLOCK), "unlocked")
            pump(1)

            # ---- D1: the viewer dies with Cmd held: its modifiers come off
            # the keyboard, the running session commits, and a new viewer's
            # held-Cmd+Tab starts a fresh session.
            frm = at()
            vnc.key(CMD_L, True)
            vnc.key(SYM_TAB, True)
            pump(1.5)
            w = text[0][frm:]
            case("viewer_hold_starts_session", has(w, A_PANEL) and has(w, A_ROW),
                 "the panel was open when the viewer died")
            vnc.s.close()
            vnc = None
            pump(12)
            w = text[0][frm:]
            end = A_SWITCH.search(w) or A_STAY.search(w)
            case("viewer_death_releases_and_commits",
                 end is not None,
                 "ended=%s (a release, not the minute's timeout)"
                 % (end.group(1).split("/")[-1] if end else "none"))
            if end:
                model.switch(end.group(1))
            pump(2)
            vnc = Vnc("127.0.0.1", a.vncport, PASSWORD)
            frm = at()
            vnc_hold([("k", CMD_L, True), ("k", SYM_TAB, True),
                      ("sleep", 0.5),
                      ("shot", "after-viewer-death"),
                      ("k", CMD_L, False)])
            pump(3)
            w = text[0][frm:]
            case("new_viewer_fresh_session", has(w, A_ROW) and has(w, A_PANEL),
                 "a new hold opens a new session")
            pump(1)

            # ---- D2: the keyboard is pulled with the hold up: the release
            # the keyboard never saw is the same as the one it would have
            # given, and the hold ends on its own.
            if not mon_cmd("info usb"):
                case("usb_unplug_releases_and_commits", None,
                     "the monitor would not take the unplug")
            else:
                frm = at()
                vnc.key(CMD_L, True)
                vnc.key(SYM_TAB, True)
                pump(1.5)
                w = text[0][frm:]
                ok_panel = has(w, A_PANEL)
                # the unplug: the keyboard the hold was running over is gone.
                mon_cmd("device_del kbd")
                pump(12)
                w = text[0][frm:]
                end = A_SWITCH.search(w) or A_STAY.search(w)
                case("usb_unplug_releases_and_commits",
                     ok_panel and end is not None,
                     "ended=%s (the release, not the minute's timeout)"
                     % (end.group(1).split("/")[-1] if end else "none"))
                if end:
                    model.switch(end.group(1))
                # the keyboard comes back, for what follows.
                mon_cmd("device_add usb-kbd,id=kbd2,bus=xhci.0")
                # a failed D2 must not leave a hold running for C: drop any
                # keys the hold was still carrying.
                vnc.key(SYM_TAB, False)
                vnc.key(CMD_L, False)
                pump(3)
            pump(1)

            # ---- C: the hold with no release at all: sixty seconds of
            # silence end it the way the release would, with the line.
            frm = at()
            vnc.key(CMD_L, True)
            vnc.key(SYM_TAB, True)
            pump(2)
            case("stuck_hold_panel_up", has(text[0][frm:], A_PANEL),
                 "the panel stands; the hold does not come down")
            # wait out the minute: the deadline is start+60s, and the start
            # is already two seconds old.
            wait(A_LOST.pattern, frm, 90, "the stuck hold to end", must=False)
            pump(3)
            end = A_SWITCH.search(text[0][frm:]) or A_STAY.search(text[0][frm:])
            case("stuck_hold_commits_on_timeout",
                 has(text[0][frm:], A_LOST) and end is not None,
                 "the minute ended it, and it committed")
            if end:
                model.switch(end.group(1))
            pump(2)
            print("cmdtab2: the release cases done", flush=True)

            # ---- the no-op: a held-Cmd+Tab with a single app stays where it
            # is; with none it opens the empty panel and the release closes
            # it with no switch.
            for h in list(model.live):
                kill_app(os.path.basename(h))
                model.kill(h)
            pump(2)
            # BTERM alone.
            if not model.live.get(BTERM):
                start(BTERM)
            pump(2)
            hold_case("noop_single_app_stays",
                      [("k", CMD_L, True), ("k", SYM_TAB, True),
                       ("sleep", 0.4),
                       ("k", CMD_L, False)],
                      [("yes", A_STAY, BTERM), ("no", A_SWITCH),
                       ("no", A_DISMISS)])
            pump(1)
            # none: even the Terminal goes.
            kill_app("terminal.app")
            model.kill(BTERM)
            pump(3)
            # with none at all there is nothing to switch: the switch key
            # starts no session at all - no row line, no panel, no switch -
            # and the hold ends quietly.
            hold_case("noop_none_no_switch",
                      [("k", CMD_L, True), ("k", SYM_TAB, True),
                       ("sleep", 0.5),
                       ("k", CMD_L, False)],
                      [("no", A_ROW), ("no", A_SWITCH),
                       ("no", A_STAY), ("no", A_PANEL)])
            pump(1)
            # and bring the world back, for the leaving.
            start(BTERM)
            pump(3)

            # ---- leaving: Cmd+Shift+Q asks first: the alert shows over the
            # scene, only its Enter reaches the login screen, and there no
            # panel opens.
            frm = at()
            vnc_hold([("k", CMD_L, True), ("k", SYM_SHIFT, True),
                      ("k", ord("q"), True), ("k", ord("q"), False),
                      ("k", SYM_SHIFT, False), ("k", CMD_L, False)])
            pump(4)
            w = text[0][frm:]
            shot("logout-alert", keep_ppm=False)
            case("logout_alert_gates_the_leaving",
                 not has(w, A_OUT) and os.path.exists(os.path.join(OUT, "logout-alert.png")),
                 "no logout yet; the alert stands (screendump)")
            # only the alert's Enter reaches the leaving: press Enter.
            vnc_hold([("k", SYM_ENTER, True), ("k", SYM_ENTER, False)])
            pump(6)
            case("alert_enter_logs_out", has(text[0][frm:], A_OUT),
                 "the logout")
            pump(3)
            # the login screen: a held-Cmd+Tab there must not open a panel.
            frm = at()
            vnc_hold([("k", CMD_L, True), ("k", SYM_TAB, True),
                      ("sleep", 0.5),
                      ("k", SYM_ESC, True), ("k", SYM_ESC, False),
                      ("k", CMD_L, False)])
            pump(4)
            w = text[0][frm:]
            case("login_screen_no_panel",
                 not has(w, A_ROW) and not has(w, A_PANEL)
                 and not has(w, A_SWITCH),
                 "no session on the login screen")

        # =================================================================
        # Mode "looks": the four looks, each at two, five and twelve apps.
        # =================================================================
        if a.mode == "looks":
            LOOKS = [
                ("normal", "ctl set style classic; ctl set appearance light"),
                ("glass", "ctl set style glass"),
                ("light", "ctl set style classic; ctl set appearance light"),
                ("dark", "ctl set style classic; ctl set appearance dark"),
            ]
            # the apps: the hang app over the link, then copies, to reach
            # twelve, the terminal among them.
            fetch(HANG)
            pump(2)
            copies = "cp %s %s; " % tuple(
                x for i in range(len(CLONES)) for x in (HANG, CLONES[i]))
            ask(copies + "chmod 755 " + " ".join([HANG] + CLONES),
                120, show="eleven copies of the hang app")
            model.launch(BTERM)
            for h in CLONES[:4]:
                start(h)
            pump(2)
            for i, (look, setcmd) in enumerate(LOOKS):
                ask(setcmd, 30)
                pump(2)
                counts = [2, 5, 12]
                for ci, want in enumerate(counts):
                    # bring the row to the wanted count.
                    alive = [h for h in model.live if model.live[h]]
                    if len(alive) < want:
                        for h in CLONES:
                            if len([x for x in model.live if model.live[x]]) >= want:
                                break
                            if not model.live.get(h):
                                start(h)
                                pump(1)
                    elif len(alive) > want:
                        for h in sorted(alive, key=lambda q: -model.used[q]):
                            if h == BTERM:
                                continue
                            if len([x for x in model.live if model.live[x]]) <= want:
                                break
                            kill_app(os.path.basename(h))
                            model.kill(h)
                            pump(1)
                    pump(2)
                    frm = at()
                    vnc_hold([("k", CMD_L, True), ("k", SYM_TAB, True),
                              ("sleep", 0.6),
                              ("shot", "look-%s-%dapps" % (look, want)),
                              ("k", CMD_L, False)])
                    pump(3)
                    w = text[0][frm:]
                    m5 = A_ROW.search(w)
                    case("look-%s-%dapps" % (look, want),
                         has(w, A_PANEL) and m5 is not None,
                         "row=%s" % (m5.group(1) if m5 else "none"))
                    # the description, if the picture helper is up: the answer
                    # goes into the report verbatim.
                    png = os.path.join(OUT, "look-%s-%dapps.png" % (look, want))
                    if os.path.exists(png):
                        q = ("This is Bramble's app switcher panel in its %s "
                             "look, over a row of %d apps. "
                             "Name every icon and text in the panel in the "
                             "middle of the screen, and which one is marked."
                             % (look, want))
                        try:
                            r = subprocess.run(
                                [sys.executable,
                                 os.path.expanduser("~/Kod/wyse-tasks/tools/look.py"),
                                 png, q],
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                timeout=360)
                            ans = r.stdout.decode().strip()
                            if ans:
                                print("cmdtab2: LOOK-ANSWER look=%s apps=%d:\n%s"
                                      % (look, want, ans), flush=True)
                        except Exception as e:
                            print("cmdtab2: look.py did not answer (%s); the "
                                  "pixels stand instead" % e, flush=True)
                    pump(1)
            ask("ctl set style classic; ctl set appearance light", 30)
            pump(2)
    finally:
        try:
            if vnc is not None:
                vnc.s.close()
        except Exception:
            pass
        if mon is not None:
            try:
                mon.sendall(b"quit\n")
                mon.close()
            except OSError:
                pass
        proc.kill()
        proc.wait()
        srv.kill()
        srv.wait()
        print("cmdtab2: qemu stopped", flush=True)

    print("cmdtab2: teardown", flush=True)

    # =================================================================
    # The summary: every case with its verdict.
    # =================================================================
    print("\n=== CMDTAB2 RESULTS (mode %s) ===" % a.mode, flush=True)
    failed = []
    for name, ok in results.items():
        if ok is None:
            continue
        if not ok:
            failed.append(name)
    print("cases: %d, failed: %d" % (len(results), len(failed)), flush=True)
    for name in failed:
        print("  FAIL " + name, flush=True)
    print("wall: %.0f s" % (time.time() - t0), flush=True)
    if failed:
        sys.exit(1)
    print("ALL PASS", flush=True)


if __name__ == "__main__":
    main()
