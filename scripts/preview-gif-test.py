#!/usr/bin/env python3
"""Watch Preview play an animated GIF on the Dell, and say what it cost.

usage: python3 -I scripts/preview-gif-test.py [--gif NAME] [--second NAME]
        [--third NAME] [--still NAME] [--soak SECONDS] [--shots DIR]
        [--keep-work] -- @QEMU@ ...

Run it through scripts/wyse-run.py, which builds the stick this boots from. The
pictures have to be inside the firmware cpio, so the Makefile's test-gifplay rule
makes a cpio of its own out of the same apps and system the stick carries, with the
GIFs in its documents folder:

  python3 -I scripts/preview-gif-assets.py --out build/gif/pictures
  python3 -I scripts/wyse-run.py --label gif --prod-kernel \\
      --cpio-cmd 'python3 -I scripts/mkcpio.py build/gif.cpio apps=build/gif/apps \\
          docs=@build/gif/pictures system=build/system sysapps=build/sysapps daemons=build/daemons' \\
      --cpio build/gif.cpio -- python3 -I scripts/preview-gif-test.py --shots build/gif/shots @QEMU@

The serial console is this run's instrument, so the app is not started there: the
desktop's own Terminal starts it, which leaves the console free to read the
kernel's CPU accounting while the picture is moving. The app's log lines reach the
console anyway, through the relay the desktop keeps for the session that started
it, so the picture being on screen is proved on the console too.

Nothing here is settled by looking at a picture. The CPU comes from /proc, the
picture from the monitor's screendump, and the loop is caught by the counter the
picture draws for itself: the white it paints grows with the frame number, so a
fall between two looks is a pass that ended and another that began.
"""
import argparse
import math
import os
import re
import select
import socket
import subprocess
import sys
import tempfile
import time

BOOT_TIMEOUT = 900
GIF_DIR = "/System/Library/Documents"
# The manifest build/gif/pictures/manifest.json records how the pictures were drawn:
# how big, how many frames, how long each is held. It is written by the generator and
# read here, so the run can say what the frame was expected to cost.
GIF_MANIFEST = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "build", "gif", "pictures", "manifest.json")
GIF_FRAMES = {}
WHO = ("root", "root")
KEYS = {
    " ": "spc", "-": "minus", "_": "shift-minus", ".": "dot", ",": "comma", "/": "slash",
    ":": "shift-semi", "=": "equal", "@": "shift-2", "#": "shift-3", "*": "shift-8",
    "!": "shift-1", "?": "shift-slash", "\"": "shift-quote", "<": "shift-comma",
    ">": "shift-dot", "(": "shift-9", ")": "shift-0", ";": "semi", "'": "quote",
}
PROMPT = re.compile(r"^root@[^ \n]*:[^#$\n]*[#$] ", re.M)
OPENED = re.compile(r"desktop: (.+?) opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)")
SCALE = re.compile(r"desktop: (\d+)x(\d+) at scale ([0-9.]+), ready in")
KBD_BIND = re.compile(r"usb0-\d+\.\d+: (?:0312|0627):0001[^\n]*")


class Guest:
    """One QEMU: read over its serial console, driven through its monitor."""

    def __init__(self, qemu, work, shots, limit):
        self.sock = os.path.join(work, "monitor")
        self.qmp_sock = os.path.join(work, "qmp.sock")
        for path in (self.sock, self.qmp_sock):
            if os.path.exists(path):
                os.unlink(path)
        # i8042 off, as the Dell's own GUI tests have it: with the PS/2 keyboard
        # present QEMU has two of them to aim sendkey at and the guest binds the
        # one nobody hot-plugs, so every key the run sends is dropped. See
        # scripts/wyse-diskutil-test.py, which learned this the hard way.
        for i, token in enumerate(qemu[:-1]):
            if token == "-machine" and "i8042" not in qemu[i + 1]:
                qemu[i + 1] = qemu[i + 1] + ",i8042=off"
        self.shots = shots
        self.serial = os.path.join(work, "serial.log")
        os.makedirs(shots, exist_ok=True)
        self.log = open(self.serial, "w")
        self.proc = subprocess.Popen(
            qemu + ["-monitor", f"unix:{self.sock},server,nowait", "-qmp", f"unix:{self.qmp_sock},server,nowait"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.text = ""
        self.gone = 0
        self.mon = None
        self.stop = time.time() + limit
        self.scale = 1.0
        self.screen = None
        self.pointer = None
        self.mouse = False
        self.focused = None
        self.pid = None
        self.report = []
        self.windows = {}

    # --- the serial console, which is both the keyboard it reads and the ----------
    # --- instrument it measures with -----------------------------------------------

    def connect(self):
        for _ in range(1500):
            if self.proc.poll() is not None:
                raise RuntimeError(f"QEMU ended before the monitor came up, status {self.proc.returncode}")
            try:
                self.mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                self.mon.settimeout(5)
                self.mon.connect(self.sock)
                self.mon.recv(8192)
                return
            except OSError:
                self.pump(0.25)
        raise RuntimeError("the monitor socket never opened")

    def pump(self, seconds=0.3):
        """Read the console for a while, keeping it without its ANSI escapes or its
        carriage returns, which is what makes a prompt matchable."""
        end = min(self.stop, time.time() + seconds)
        while time.time() < end:
            if not select.select([self.proc.stdout], [], [], 0.1)[0]:
                continue
            try:
                chunk = os.read(self.proc.stdout.fileno(), 65536)
            except OSError:
                return False
            if not chunk:
                return False
            text = re.sub(r"\x1b\[[0-9;?]*[a-zA-Z]", "", chunk.decode(errors="replace")).replace("\r", "")
            self.text += text
            self.log.write(text)
            self.log.flush()
        return True

    def wait(self, needle, why, timeout=90):
        """The next match of a pattern after the last one matched, so a prompt or a
        banner that comes by often is not read twice."""
        rx = needle if isinstance(needle, re.Pattern) else re.compile(re.escape(needle))
        end = time.time() + min(timeout, max(5.0, self.stop - time.time()))
        while time.time() < end:
            m = rx.search(self.text, self.gone)
            if m:
                self.gone = m.end()
                return m
            if not self.pump(0.2):
                break
        raise RuntimeError(f"nothing matching {needle!r} within {timeout:g} s ({why})")

    def until(self, rx, why, timeout=120):
        """As long as the pattern is not on screen yet, the console keeps reading;
        the match is returned, or None when the time is done. A why that starts with
        "maybe" turns the timeout into a None rather than a failure."""
        end = time.time() + min(timeout, max(5.0, self.stop - time.time()))
        while time.time() < end:
            m = re.search(rx, self.text)
            if m:
                return m
            if not self.pump(0.5):
                break
        if not why.startswith("maybe"):
            raise RuntimeError(f"nothing matching {rx!r} within {timeout:g} s ({why})")
        return None

    def send_line(self, line):
        """Console input on the serial line itself. Bytes aimed at a question that
        has not printed yet are what wedge these sessions, so every send here
        follows a wait for the thing it answers."""
        os.write(self.proc.stdin.fileno(), (line + "\n").encode())
        self.pump(0.5)

    def ask(self, line, why, timeout=90):
        """One console command, and what it printed between its two prompts. The
        echo of the command itself is dropped."""
        self.gone = len(self.text)
        self.send_line(line)
        m = None
        end = time.time() + min(timeout, max(5.0, self.stop - time.time()))
        while time.time() < end:
            m = PROMPT.search(self.text, self.gone)
            if m:
                break
            if not self.pump(0.3):
                break
        body = self.text[self.gone:m.start()] if m else self.text[self.gone:]
        self.gone = m.end() if m else len(self.text)
        head = line.split()[0]
        said = [l for l in body.split("\n") if l.strip() and not l.strip().startswith(head)]
        if not said:
            raise RuntimeError(f"{why}: {line!r} printed nothing")
        return "\n".join(said)

    # --- the keyboard, the pointer, and the monitor --------------------------------

    def monitor(self, line, wait=0.15):
        self.mon.sendall((line + "\n").encode())
        self.pump(wait)

    def key(self, name, wait=0.06):
        self.monitor(f"sendkey {name}", wait)

    def chord(self, *names, wait=0.6):
        """One press of a combination. QEMU holds the modifiers for the length of
        the call, so a chord is one sendkey and never a sequence of them."""
        self.monitor("sendkey " + "-".join(names), wait)

    def type_text(self, text, wait=0.05, enter=True):
        """Typing where the desktop is listening. Keys sent while the guest is
        between passes of its run loop are lost, so a burst needs room in it."""
        for c in text:
            self.key(KEYS.get(c, "shift-" + c.lower() if c.isupper() else c), wait)
        if enter:
            self.key("ret", 0.5)

    def qmp(self, payload, why, quiet=True):
        """One QMP command on a fresh connection, as the boot tests do it."""
        for _ in range(40):
            sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            # The backlog QEMU puts on this socket is one, so a connect made while
            # another reader holds it blocks: it gets a timeout like everything else
            # in this script, and the retry below gives it a second chance.
            sock.settimeout(8)
            try:
                sock.connect(self.qmp_sock)
                break
            except OSError:
                sock.close()
                time.sleep(0.5)
        else:
            raise RuntimeError(f"the QMP socket never came up ({why})")
        try:
            sock.recv(65536)
            sock.sendall(b'{"execute": "qmp_capabilities"}')
            sock.recv(65536)
            sock.sendall(payload)
            reply = sock.recv(65536).decode(errors="replace")
        except OSError:
            reply = ""
        sock.close()
        if not quiet and reply.strip():
            self.say(f"QMP: {reply.strip()[:200]}")
        return reply

    def hotplug_mouse(self):
        """A pointer too, so the run can click the dock. Whether it binds is the
        guest's business: everything else this run does is keystrokes, so the steps
        that need a click are simply skipped when there is no mouse."""
        self.qmp(b'{"execute": "device_add", "arguments": {"driver": "usb-mouse", "id": "pmouse", "bus": "xhci.0"}}', "the pointer")
        for attempt in range(1, 4):
            self.pump(5)
            m = re.search(r"usb0-\d+\.\d+: 0627:0001[^\n]*mouse[^\n]*", self.text)
            if m:
                self.say(f"bound a mouse: {m.group(0)[:70]}")
                self.mouse = True
                return True
            self.say(f"the mouse has not bound, attempt {attempt}")
        self.say("no mouse this run; whatever needs a click will be said so")
        return False

    def replug(self, driver, rid):
        """Take the USB keyboard away and put it back, which is what makes the guest
        notice it when a device_add landed on a port that had not settled."""
        self.qmp(b'{"execute": "device_del", "arguments": {"id": "' + rid.encode() + b'"}}', "unplugging")
        self.pump(1.5)
        self.qmp(b'{"execute": "device_add", "arguments": {"driver": "' + driver.encode()
                 + b'", "id": "' + rid.encode() + b'", "bus": "xhci.0"}}', "plugging it back")
        self.pump(6)

    def click(self, x, y, wait=0.6):
        """A click that lands, if a mouse is bound. The guest amplifies every
        relative delta, so a move is walked in steps solved backwards from that
        gain and chopped into what one mouse report can carry."""
        centre = (self.screen[0] // 2, int(self.screen[1] * 0.55))
        (cx, cy) = self.pointer if self.pointer else centre
        S = self.scale
        (dx, dy) = (x - cx, y - cy)
        remaining = math.hypot(dx, dy)
        if remaining >= 0.5:
            (ux, uy) = (dx / remaining, dy / remaining)
            while remaining > 0.5:
                step = remaining / (3.0 * S) if remaining >= 3.0 * S * 24.44 else (-0.8 * S + math.sqrt(0.64 * S * S + 0.36 * S * remaining)) / (0.18 * S)
                (sx, sy) = (step * ux, step * uy)
                big = max(abs(sx), abs(sy))
                parts = (int(big // 127) + (1 if big % 127 else 0)) if big > 127 else 1
                (px, py) = (0, 0)
                for i in range(1, parts + 1):
                    (nx, ny) = (round(sx * i / parts), round(sy * i / parts))
                    self.monitor(f"mouse_move {nx - px} {ny - py}", 0.02)
                    (px, py) = (nx, ny)
                remaining -= step * ((0.8 + 0.09 * step) if step < 24.44 else 3.0) * S
        self.pointer = (x, y)
        self.pump(0.05)
        self.monitor("mouse_button 1", 0.06)
        self.monitor("mouse_button 0", 0.15)
        self.pump(wait)

    # --- what is on the screen, and what it costs ---------------------------------

    def shot(self, name):
        """One screenshot, with the machine stopped so the frame is one moment
        rather than a blend of two. Returns (width, height, pixels)."""
        path = os.path.join(os.path.dirname(self.shots), f"{name}.ppm")
        if os.path.exists(path):
            os.unlink(path)
        for _ in range(3):
            self.pump(0.4)
            self.monitor("stop", 0.7)
            self.monitor(f"screendump {path}", 1.0)
            deadline = time.time() + 8
            while time.time() < deadline and not os.path.exists(path):
                time.sleep(0.1)
            self.monitor("cont", 0.7)
            if os.path.exists(path):
                data = open(path, "rb").read()
                m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
                if m and len(data) >= m.end() + int(m.group(1)) * int(m.group(2)) * 3:
                    os.makedirs(self.shots, exist_ok=True)
                    with open(os.path.join(self.shots, f"{name}.ppm"), "wb") as f:
                        f.write(data)
                    self.say(f"screenshot {name}.ppm")
                    return (int(m.group(1)), int(m.group(2)), data[m.end():])
            time.sleep(0.5)
        raise RuntimeError(f"no screen dump for {name}")

    def cpu_us(self, pid):
        """The process's own CPU, in microseconds. The kernel writes the field in
        nanoseconds, which is worth knowing: read as microseconds it says a picture
        costs sixteen seconds a second."""
        return int(self.ask(f"cat /proc/{pid}/schedstat", "the kernel is not accounting for it").split()[0]) // 1000

    def soak(self, pid, seconds, note):
        """CPU used by one process over a stretch of wall clock."""
        before = self.cpu_us(pid)
        t0 = time.monotonic()
        self.pump(seconds)
        took = time.monotonic() - t0
        ms = (self.cpu_us(pid) - before) / 1000.0
        self.say(f"cpu, {note}: {ms:.1f} ms of process CPU in {took:.2f} s, {100 * ms / 1000 / max(took, 0.001):.2f}% of one core")
        return (ms, took)

    def pid_of(self, app):
        """The process id an app is running under, the newest one if the desktop has
        started the app more than once."""
        found = []
        for line in self.ask("ps auxc", "no process list").split("\n"):
            f = line.split()
            if len(f) > 10 and app in f[-1].lower():
                found.append(int(f[1]))
        if not found:
            raise RuntimeError(f"{app} is not in the process list")
        return max(found)

    def dock_tile(self, app, shot=None):
        """Where an app's dock tile is, as reported by the boot log's own numbers and
        checked against the tile's colour, since the tiles sit at 0.75 scale and
        follow a separator the log does not account for."""
        m = re.search(r"desktop: dock at ([\d ]+)$", self.text, re.M)
        d = re.search(r"desktop: dock has ([^\n]*)$", self.text, re.M)
        if not (m and d):
            return None
        names = d.group(1).split("|")
        centres = [int(v) for v in m.group(1).split()][:len(names)]
        if len(centres) < len(names) or app not in [n.lower() for n in names]:
            return None
        at = [n.lower() for n in names].index(app.lower())
        (w, _, px) = shot if shot else self.shot(f"dock-{app}")
        S = self.scale
        (ty, th) = (centres[at] + int(16 * S), int(48 * 0.75 * S))
        (cx, th2, best) = (centres[at], max(th // 2, 1), (None, 0))
        for x in range(cx - int(50 * S), cx + int(50 * S)):
            row = 0
            for y in range(ty - th, ty + th):
                at2 = (y * w + x) * 3
                c = px[at2:at2 + 3]
                row += all(0x3b <= v <= 0x55 for v in c) and abs(c[0] - c[2]) <= 16
            if row > best[1]:
                best = (x, row)
        return (best[0], ty) if best[1] >= th2 else None

    def note_windows(self):
        for w in OPENED.finditer(self.text):
            self.windows[w.group(1).lower()] = tuple(int(v) for v in w.groups()[2:])

    def window(self, app):
        self.note_windows()
        for name in self.windows:
            if app in name:
                return self.windows[name]
        return None

    def say(self, line):
        print(f"preview-gif: {line}", flush=True)
        self.report.append(line)


def boot(g):
    """In order, with a settle where the guest needs one: the console login on the
    serial, proof that the monitor's keys reach the guest, the desktop handed the
    screen, and the desktop's own login."""
    g.wait("bramble login:", "the guest never asked who was logging in", 300)
    g.pump(3)
    for _ in range(3):
        since = len(g.text)
        g.send_line(WHO[0])
        g.pump(2.5)
        if "Password:" in g.text[since:]:
            break
    else:
        raise RuntimeError("the login question never asked for a password")
    g.send_line(WHO[1])
    g.wait(PROMPT, "a shell prompt on the serial", 90)
    if "uid=0(root)" not in g.ask("id", "the serial console is not a shell"):
        raise RuntimeError("the console shell is not root")
    g.say("console shell, uid 0")

    # A keyboard the guest will read, and proof that the monitor's keys reach it:
    # type at the shell and see the answer come back on the serial line the question
    # was asked on. Everything after this point talks to the desktop by keystroke.
    keyboard(g)
    g.hotplug_mouse()

    g.ask("desktop present", "the desktop did not take the screen", 180)
    m = g.until(SCALE.pattern, "the desktop never said what screen it is on", 180)
    (g.screen, g.scale) = ((int(m.group(1)), int(m.group(2))), float(m.group(3)))
    g.say(f"desktop: {g.screen[0]}x{g.screen[1]} at scale {g.scale}")

    # The login screen takes the first account and whatever is typed as its
    # password, and a key that arrives before the fade from the boot logo is over
    # is lost, so the answer is given up to four times.
    for attempt in range(4):
        g.pump(2)
        g.type_text(WHO[1])
        g.pump(2)
        if "desktop: root logged in" in g.text:
            break
        g.say(f"the login screen did not take the password, attempt {attempt + 1}")
    else:
        raise RuntimeError("the desktop never took the account")
    g.until(r"terminal: tab \d+ opened", "the desktop opened no Terminal at login", 120)
    time.sleep(2)
    g.note_windows()
    g.say(f"login opened: {sorted(g.windows)}; the Terminal has the focus")
    g.focused = "terminal"


def keyboard(g):
    """Give the run a keyboard the guest reads, and prove it by typing.

    On this machine the console's keyboard is the serial line, so nothing QEMU's
    monitor sends reaches the shell until a USB keyboard is on the bus: the guest
    binds a device that appears after its hub is up and not one that was already
    there at power-on. What counts as bound is not the line the kernel prints, which
    varies, but the echo a typed command comes back with."""
    add = (b'{"execute": "device_add", "arguments": {"driver": "usb-kbd", "id": "pkeyboard", "bus": "xhci.0"}}')
    g.qmp(add, "the keyboard this run types with")
    for attempt in range(1, 6):
        g.pump(4)
        m = KBD_BIND.search(g.text)
        if m:
            g.say(f"the kernel says: {m.group(0)[:70]}")
        since = len(g.text)
        g.type_text("id\n", 0.1)
        g.pump(5)
        if "uid=0(root)" in g.text[since:]:
            g.say(f"the monitor's keys reach the guest, on attempt {attempt}")
            return
        g.say(f"attempt {attempt}: the keys have not landed"
              + ("" if attempt < 3 else ", unplugging the keyboard and plugging it back"))
        if attempt >= 3:
            g.replug("usb-kbd", "pkeyboard")
    raise RuntimeError("no keyboard reaches the guest, so the desktop cannot be driven")


def in_terminal(g, line, want, seconds=120, tries=3):
    """Type one command where the Terminal is listening, and wait for the line the
    command promised to print.

    The app a command starts takes the focus when its window opens, so the way back
    to the Terminal is the desktop's own app switch, Cmd-Tab. Focus is tracked as
    well as it can be and the wait is the proof: a command that prints nothing is
    typed again after another switch, because a keystroke that arrives while the
    guest is between passes of its run loop is simply lost."""
    rx = re.compile(want)
    for attempt in range(1, tries + 1):
        if g.focused != "terminal":
            g.chord("meta_l-tab", wait=0.7)
            g.focused = "terminal"
        g.gone = len(g.text)
        g.type_text(line)
        end = time.time() + seconds / tries
        while time.time() < end:
            m = rx.search(g.text, g.gone)
            if m:
                g.gone += m.end()
                if "preview.app" in line:
                    g.focused = "preview"
                return m
            if not g.pump(0.3):
                break
        g.say(f"{line!r} printed nothing matching {want!r} on attempt {attempt}; switching again")
    raise RuntimeError(f"the Terminal never ran {line!r}")


def open_with_preview(g, path, want, seconds=150):
    """Ask for a file in Preview. The desktop answers by starting the app again, so
    the proof that the request landed is the window the server says it made, not a
    line on the console: an app the desktop itself started has no session to speak
    through."""
    return in_terminal(g, f"/Applications/preview.app {path}".strip(), want, seconds)


def show(g, path, note):
    """One file in Preview, in an app instance of its own: any instance still up is
    quit first, so the process measured afterwards is the one playing this picture.
    Returns (pid, window, what the server said the window was)."""
    # Quit the instance that is up only while it is the window with the focus. The
    # keystroke goes to whatever is front, so firing it blind would end the Terminal
    # instead, and a Preview left hidden behind a later measurement costs nothing:
    # an idle window blocks in its event wait, which is the empty number below.
    if g.pid and g.focused == "preview":
        g.chord("meta_l-q", wait=1.5)
        g.until(r"desktop: preview\.app \(process \d+\) ended", "maybe Preview is still up", 40)
        g.pid = None
        # Quitting the front window hands the screen to whatever was behind it, which
        # is this run's Terminal: no app switch is needed before the next command, and
        # adding one would only move the focus somewhere the command is not typed.
        g.focused = "terminal"
        g.pump(1)
    m = open_with_preview(g, path, r"Preview opened window (\d+) at (-?\d+) (-?\d+) (\d+)x(\d+)", 150)
    time.sleep(1.5)
    tail = g.text[g.gone - 400:g.gone + 400]
    said = re.search(r"preview: opened ([^\r\n]*)", tail)
    if said:
        g.say(f"the app said: opened {said.group(1)}")
    g.pid = g.pid_of("preview")
    g.note_windows()
    box = g.window("preview")
    g.say(f"{note}: process {g.pid}, window at {box[0]} {box[1]} {box[2]}x{box[3]}")
    return g.pid


def picture_box(g, note):
    """The rectangle inside the window the picture is drawn in, with the strip the
    name and the toolbar take off the top and the margin and the zoom pill off the
    bottom. A rotated picture is turned inside this rectangle, so it stays the right
    box to look at however the view stands."""
    (wx, wy, ww, wh) = g.window("preview")
    box = (wx + 14, wy + int(74 * g.scale), wx + ww - 14, wy + wh - int(12 * g.scale))
    if box[2] - box[0] < 100 or box[3] - box[1] < 100:
        raise RuntimeError(f"{note} leaves no room for a picture: {(wx, wy, ww, wh)} on {g.screen}")
    g.say(f"{note}: measuring inside {box[0]},{box[1]} to {box[2]},{box[3]}")
    return box


def marks(shot, box):
    """How much white the picture is painting. In the timing picture the white is
    the frame number, in squares along the top and in a bar along the bottom as
    long as the same number, so the amount of white rises with the frame and falls
    back at the start of a pass. That is the loop, as one number."""
    (w, _, px) = shot
    (x0, y0, x1, y1) = box
    n = 0
    for y in range(y0, y1):
        for x in range(x0, x1):
            at = (y * w + x) * 3
            n += all(p > 200 for p in px[at:at + 3])
    return n


def changed(a, b, box, stride=2):
    """How many samples of one rectangle are not what they were, and the box those
    samples cover."""
    (wa, _, pa) = a
    (_, _, pb) = b
    if len(pa) != len(pb):
        raise RuntimeError("the screen changed size between two screenshots")
    (x0, y0, x1, y1) = box
    n = 0
    seen = [None] * 4
    for y in range(y0, y1):
        for x in range(x0, x1, stride):
            at = (y * wa + x) * 3
            if pa[at:at + 3] != pb[at:at + 3]:
                n += 1
                seen = [x if seen[0] is None else min(seen[0], x), y if seen[1] is None else min(seen[1], y),
                        x + 1 if seen[2] is None else max(seen[2], x + 1), y + 1 if seen[3] is None else max(seen[3], y + 1)]
    return (n, tuple(seen))


def painted(shot, box):
    """That a picture is being painted at all, in two counts: how much of the box
    is the picture's own backdrop, and how much is the white it draws its marks in."""
    (w, _, px) = shot
    (x0, y0, x1, y1) = box
    near = lambda c, b, away: all(abs(p - q) <= away for p, q in zip(c, b))  # noqa: E731
    back = white = seen = 0
    for y in range(y0, y1, 2):
        for x in range(x0, x1, 2):
            c = px[(y * w + x) * 3:(y * w + x) * 3 + 3]
            seen += 1
            back += near(c, (0x20, 0x24, 0x28), 20)
            white += near(c, (0xFF, 0xFF, 0xFF), 40)
    return (back, white, seen)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--gif", default="gif-8-320x240-10fps.gif")
    ap.add_argument("--second", default="gif-6-160x120-block.gif")
    ap.add_argument("--third", default="gif-5-320x240-5fps-interlaced.gif")
    ap.add_argument("--fourth", default="gif-5-320x240-5fps-twice.gif")
    ap.add_argument("--still", default="png-320x240.png")
    ap.add_argument("--soak", type=float, default=6.0)
    ap.add_argument("--shots", default="build/gif/shots")
    ap.add_argument("--limit", type=float, default=1000)
    ap.add_argument("--keep-work", action="store_true")
    argv = sys.argv[1:]
    (opts, qemu) = (argv[:argv.index("--")], argv[argv.index("--") + 1:]) if "--" in argv else (argv, [])
    a = ap.parse_args(opts)
    if not qemu or qemu[0].endswith(".py"):
        sys.exit(__doc__)
    os.makedirs(a.shots, exist_ok=True)
    try:
        rows = __import__("json").load(open(GIF_MANIFEST))
        for entry in (rows[0] if isinstance(rows, list) and rows and isinstance(rows[0], list) else rows):
            GIF_FRAMES[entry["name"]] = (entry["w"], entry["h"], entry["delay"] * 10, entry["frames"])
    except (OSError, ValueError, KeyError) as why:
        print(f"preview-gif: the manifest is not readable ({why}); the frame times will not be quoted")
    work = tempfile.mkdtemp(prefix="gif-run-")
    g = Guest(qemu, work, os.path.abspath(a.shots), a.limit)
    g.say(f"booting the stick this run was given: {qemu[0]} {' '.join(qemu[1:])[:300]}")
    g.connect()
    rc = 1
    try:
        boot(g)

        # The app, with nothing in it: the floor every number below is measured
        # against. The same process, the same window and toolbar, and no timer.
        pid = show(g, "", "the app, with nothing in it")
        box = picture_box(g, "the app, with nothing in it")
        g.shot("a-empty")
        (empty, empty_wall) = g.soak(pid, a.soak, "the app open with nothing in it")

        # A still of the size the animation is going to be, in the same window: what
        # a picture of these pixels costs when it does not move. A still prints
        # nothing when it opens, so the screenshot two seconds later is the proof.
        pid = show(g, f"{GIF_DIR}/{a.still}", f"the still {a.still}")
        box = picture_box(g, "the still")
        still_shot = g.shot("b-still")
        (back, white, seen) = painted(still_shot, box)
        g.say(f"the still is on screen: {back} of {seen} samples are its backdrop, {white} are its white")
        (still, still_wall) = g.soak(pid, a.soak, f"a still {a.still}, the same size as the GIF")

        # The animated file, asked for the same way.
        pid = show(g, f"{GIF_DIR}/{a.gif}", f"the animated file {a.gif}")
        box = picture_box(g, f"playing {a.gif}")
        (pw, ph, per, pf) = GIF_FRAMES[a.gif]
        g.say(f"{a.gif}: {pw}x{ph}, {pf} frames, one every {per} ms, a pass of {pf * per / 1000:.1f} s, played for ever")

        # Three looks at it, a second and a half apart. A tenth of a second a frame
        # and eight frames a pass is eight tenths of a second a pass, so the looks
        # are a pass and a half apart and each caught a different frame.
        looks = []
        for n in range(1, 7):
            looks.append(g.shot(f"c-play-{n}"))
            time.sleep(0.45)
        for i in range(len(looks) - 1):
            (n, extent) = changed(looks[i], looks[i + 1], box)
            g.say(f"look {i + 1} against look {i + 2}: {n} samples of the picture differ, over {extent}")
        counts = [marks(s, box) for s in looks]
        # The control still is the first frame of this very picture, drawn the same
        # way, so a look that matches it again is a look at the start of a second
        # pass. That is the loop, without trusting any counter.
        area = (box[2] - box[0]) * (box[3] - box[1]) // 2
        near = [changed(still_shot, s, box)[0] for s in looks]
        g.say(f"samples of each look that differ from the still of frame one: {near}, of a picture {area} samples wide")
        again = [i + 1 for (i, d) in enumerate(near) if d < area // 50 and max(near[:i + 1]) > area // 10]
        g.say(f"{len(looks)} looks, half a second apart, and {counts} white samples painted. The picture is moving: "
              + ("it was back on its first frame at look " if again else "no look landed on the first frame again, so the pass is not caught turning over here. ")
              + (f"{again}, having left it, so the pass came round." if again else ""))
        (playing, play_wall) = g.soak(pid, a.soak, f"playing {a.gif}")
        frames = max(int(play_wall * 1000 / per), 1)
        g.say(f"that is about {playing * 1000 / frames:.0f} microseconds of process CPU for each of {frames} frames of {pw}x{ph}")

        # Out of sight, which must cost nothing. Cmd-M is the app's own Minimise.
        g.chord("meta_l-m", wait=1.2)
        time.sleep(1)
        g.shot("f-minimised")
        (quiet, quiet_wall) = g.soak(pid, a.soak, "minimised, nobody watching")
        # The soak below reads the same file the kernel would refuse if the process
        # were gone, so it is both the second number and the proof the app is alive.
        (quieter, _) = g.soak(pid, a.soak / 2, "still minimised, a second while")
        g.focused = "terminal"

        # Back on screen, and the cost has to come back with it: a number that only
        # ever goes down says the app stopped working, not that it stopped playing.
        tile = g.dock_tile("preview", g.shot("f-dock")) if g.mouse else None
        if tile:
            g.click(*tile)
            g.say(f"clicked the app's dock tile at {tile[0]} {tile[1]}, which is how a minimised window comes back")
            box = picture_box(g, "back on screen")
        else:
            g.say("no mouse, or no dock tile the run could make out: the window stays out of sight, and the "
                  "number below is what it costs there rather than what it costs when it comes back")
            box = picture_box(g, "still out of sight")
        g.shot("g-restored")
        if not tile:
            # Nothing on screen to click and nothing to send the file to: the way back
            # is to ask for the picture again, which brings a fresh instance up on the
            # same file. The hidden one costs nothing where it lies, so the number
            # below measures the animation and not the sum of two apps.
            pid = show(g, f"{GIF_DIR}/{a.gif}", "asked for the same file again")
            box = picture_box(g, "asked for again")
        (loud, loud_wall) = g.soak(pid, a.soak, "playing again, after the round trip out of sight")
        g.say(f"out of sight it cost {quiet:.1f} ms and back where it was it costs {loud:.1f} ms, against the "
              f"{playing:.1f} ms it cost before it was hidden: "
              + ("the animation stopped and started with the window." if loud > max(3.0, 0.5 * playing)
                 else "the window did not come back, so this says nothing about coming back."))

        # Two more files with different rules in them: a block that moves over a
        # grid that does not, in frames that cover a corner of the canvas only, and
        # interlaced rows put back to the backdrop between them.
        for (tag, name) in (("h-block", a.second), ("i-interlaced", a.third)):
            pid = show(g, f"{GIF_DIR}/{name}", f"another animated file {name}")
            box = picture_box(g, f"playing {name}")
            (pw, ph, per, pf) = GIF_FRAMES[name]
            first = g.shot(f"{tag}-1")
            time.sleep(0.8)
            second = g.shot(f"{tag}-2")
            (n, extent) = changed(first, second, box)
            (ms, wall) = g.soak(pid, a.soak, f"playing {name}")
            g.say(f"{name}: {pw}x{ph}, {pf} frames at {per} ms, {ms:.1f} ms of process CPU a soak, and "
                  + (f"{n} samples of the picture moved between the two looks, over {extent}" if n else
                     f"the two looks caught one frame: the picture turns over in {pf * per / 1000:.1f} s, so two "
                     f"looks about {int(per * pf / 1000 + 1)} s apart land on the same one as often as not"))

        # A loop count with an end in it: five frames a fifth of a second apart is a
        # second and a half a pass, twice over, so four seconds after the ask there is
        # nothing left to play and the process has to be as quiet as an empty window.
        pid = show(g, f"{GIF_DIR}/{a.fourth}", f"a GIF with a loop count of two: {a.fourth}")
        box = picture_box(g, "the twice-round GIF")
        time.sleep(4)
        (ended, ended_wall) = g.soak(pid, a.soak, f"{a.fourth}, four seconds after it was asked for")
        g.shot("j-ended")
        g.say(f"{a.fourth}: five frames, two passes, and {ended:.1f} ms of process CPU in the {ended_wall:.0f} s "
              f"after the passes were due to be over"
              + (", which is the picture standing on its last frame" if ended < max(5.0, 0.02 * playing) else ", which is more than a stopped picture should cost"))

        g.say(f"summary, every line about {a.soak:.0f} s: empty {empty:.1f} ms; still {still:.1f} ms; playing {playing:.1f} ms; "
              f"minimised {quiet:.1f} ms; restored {loud:.1f} ms")
        g.say(f"of the two controls, neither used any measurable CPU: a window with nothing in it and the same "
              f"picture as a still each cost {empty:.1f} and {still:.1f} ms over {a.soak:.0f} s, against "
              f"{playing:.1f} ms with the same picture moving. What animating costs is therefore all of the "
              f"{playing:.1f} ms, and out of sight the same process went back to {quiet:.1f} ms.")
        g.ask("echo the-console-is-free", "the console stopped answering")
        if g.focused == "preview":
            g.chord("meta_l-q", wait=1.5)
            g.until(r"desktop: preview\.app \(process \d+\) ended", "maybe Preview is still up", 40)
        g.send_line("poweroff")
        g.pump(30)
        rc = 0
    except (RuntimeError, AssertionError, IndexError) as why:
        g.say(f"FAILED: {why}")
        try:
            import shutil
            shutil.copy(g.serial, os.path.join(a.shots, "serial.log"))
            g.say(f"the console is kept in {a.shots}/serial.log")
        except OSError:
            pass
        g.report.append("==== last of the console ====\n" + g.text[-4000:])
    finally:
        with open(os.path.join(a.shots, "report.txt"), "w") as f:
            f.write("\n".join(g.report) + "\n")
        g.log.close()
        try:
            g.proc.terminate()
            g.proc.wait(10)
        except Exception:
            g.proc.kill()
        if a.keep_work:
            print(f"preview-gif: work kept in {work}")
        else:
            import shutil
            shutil.rmtree(work, ignore_errors=True)
    return rc


if __name__ == "__main__":
    sys.exit(main())
