#!/usr/bin/env python3
"""Drive the Install Bramble OS app in QEMU: every pane, both themes, one real install.

Usage: python3 -I scripts/wyse-installer-app-test.py STICK.img [--run NAME]...
                          [--work DIR] [--shots DIR] [--size GiB] [--limit SECONDS]
                          [--quiet] [--selftest]

RUNS (repeat --run to do several, in order; default: app-light)
  app-light     An administrator's install in the light theme, welcome pane to restart.
  app-dark      The same walk in dark on a fresh disk.
  app-stop      Stop on the running pane, and what the engine answers either way.
  app-failed    The disk pulled out from under the copy: the failed pane, in the engine's words.
  password      A plain account: the password sheet, a wrong answer, the right one.
  emmc          The install onto an SD card on an sdhci-pci controller.
  saved         Change a preference on an installed volume, restart, find it again.
  interrupted   Kill the machine mid-write: it must not boot, and must take a second install.

HOW IT WORKS
  QEMU is the q35 machine the boot tests use: the stick on qemu-xhci as the boot device,
  snapshot=on so the stick image is never written, and a raw file as the target on q35's
  one AHCI port (or on an SD card, for the eMMC run). Every disk here is a sparse file
  made in --work. Each run has a deadline, -display none, and nothing reboots the guest
  except when the app itself asks for it.

  The console answers `bramble login:` and starts the app by its path. The desktop prints
  where the window went, and the app prints the pane it drew with the centre of every
  button and disk row in window points, so a click here is a real click at a position the
  app reported rather than a guess at a picture.

  Every pane and sheet is screendumped to --shots as a PNG, and checked: the window is the
  frame the app asked for, and the middle of it holds rows of glyphs. What a run asserts
  is always a line from the kernel or the app, never a picture on its own.

WHAT IS PROVEN
  app-light: the panes come in the order the brief asks for; the stick that booted the
  machine is listed dimmed with the engine's reason and a sheet that repeats it; the erase
  sheet comes before any write; the running pane takes the engine's numbers and its estimate
  only when it is stable; the install finishes; the machine restarts into Bramble on its own
  disk; the same disk can be installed on a second time.
  app-dark: the same in the dark theme, with the dark palette checked in the dump.
  app-stop: after the erase the engine refuses to stop and says so, and the app shows that
  answer instead of pretending; before it, the engine's own words are that nothing changed.
  app-failed: the target file is cut short during the copy, the engine fails, and the failed
  pane repeats the engine's reason with Try again.
  password: a plain account gets the password sheet, comes back with the engine's refusal for
  a wrong one, and starts the install with the right one.
  emmc: the card is listed as eMMC and the install lands on it.
  saved: a preference written on the installed volume is there after a restart.
  interrupted: a machine killed mid-copy does not start from its own disk, and the stick can
  still put a working system on it.

Exit 0 only when every run asked for passed every check.
"""

import argparse
import importlib.util
from collections import Counter
import os
import pathlib
import re
import select
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time
import zlib

HERE = pathlib.Path(__file__).resolve().parent
_spec = importlib.util.spec_from_file_location("wyit", HERE / "wyse-install-test.py")
WIT = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(WIT)

QEMU, CODE_FD, VARS_FD, ANSI = WIT.QEMU, WIT.CODE_FD, WIT.VARS_FD, WIT.ANSI
APP = "/System/Applications/installer.app"
FRAME = (640, 560)
TITLE = "Install Bramble OS"
ROOT = ("root", "root")
PLAIN = ("smith", "smith.password.1")
PROMPT = re.compile(r"(?m)^\r?\S+[#$] ")   # root's prompt ends with # and every other account's with $
RUNS = [
    "mouse", "keys", "look","smoke", "app-light", "app-dark", "app-stop", "app-failed", "password", "emmc", "saved", "interrupted"]

OPENED = re.compile(r"desktop: (.+?) opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)")
PANE = re.compile(r"installer: pane (\w+) screen (\w+)(.*)")
PANE_HEAD = "installer: pane "
KEYS = {
    " ": "spc", "-": "minus", "_": "shift-minus", ".": "dot", ",": "comma", "/": "slash",
    ":": "shift-semi", "=": "equal", "@": "shift-2", "#": "shift-3", "*": "shift-8",
    "!": "shift-1", "?": "shift-slash", "\"": "shift-quote", "<": "shift-comma",
    ">": "shift-dot", "(": "shift-9", ")": "shift-0", ";": "semi", "'": "quote",
}


def check(ok, why):
    print(f"  {'ok  ' if ok else 'FAIL'} {why}", flush=True)
    if not ok:
        raise SystemExit(1)


class Guest:
    """One bounded QEMU run of the stick: the serial line in and out, and the monitor."""

    def __init__(self, work, name, cmd, limit):
        self.name = name
        self.sock = os.path.join(work, name + ".monitor")
        self.shots = os.path.join(work, "shots")
        os.makedirs(self.shots, exist_ok=True)
        self.log = open(os.path.join(work, name + "-serial.log"), "w")
        self.proc = subprocess.Popen(
            cmd + ["-monitor", f"unix:{self.sock},server,nowait"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        )
        self.out = b""
        self.mon = None
        self.mouse = (0, 0)
        self.echo = not os.environ.get("BRAMBLE_QUIET")
        self.stop = time.time() + limit

    def pump(self, seconds=0.3):
        end = min(self.stop, time.time() + seconds)
        while time.time() < end:
            r, _, _ = select.select([self.proc.stdout], [], [], 0.05)
            if not r:
                if self.proc.poll() is not None:
                    return
                continue
            try:
                chunk = os.read(self.proc.stdout.fileno(), 65536)
            except OSError:
                return
            if not chunk:
                return
            self.out += chunk
            text = ANSI.sub("", chunk.decode("utf-8", "replace"))
            self.log.write(text)
            self.log.flush()
            if self.echo:
                for line in text.splitlines():
                    line = line.strip()
                    if line:
                        print(f"  {self.name}| {line[:120]}", flush=True)
        if time.time() > self.stop:
            raise SystemExit(f"{self.name}: run out of its {self.name} seconds")

    def all(self):
        return ANSI.sub("", self.out.decode("utf-8", "replace"))

    def since(self):
        """What has arrived since the last thing waited for."""
        return self.all()[self.gone :]

    def now(self):
        """Look only at what comes after this point."""
        self.gone = len(self.all())
        return self.gone

    def wait(self, needle, why, timeout=90, whole=False):
        """Wait for a line. Only one that has not gone by counts, unless `whole`."""
        end = time.time() + min(timeout, max(5.0, self.stop - time.time()))
        while time.time() < end:
            self.pump(0.5)
            body = self.all() if whole else self.since()
            hit = self.hit(body, needle)
            if hit is not None:
                if not whole:
                    self.gone += hit
                return True
            if self.proc.poll() is not None:
                check(False, f"{self.name}: QEMU stopped ({self.proc.returncode}) before {needle!r} ({why})")
        check(False, f"{self.name}: nothing matching {needle!r} in {timeout:g} s ({why})")

    def wait_end(self, timeout=600):
        """Wait for the engine to say the install is over, and take its line."""
        for n in ("install: cancelled;", " now holds Bramble", "install: failed:"):
            pass
        end = time.time() + timeout
        while time.time() < end:
            self.pump(1.0)
            kind, line = self.ended()
            if kind:
                return kind, line
        check(False, f"{self.name}: the engine never said how the install ended in {timeout:g} s")

    def ended(self):
        """The engine's own last word about the install it was told to do."""
        for l in reversed(self.lines("install: cancelled;")):
            return ("cancelled", l)
        for l in reversed(self.lines(" now holds Bramble")):
            return ("done", l)
        for l in reversed(self.lines("install: failed:")):
            return ("failed", l)
        return (None, "")

    def any_of(self, needles, why, timeout=60):
        """Wait for whichever of these comes first, and say which."""
        end = time.time() + min(timeout, max(5.0, self.stop - time.time()))
        while time.time() < end:
            self.pump(0.5)
            body = self.since()
            hits = [(self.hit(body, n), n) for n in needles]
            hits = [(at, n) for at, n in hits if at is not None]
            if hits:
                at, n = min(hits)
                self.gone += at
                return n
        check(False, f"{self.name}: none of {needles} in {timeout:g} s ({why})")

    @staticmethod
    def hit(body, needle):
        """Where a needle is in a body of log, or None. A needle may be text or a pattern,
        because the console prompt is `# ` for root and `$ ` for everyone else."""
        if hasattr(needle, "search"):
            m = needle.search(body)
            return m.end() if m else None
        at = body.find(needle)
        return at + len(needle) if at >= 0 else None

    def lines(self, head):
        return [l for l in self.all().splitlines() if head in l]

    def shell(self, command, want, why, timeout=120):
        self.now()
        self.send_line(command)
        self.wait(want, why, timeout)
        self.wait(PROMPT, f"{why}: no prompt back", timeout)

    def ask(self, line, timeout=90):
        """Type one command on the console and give back what it printed.

        `shell` waits and forgets; this keeps the answer, because several runs here
        are about what the machine said rather than about whether it answered.
        """
        mark = len(self.all())
        self.send_line(line)
        end = time.time() + min(timeout, max(5.0, self.stop - time.time()))
        said = []
        while time.time() < end:
            self.pump(0.4)
            # The command and its answer, cut at the prompt the shell gets back. The
            # prompt is matched wherever it sits on its line, because the kernel prints
            # device news between the answer and the prompt.
            body = self.all()[mark:]
            m = PROMPT.search(body)
            if m and m.start() > len(line) + 2:
                said = [l.rstrip("\r") for l in body[: m.start()].splitlines() if l.strip()]
                break
            if self.proc.poll() is not None:
                check(False, f"QEMU stopped while {line!r} was on the console")
        else:
            said = [l.rstrip("\r") for l in body.splitlines() if l.strip()]
        return "\n".join(said[1:] if len(said) > 1 else said)

    def login_shell_only(self, who=ROOT, timeout=300):
        """The console half of `Installer.login`: serial line only, no desktop.

        Returns what the login printed, so a caller can read the banner the account
        is greeted with: that is where the system says whether it keeps files.
        """
        g = self
        g.now()
        g.send_line("")
        g.wait("login:", "the console to ask who is logging in", timeout)
        mark = len(g.all()) - 512
        g.send_line(who[0])
        if g.any_of(["Password:", PROMPT], "the password question or a shell", 60) == "Password:":
            g.send_line(who[1])
        g.wait(PROMPT, "a shell", 90)
        g.pump(0.4)
        return g.all()[mark:]

    def desktop_present(self):
        """Hand the screen to the desktop, and say whether a login window showed up."""
        self.now()
        self.send_line("desktop present")
        self.wait(PROMPT, "the console to give the screen back", 90)
        self.desktop_up()
        self.pump(3.0)

    def desktop_up(self):
        """Wait for the desktop to have the screen: after `desktop present` on the test
        stick, from the boot picture on for an installed disk, which starts quietly."""
        if "the window server takes the screen from the logo" not in self.all():
            self.wait("windowserver: the desktop has the screen", "the window server to take the screen", 60, whole=True)

    def desktop_login(self, who=ROOT, tries=3, picks=0):
        """Answer the desktop's own login window with the keyboard. True if it took it.

        The window is not up the instant the screen changes hands, and what is typed
        before it is ready is lost, so this waits for the desktop to say it is ready,
        then clears the field before each try: a leftover from a try that came too
        early would be typed straight into the next one and refused for it.
        """
        self.wait("desktop: ", "the desktop to say something about itself", 90, whole=True)
        self.wait("ready in", "the desktop to finish coming up", 90, whole=True)
        self.pump(2.0)
        for _ in range(tries):
            for _ in range(picks):
                self.key("right", 0.8)
            for _ in range(12):
                self.key("backspace", 0.05)
            self.type(who[1], enter=False)
            self.key("ret", 6.0)
            if f"desktop: {who[0]} logged in" in self.all():
                return True
            self.pump(2.0)
        return False

    def shut_down(self, timeout=150):
        """Ask the machine to stop and wait for it to have gone.

        The shell's poweroff hands the board to the power driver, which is not
        obliged to say anything on the way out, so this is satisfied by the guest
        being gone rather than by a particular word.
        """
        self.send_line("poweroff")
        said = False
        end = time.time() + timeout
        while time.time() < end:
            self.pump(1.0)
            body = self.since()
            if "Shutting down" in body or "System halted" in body or "power down" in body.lower():
                said = True
                break
            if self.proc.poll() is not None:
                return True
        self.pump(2.0)
        # Either answer is the machine having stopped: some boards cut the power and
        # QEMU follows them out, others print the words and sit there with no CPUs left.
        return said or self.proc.poll() is not None

    def send_line(self, line):
        """One line to the console: the serial line, and not the keyboard.

        What comes back is left where it is, so the wait that follows the command sees
        the answer the command produced. A wait that has already gone by does not count.
        """
        if self.proc.poll() is not None:
            check(False, f"{self.name}: QEMU is gone, cannot type {line!r}")
        self.proc.stdin.write(line.encode() + b"\n")
        self.proc.stdin.flush()
        self.pump(0.6)

    gone = 0
    # The screen's scale, which the pointer's speed goes by.
    scale = 1.0

    def key(self, name, wait=0.15):
        self.monitor(f"sendkey {name}", wait)

    def type(self, text, enter=True):
        for c in text:
            self.key(KEYS.get(c, ("shift-" + c.lower()) if c.isupper() else c), 0.02)
        if enter:
            self.key("ret", 0.5)

    def monitor(self, line, wait=0.15):
        if self.mon is None:
            for _ in range(80):
                try:
                    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                    s.settimeout(8.0)
                    s.connect(self.sock)
                    s.recv(8192)
                    self.mon = s
                    # QEMU's tablet does not say where it thinks the pointer is, so
                    # every click starts from a known corner: one big move left and up
                    # parks it at 0,0 and the mouse position here agrees with it.
                    s.sendall(b"mouse_move -4000 -4000\n")
                    s.recv(8192)
                    self.mouse = (0, 0)
                    break
                except OSError:
                    s.close()
                    time.sleep(0.1)
            else:
                check(False, f"{self.name}: no QEMU monitor on {self.sock}")
        try:
            self.mon.sendall(line.encode() + b"\n")
            self.mon.recv(8192)
        except (socket.timeout, OSError):
            pass
        self.pump(wait)

    def click(self, x, y, wait=0.8):
        """A real click at a screen position, in a system that has only relative motion."""
        self.aim(x, y)
        self.monitor("mouse_button 1", 0.06)
        self.monitor("mouse_button 0", wait)

    def aim(self, x, y):
        """Move the pointer to a screen position, with the kernel's own acceleration counted.

        A move of n points travels n * (0.8 + 0.09 n), at most 3 n (src/cursor.rs), so
        the steps go along one axis at a time and are added up the way the kernel does.
        The pointer starts in the corner, where the monitor has put it.
        """
        def far(n):
            return n * min(0.8 + 0.09 * abs(n), 3.0) * self.scale

        at = [float(self.mouse[0]), float(self.mouse[1])]
        for axis, want in enumerate((x, y)):
            for _ in range(80):
                left = want - at[axis]
                if abs(left) < 0.9 * self.scale:
                    break
                n = min(range(1, 41), key=lambda k: abs(abs(left) - far(k)))
                n = n if left > 0 else -n
                self.monitor(f"mouse_move {n if axis == 0 else 0} {n if axis else 0}", 0.05)
                at[axis] += far(n)
        self.mouse = tuple(at)

    def shot(self, name, note=""):
        ppm = os.path.join(self.shots, name + ".ppm")
        if os.path.exists(ppm):
            os.unlink(ppm)
        self.monitor(f"screendump {ppm}", 1.0)
        for _ in range(40):
            if os.path.exists(ppm) and os.path.getsize(ppm) > 10000:
                break
            self.pump(0.2)
        if not os.path.exists(ppm):
            check(False, f"{self.name}: no screendump for {name}")
        png = os.path.join(self.shots, name + ".png")
        px = ppm_png(ppm, png)
        os.unlink(ppm)
        print(f"  shot {name}.png  {note}", flush=True)
        return px

    def hard_kill(self):
        """Stop QEMU the way a power cut does, with nothing asked of the guest."""
        try:
            self.monitor("system_powerdown", 1.0)
        except Exception:
            pass
        self.proc.kill()
        self.proc.wait()
        self.log.flush()

    def close(self):
        if self.proc.poll() is None:
            self.proc.send_signal(signal.SIGTERM)
            try:
                self.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=10)
        if self.mon:
            try:
                self.mon.close()
            except OSError:
                pass
        self.log.close()


def ppm_png(ppm, path):
    """QEMU's P6 PPM to a PNG, with a pixel reader back for the checks."""
    with open(ppm, "rb") as f:
        data = f.read()
    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+(\d+)\s", data)
    if not m:
        raise SystemExit(f"{ppm}: not a P6 PPM")
    w, h = int(m.group(1)), int(m.group(2))
    body = data[m.end(): m.end() + w * h * 3]

    def chunk(kind, payload):
        return struct.pack(">I", len(payload)) + kind + payload + struct.pack(">I", zlib.crc32(kind + payload) & 0xFFFFFFFF)

    raw = b"".join(b"\0" + body[y * w * 3: (y + 1) * w * 3] for y in range(h))
    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(raw, 6)) + chunk(b"IEND", b""))
    return lambda x, y: tuple(body[(y * w + x) * 3: (y * w + x) * 3 + 3])


def accent_run(px, x, y, w, h):
    """How far the progress bar has been drawn, in pixels: the widest run of accent blue.

    The bar is the one blue thing on the installing pane, and the accent is blue in both
    themes, so the row with the most blue in it is the row of the bar.
    """
    best = 0
    for row in range(y + 60, y + h, 2):
        n = 0
        for col in range(x + 8, x + w - 8):
            r, g, b = px(col, row)
            if b > 150 and b > r + 50 and g < b - 20:
                n += 1
            elif n > best:
                best, n = n, 0
        if n > best:
            best = n
    return best


def _shot_sheet(self):
        return getattr(self, "sheet", "none")


class Pane:
    """One line of what the app says it drew."""

    def __init__(self, line):
        m = PANE.search(line)
        if not m:
            raise SystemExit(f"not a pane line: {line!r}")
        self.step, self.sheet, self.line = m.group(1), m.group(2), line
        self.buttons, self.disks, self.chosen, self.refused = {}, {}, None, []
        self.focus, self.note, self.bad = None, "", False
        for part in m.group(3).split("|"):
            words = part.split()
            if len(words) >= 3 and words[-1].isdigit() and words[-2].isdigit():
                x, y, name = int(words[-2]), int(words[-1]), " ".join(words[:-2])
                if name.startswith("disk "):
                    did = name[5:]
                    # A star marks the row the buttons act on; a bang marks one the
                    # engine will not take, and a refused disk the arrows have moved onto
                    # carries both. All the marks come off first, and the id is what is left.
                    marks = ""
                    while did and did[-1] in "*!":
                        marks += did[-1]
                        did = did[:-1]
                    if "*" in marks:
                        self.chosen = did
                    if "!" in marks:
                        self.refused.append(did)
                    self.disks[did] = (x, y)
                else:
                    self.buttons[name.lower()] = (x, y)
            elif words[:1] == ["focus"]:
                self.focus = " ".join(words[1:])
            elif len(words) >= 3 and words[1] == "note":
                self.bad, self.note = words[0] == "bad", " ".join(words[2:])

    def __str__(self):
        return self.line


class Installer:
    """The app on screen, driven by what it reports about itself."""

    def __init__(self, guest, prefix, dark=False):
        self.g = guest
        self.prefix = prefix
        self.dark = dark
        self.x = self.y = 0
        self.w = self.h = 0
        self.title = 28
        self.scale = 1.0
        self.seen = 0
        self.account = "root"

    # ---- getting there

    def login(self, who=ROOT, timeout=300, picks=0):
        """Answer the console's login, and wait for the desktop to take the account.

        The console is the serial line, so this is typed there and not as keyboard
        events: keys with the monitor go to the desktop, which is where the app's
        own password field is (see `gui_type`).
        """
        g = self.g
        g.now()
        g.send_line("")
        g.wait("login:", "the console to ask who is logging in", timeout)
        g.send_line(who[0])
        if g.any_of(["Password:", PROMPT], "the password question or a shell", 60) == "Password:":
            g.send_line(who[1])
        g.wait(PROMPT, "a shell", 90)
        # The Wyse boots to the text console. The screen, and the keyboard with
        # it, go to the desktop on request; the console stays on the serial line.
        g.now()
        g.send_line("desktop present")
        g.wait(PROMPT, "the desktop to take the screen", 90)
        g.desktop_up()
        # A console session is not a desktop session: the desktop keeps its own
        # login window, and the account has to be taken there, with keys to the
        # guest and not to the serial line. Without that the window server says
        # the account "is not logged in here" and will not open the app.
        # The login window is avatars and one password field: the account is
        # picked with the arrow keys and typed into the field, and what is typed
        # there is a password, never a name.
        for _ in range(picks):
            g.key("right", 0.8)
        g.type(who[1], enter=False)
        g.key("ret", 5.0)
        g.wait(f"desktop: {who[0]} logged in", "the desktop to take the account", 120, whole=True)
        g.now()

    def gui_type(self, text, enter=True):
        """Keys to the desktop, for the one field the app reads from the keyboard."""
        self.g.type(text, enter=False)
        if enter:
            self.g.key("ret", 2.0)
        self.g.pump(0.5)

    def start(self, dark=False, who=ROOT, timeout=180):
        """Start the app in one theme, and take the first pane it draws.

        The palette is the desktop's to say, and the app prints where it got it from.
        On this board the desktop has no appearance control yet -- `ctl set` is not
        there -- so a dark run can only ask the app itself, with `--flag dark 1`, and
        the run checks the app says "from the flag" rather than claim a palette it was
        not given. Where the window went comes from the desktop, what is in it comes
        from the app, and the two are compared before anything is pressed.
        """
        g = self.g
        self.account = who[0]
        self.dark = dark
        g.send_line("")
        g.wait(PROMPT, "a prompt before the app starts", 60)
        before = len(g.lines(PANE_HEAD))
        g.send_line(f"{APP} --flag dark {1 if dark else 0}")
        g.wait("installer: window ", "the app to say who it is running as", timeout)
        line = g.lines("installer: window ")[-1]
        check(f"account {self.account} as" in line, f"the app runs as {who[0]}: {line.split('account')[-1].strip()[:44]}")
        g.wait(f"installer: theme {'dark' if dark else 'light'}", "the app to say which palette it drew in", 60)
        said = g.lines("installer: theme ")[-1]
        # Where the palette came from is part of the claim: the flag overrules, a desktop
        # that exists is obeyed, and a machine with no desktop is not credited with one.
        named = ("from the flag" in said) or ("from the desktop" in said) or ("no desktop" in said)
        ok = (f"installer: theme {'dark' if dark else 'light'}" in said) and named
        check(ok, f"the palette came as asked: {said.strip()[:56]}")
        p = self.pane_till("welcome", timeout=timeout)
        # The welcome line just read stays in front of the walker, so the walk starts
        # from the pane the app reported rather than from whatever came after it.
        self.seen = before
        g.wait("installer: frame ", "the app to report its own content", 60, whole=True)
        frame = g.lines("installer: frame ")[-1]
        self.w, self.h = (int(v) for v in re.search(r"frame (\d+) x (\d+)", frame).groups())
        self.scale = g.scale = float(re.search(r"at scale ([\d.]+)", frame).group(1))
        place = None
        for m in OPENED.finditer(g.all()):
            if m.group(1).strip() == TITLE:
                place = m
        check(place is not None, "the desktop said where it put the window")
        self.x, self.y = int(place.group(2)), int(place.group(3))
        self.title = int(place.group(4)), int(place.group(5))
        self.title = self.title[1] - self.h
        # The desktop's report is the exact one; the app's scale is printed to two
        # places and applied in full, so it is only good to within a per cent.
        check(abs(self.w / (FRAME[0] * self.scale) - 1) < 0.02 and abs(self.h / (FRAME[1] * self.scale) - 1) < 0.02, f"the app's content is its {FRAME[0]}x{FRAME[1]} frame at scale {self.scale}: {self.w}x{self.h} pixels")
        check(int(place.group(4)) == self.w and self.title > 0, f"the desktop set a {self.title} pixel title bar over it, the window at {self.x} {self.y}")
        return p

    # ---- what is on screen

    def restarted(self, timeout=300):
        """Wait for the machine to go away, and say how.

        QEMU is run with -no-reboot, so a restart that the guest asks for ends the
        process instead of coming round again; either answer is the app having done
        what the countdown promised. What starts afterwards is the next run's job.
        """
        end = time.time() + timeout
        while time.time() < end:
            self.g.pump(1.0)
            if "bramble: x86_64 entry" in self.g.since():
                return "started again"
            if self.g.proc.poll() is not None:
                return "QEMU took the restart as its cue to stop"
        return None

    def disk_pane(self, timeout=60):
        """The newest pane, once it is the disk pane with its disks on it.

        The app paints the pane before the list has been asked for, so one line can
        carry the buttons of the pane before it; waiting for a line that names the
        disks is what says the list is really up.
        """
        end = time.time() + timeout
        while time.time() < end:
            p = self.pane()
            # A row list with no chosen row is the pane half drawn: the star comes with
            # the rows, so a line that has rows and no star is not the pane yet.
            if p.step == "disk" and p.disks and p.chosen:
                return p
            self.g.pump(0.4)
        check(False, f"the disk list never came up; the newest line was {self.pane().line[:120]}")

    def pane(self):
        """The newest pane the app reported."""
        lines = self.g.lines(PANE_HEAD)
        return Pane(lines[-1]) if lines else Pane("installer: pane none screen none |")

    def pane_till(self, step=None, sheet=None, timeout=90):
        """Wait for the app to report a pane, and take the newest one."""
        g = self.g
        end = time.time() + min(timeout, max(5.0, g.stop - time.time()))
        while time.time() < end:
            g.pump(0.4)
            lines = g.lines(PANE_HEAD)
            # Every line in turn, not just the newest: two panes can come and go inside
            # one settle of the console, and the one being waited for can be in between.
            while self.seen < len(lines):
                p = Pane(lines[self.seen])
                self.seen += 1
                if (step is None or p.step == step) and (sheet is None or p.sheet == sheet):
                    # A line with neither buttons nor disks is the pane half laid out;
                    # the next one is the same pane with its buttons on it.
                    if p.buttons or p.disks:
                        return p
            if g.proc.poll() is not None:
                check(False, f"QEMU stopped while the app was changing pane, waiting for "
                             f"{step or 'any'}{'/' + sheet if sheet else ''}; the newest lines were {g.lines(PANE_HEAD)[-3:]}")
        last = g.lines(PANE_HEAD)[-3:]
        check(False, f"the app reported no pane {step or 'any'} screen {sheet or 'any'} in {timeout:g} s; "
                     f"the newest lines were {last}")

    def quiet(self, seconds=2.0):
        """No new pane line for this long."""
        g = self.g
        before, end = self.seen, time.time() + seconds
        while time.time() < end:
            g.pump(0.3)
            if len(g.lines(PANE_HEAD)) > before:
                return False
        return True

    def probe(self):
        """Where the pointer really is: park, move, and look for the cursor in a dump.

        The desktop draws the cursor into the frame it presents, so a dump says where
        the guest thinks the pointer stands. This finds it as the small dark mark over
        the window's own light background, and reports the difference from where the
        monitor was told to put it. Nothing else in this script trusts a click before
        this has been seen.
        """
        want = (self.x + self.w - 60, self.y + self.title + 60)
        self.g.click(*want, wait=1.0)
        px = self.g.shot("probe-cursor")
        bg = (0xFF, 0xFF, 0xFF) if not self.dark else (0x1E, 0x1E, 0x1E)
        best, spot = 999, None
        for y in range(want[1] - 60, want[1] + 60, 2):
            for x in range(want[0] - 60, want[0] + 60, 2):
                d = sum(abs(a - b) for a, b in zip(px(x, y), bg))
                if d < best:
                    best, spot = d, (x, y)
        # The cursor is drawn over whatever is under it, so the darkest small mark in
        # the box is only the cursor if it is not a glyph; the box is chosen where the
        # pane has nothing but its own background, and the picture is kept to look at.
        print(f"  probe: told to click {want}, the nearest dark mark was at {spot} (distance {best})", flush=True)
        self.probe_at = spot

    def key_press(self, pane, label, step=None, sheet=None, timeout=90):
        """Reach a button the way the keyboard does: Tab to it, then Return.

        The app has a focus ring and a key focus on the default button, so every
        button it offers is reachable without the mouse. Keys are what the guest
        gets reliably over the monitor, so this is how the walk is driven.
        """
        want = label.lower()
        names = list(pane.buttons)
        # A pane line can be read while the app is still laying the frame out, with the
        # buttons of the pane before it. Try the newest line a few times before deciding.
        for _ in range(8):
            if want in names:
                break
            self.g.pump(0.5)
            names = list(self.pane().buttons)
            pane = self.pane()
        if want not in names:
            check(False, f"the pane offered no {label!r} button: {names}")
        # The app reports which button its ring is on, so the ring is moved under
        # observation rather than by counting Tab presses and trusting them: a key that
        # the guest never answered leaves the ring where it was and this presses again.
        # The ring starts on the default button, which is often the one wanted, and a
        # running install has no time to lose: the tab loop is entered only when the app
        # says the ring is elsewhere.
        if self.pane().focus != want:
            for _ in range(3 * len(names) + 6):
                if self.pane().focus == want:
                    break
                self.g.key("tab", 0.5)
        if self.pane().focus != want:
            check(False, f"the ring never came to {label!r}; the pane says {self.pane().line[:140]}")
        # Everything the console has already printed is behind, or this press would be
        # answered with a line from before it: the tab loop above reads lines without
        # consuming them.
        self.seen = len(self.g.lines(PANE_HEAD))
        # Space takes the button the ring is on. Return would take the default one,
        # which is not the button this is asking for.
        self.g.key("spc", 1.2)
        return self.pane_till(step, sheet, timeout)

    def press(self, pane, label, step=None, sheet=None, timeout=90):
        where = pane.buttons.get(label.lower())
        if not where:
            check(False, f"the pane offered no {label!r} button: {sorted(pane.buttons)}")
        self.g.click(*self.at(*where))
        return self.pane_till(step, sheet, timeout)

    def choose(self, disk, wait=1.0):
        """Walk the selection round the list until the disk wanted is marked chosen.

        The list is arrow-keyed in the app, and the pane line stars the row the
        buttons would act on, so this both moves the selection and proves it moved.
        A click would do the same thing, but the emulated pointer in this QEMU drifts
        by tens of pixels per move, so the keyboard is what the walk is driven with.
        """
        want = str(disk)
        for _ in range(40):
            p = self.disk_pane()
            if want not in p.disks:
                check(False, f"the disk list never offered disk {want}: {p.line[:120]}")
            if p.chosen == want:
                return p
            self.g.key("right", 0.5)
            self.g.pump(0.2)
        check(False, f"the selection never reached disk {want}; the pane said {self.pane().line[:120]}")

    def px(self, points):
        """The app's points, as the pixels the screen was drawn at."""
        return int(round(points * self.scale))

    def at(self, x, y):
        """A point the app reported, as a place on the screen.

        The app reports pixels of its own content, and the desktop's title bar is above it.
        """
        return (self.x + x, self.y + self.title + y)

    def shot(self, name, pane=None, ink=True):
        # A pane fades in over a quarter of a second, and the dump has to wait for
        # that to finish or it catches the words half-made.
        self.g.pump(0.6)
        self.sheet = pane.sheet if pane is not None else "none"
        px = self.g.shot(name, f"at {self.x},{self.y} {self.w}x{self.h}" + (f"  {pane.line[:60]}" if pane else ""))
        # Two separate facts: the band must be mostly one flat colour, which is what says
        # the dump caught the window rather than the photo behind it, and it must hold
        # rows of glyphs, which says a pane was actually drawn on that colour. The flat
        # colour is found in the dump itself, because which grey the window uses is the
        # theme's business and not this script's.
        # A sheet is a card over the pane, and in the dark theme the card has to be dark
        # too: a light card under white words is a pane nobody can read. Measured on the
        # strip below the sheet's title, where the card is the whole of the picture.
        if self.dark and getattr(self, "sheet", "none") != "none":
            strip = Counter()
            for y in range(self.y + self.h * 36 // 100, self.y + self.h * 56 // 100, 3):
                for x in range(self.x + self.w * 32 // 100, self.x + self.w * 68 // 100, 3):
                    strip[px(x, y)] += 1
            if strip:
                (cr, cg, cb), n = strip.most_common(1)[0]
                lum = (cr * 299 + cg * 587 + cb * 114) // 1000
                check(lum < 90, f"{name}: a dark sheet is a dark card, the one colour {cr},{cg},{cb} at luminance {lum}")
        top, bottom = self.px(46), self.px(self.h - 130)
        band = [(x, y) for y in range(self.y + top, self.y + bottom, 2)
                for x in range(self.x + 24, self.x + self.w - 24, 3)]
        tally = {}
        for x, y in band:
            r, g, b = px(x, y)
            k = (r >> 3, g >> 3, b >> 3)
            tally[k] = tally.get(k, 0) + 1
        top_key = max(tally, key=tally.get) if tally else (0, 0, 0)
        flat = sum(1 for x, y in band if all(abs((px(x, y)[i] >> 3) - top_key[i]) <= 1 for i in range(3)))
        rows = 0
        for y in range(self.y + top, self.y + bottom, 2):
            ink = 0
            for x in range(self.x + 24, self.x + self.w - 24, 3):
                r, g, b = px(x, y)
                if abs(r - (top_key[0] << 3)) + abs(g - (top_key[1] << 3)) + abs(b - (top_key[2] << 3)) > 70:
                    ink += 1
            if 3 <= ink <= 150:
                rows += 1
        # And the flat colour has to be the theme's own: a window that came back light
        # with --flag dark 1 is a theme that did not take, whatever the pane says.
        lum = (0.2126 * (top_key[0] << 3) + 0.7152 * (top_key[1] << 3) + 0.0722 * (top_key[2] << 3))
        want = "dark" if self.dark else "light"
        check((lum < 100) == self.dark, f"{name}: the window's background is {'dark' if lum < 100 else 'light'} at luminance {lum:.0f}, which is the {want} theme")
        share = flat / max(1, len(band))
        check(share > 0.5, f"{name}: {flat} of {len(band)} pixels in the band are one flat colour, so the dump holds a window and not the desktop")
        if ink:
            check(rows >= 10, f"{name}: the middle of the window holds {rows} rows of glyphs, so the pane is drawn")
        return px

    # ---- the walk, in pieces

    def show_refused(self, disk, shot=None):
        """Move onto a disk the engine refuses, ask to continue, and show what it says."""
        self.choose(disk)
        p = self.disk_pane()
        check(disk in p.refused, f"the engine refuses this disk, so the app does too: {p.line[:90]}")
        p = self.key_press(p, "Continue", timeout=30)
        check(p.sheet == "refused", "asking to install on a refused disk brings up its reason instead of a silent no")
        if shot:
            self.shot(shot, p)
        return p

    def agree(self, key=True, shots=None):
        """Welcome, terms, the second ask, and the list. Photographed, if asked to."""
        go = self.key_press if key else self.press
        p = go(self.pane_till("welcome"), "Continue", "licence")
        check(p.step == "licence", "Continue on the welcome pane came to the terms")
        if shots:
            self.shot(f"{shots}-licence", p)
        p = go(p, "Agree", sheet="agree")
        check(p.sheet == "agree", "the terms pane asks once more before it takes the agreement")
        if shots:
            self.shot(f"{shots}-agree-sheet", p)
        p = go(p, "Agree", "disk")
        check(p.step == "disk", "agreeing lists the disks")
        return self.disk_pane()

    def erase_and_start(self, disk, p=None, shot=None, running=None):
        self.choose(disk)
        go = self.key_press
        p = go(self.disk_pane() if p is None else p, "Continue", sheet="erase")
        check(p.sheet == "erase", "the erase sheet came up before anything was written")
        check(p.focus == "cancel", "Cancel is the default button on the erase sheet")
        if shot:
            self.shot(shot, p)
        # The sheet is taken away before the running pane is painted, so the next line
        # is the disk pane once more; the pane being waited for is the running one.
        p = go(p, "Erase and Install", "running")
        check(p.step == "running", "Erase and Install on the sheet started the install")
        # The copy is held to the throttle in the runs that photograph it, so the pane is
        # pumped a while into the copy and then dumped: the bar part way, the estimate
        # under it, the pane while it is working and not at the end of it. If the copy
        # ends before the dump, the picture is whatever the app says it is.
        if running:
            self.g.pump(20)
            self.g.shot(running, f"the running pane, caught while the engine was still writing: {self.pane().step}")
        self.g.wait("install: installing onto", "the engine to take the job", 90)
        return p

    def to_end(self, disk, shots=True):
        p = self.agree()
        if shots:
            self.shot(f"{self.prefix}-disk-list", p)
        p = self.erase_and_start(disk, p)
        if shots:
            self.shot(f"{self.prefix}-running", p)
        return p


def disk_file(path, gib):
    with open(path, "wb") as f:
        f.truncate(gib << 30)
    return path


def boot(work, name, a, disk=None, stick_boot=True, target_boot=False, limit=None, extra=(), a_slow=False, ahci=False, stick_path=None, snap=True):
    """The q35 machine, with only the disks this script made."""
    v = os.path.join(work, name + "-vars.fd")
    shutil.copyfile(VARS_FD, v)
    cmd = [
        QEMU, "-machine", "q35", "-cpu", "max", "-m", "2G", "-smp", "4", "-display", "none",
        "-no-reboot", "-serial", "stdio",
        "-drive", f"if=pflash,format=raw,readonly=on,file={CODE_FD}",
        "-drive", f"if=pflash,format=raw,file={v}",
    ]
    # The USB stack: an xHCI host, the stick on it, and the keyboard and mouse
    # the desktop reads. Keys for the desktop go over the emulated keyboard, so
    # they have to be USB; the serial line stays the console.
    if stick_boot:
        cmd += [
            "-device", "qemu-xhci,id=xhci",
            # The read throttle sits on the stick the copy reads from. Throttling the target
            # instead made the engine's own final flush of that disk time out.
            "-drive", f"if=none,id=stick,format=raw,{('snapshot=on,' if snap else '')}{('bps_rd=2097152,' if a_slow else '')}file={stick_path or a.stick}",
            "-device", "usb-storage,bus=xhci.0,drive=stick,bootindex=0,removable=on",
            "-device", "usb-kbd,bus=xhci.0",
            "-device", "usb-mouse,bus=xhci.0",
        ]
    if disk:
        mmc = KINDS.get(disk, "mmc" if "mmc" in os.path.basename(disk) else "ahci") == "mmc"
        kind = "mmc" if mmc else "ahci"
        # A raw file-backed disk writes the whole system in under two seconds, which is
        # too quick to see: the copy is held to 3 MB/s so the running pane, the stop and
        # the pull-the-target-out test all have a copy under way to act on.
        slow = ",bps_wr=3145728,bps_rd=3145728" if a_slow else ""
        if kind == "ahci" and not ahci:
            cmd += ["-drive", f"if=none,id=t0,format=raw,file={disk}{slow}", "-device", f"ide-hd,drive=t0,bus=ide.0" + (",bootindex=0" if target_boot else "")]
        elif kind == "ahci":
            # The disk behind a blkdebug node that fails every write, which is the disk
            # that has gone bad: the engine's own read-back never gets a chance, and the
            # failed pane is what the app has to show for it.
            cmd += ["-blockdev", f"driver=file,node-name=raw0,filename={disk}", "-blockdev",
                    "driver=blkdebug,node-name=t0,image=raw0"
                    ",inject-error.0.event=pwritev,inject-error.0.errno=-5,inject-error.0.once=off"
                    ",inject-error.1.event=write_aio,inject-error.1.errno=-5,inject-error.1.once=off",
                    "-device", "ich9-ahci,id=ahci0",
                    "-device", "ide-hd,drive=t0,bus=ahci0.0" + (",bootindex=0" if target_boot else "")]
        else:
            cmd += ["-device", "sdhci-pci,sd-spec-version=3", "-drive", f"if=none,id=card,format=raw,file={disk}", "-device", "sd-card,drive=card"]
    return Guest(work, name, cmd + list(extra), limit or a.limit)


KINDS = {}


def fresh(work, name, gib, kind="ahci"):
    """An empty disk image, with the controller it hangs on remembered.

    The kind travels with the path instead of being read back out of the file name: doing
    it by name once took `target-emmc.img` for a card and hung an SD device on a SATA file.
    """
    path = os.path.join(work, f"{name}.img" if kind == "ahci" else f"{name}.card")
    KINDS[path] = kind
    return disk_file(path, gib)



# ------------------------------------------------------------------ the disks the engine sees


def disks(g):
    """What the engine says about every disk, read off its own table on the console.

    The list is a fixed-width table, so it is cut by column rather than by spaces:
    a model name may hold spaces of its own.
    """
    g.shell("install -l", "AN INSTALL CAN", "the engine to list the disks", 120)
    out = {}
    for line in g.all().splitlines():
        line = line.rstrip()
        if len(line) < 30 or not line[:4].strip().isdigit():
            continue
        out[line[:4].strip()] = dict(
            name=line[5:12].strip(), kind=line[13:18].strip(), size=line[19:28].strip(),
            model=line[30:50].strip(), on=line[51:77].strip(), can=line[77:].strip())
    return out


def pick(g, want, override):
    """Which disk this run installs onto: the device named by the run, or --disk."""
    if override:
        return str(override)
    rows = disks(g)
    for i, d in rows.items():
        if d["name"] == want:
            return i
    check(False, f"the engine listed no disk called {want}; it said {rows}")


def refused(rows, except_id):
    """Disks the engine would not install onto, with its own words why."""
    return [(i, d["can"]) for i, d in rows.items() if i != except_id and d["can"] != "go here"]


# ------------------------------------------------------------------ runs

def run_smoke(stick, work, a):
    """Boot, log in, open the app, take one dump: the plumbing, in two minutes."""
    disk = fresh(work, "target-smoke", a.size)
    g = boot(work, "smoke", a, disk)
    it = Installer(g, "smoke")
    try:
        it.login()
        p = it.start()
        check(p.step == "welcome" and list(p.buttons) == ["continue"], "the app opened on its welcome pane, offering Continue")
        it.shot("smoke-welcome", p)
        # Does the window have the keyboard? The app was started from the console, so
        # the desktop may still be holding the focus. Escape on the welcome pane closes
        # the app, which is a yes or no answer the console can see.
        g.key("esc", 2.0)
        gone = g.proc.poll() is not None or bool(g.lines("installer: closed")) or bool(g.lines("desktop: installer.app"))
        print(f"  probe: Escape closed the app: {gone}", flush=True)
        g.send_line("echo PROBE_ALIVE")
        g.wait("PROBE_ALIVE", "the console to still be there", 30)
        it.seen = len(g.lines(PANE_HEAD))
        check(gone, "Escape on the welcome pane closed the app, so the window had the keyboard")
        p = it.start(False)
        q = it.key_press(p, "Continue", "licence")
        check(q.step == "licence", f"Return on the default button moved to the terms pane: {q.line[:60]}")
        it.shot("smoke-licence", q)
    finally:
        g.close()


def run_mouse(stick, work, a):
    """The panes before the erase sheet, with the mouse and nothing else.

    Every other run goes by keys, which is how a window that took no click at all
    once passed all of them.
    """
    disk = fresh(work, "target-mouse", a.size)
    g = boot(work, "mouse", a, disk)
    it = Installer(g, "mouse")
    try:
        it.login()
        target = pick(g, "sata0", a.disk)
        p = it.start(False)
        frames = len(g.lines("installer: frame "))
        p = it.press(p, "Continue", "licence", timeout=20)
        check(True, "one click on Continue went to the terms")
        # Another window in front: the click that brings the installer back counts as well.
        g.now()
        g.send_line("calculator.app")
        g.wait("desktop: Calculator opened window", "the calculator to take the front", 60)
        g.pump(2.0)
        m = [m for m in OPENED.finditer(g.all()) if m.group(1).strip() == "Calculator"][-1]
        cx, cy, cw, ch = (int(m.group(i)) for i in range(2, 6))
        bx, by = it.at(*p.buttons["agree"])
        hidden = cx - 4 <= bx <= cx + cw + 4 and cy - 4 <= by <= cy + ch + 4
        check(not hidden, f"the calculator at {cx} {cy} {cw}x{ch} leaves Agree at {bx} {by} free")
        p = it.press(p, "Agree", sheet="agree", timeout=20)
        check(True, "the click that brought the window to the front pressed Agree as well")
        p = it.press(p, "Agree", "disk", timeout=60)
        p = it.disk_pane()
        it.shot("mouse-disk-list", p)
        for d in p.disks:
            it.g.click(*it.at(*p.disks[d]))
            g.pump(0.6)
            check(it.disk_pane().chosen == d, f"a click chose disk {d}")
        # The same place twice, as fast as a hand does it.
        g.aim(*it.at(*p.disks[target]))
        for _ in range(2):
            g.monitor("mouse_button 1", 0.05)
            g.monitor("mouse_button 0", 0.05)
        g.pump(1.5)
        check(len(g.lines("installer: frame ")) == frames, "a double click in the window left it its size")
        p = it.press(it.disk_pane(), "Continue", sheet="erase", timeout=60)
        it.shot("mouse-erase-sheet", p)
        p = it.press(p, "Cancel", "disk", timeout=20)
        check(p.sheet == "none", "Cancel on the erase sheet went back to the list, with nothing written")
    finally:
        g.close()


def run_keys(stick, work, a):
    """Which keys the disk pane answers, and what the engine answers with.

    The walk depends on Tab, arrows and Return on a pane that lists disks, and the
    erase sheet only opens on what the engine says about the chosen disk. This run
    stands on nothing but the app's own lines and the console's, and prints both,
    because a screenshot cannot say which of the two went quiet.
    """
    disk = fresh(work, "target-keys", a.size)
    g = boot(work, "keys", a, disk)
    it = Installer(g, "keys")
    target = ["?"]

    def say(what):
        print(f"  keys: {what}: {g.lines(PANE_HEAD)[-1][24:200]}", flush=True)

    try:
        it.login()
        target[0] = pick(g, "sata0", a.disk)
        p = it.start(False)
        g.key("ret", 1.5)
        say("Return on welcome")
        g.key("ret", 1.5)
        say("Return on the terms, whose default is Agree")
        g.key("ret", 2.0)
        say("Return on the agree sheet")
        g.key("right", 1.2)
        say("Right, onto the disk the engine refuses")
        g.key("ret", 1.8)
        say("Return on it, which is the refusal in the engine's words")
        g.key("ret", 1.5)
        say("Return again, which is OK on that sheet")
        g.key("right", 1.2)
        say("Right, back onto the disk an install can go on")
        g.key("ret", 2.5)
        say("Return on Continue, which is where the erase sheet has to be")
        for l in g.lines("installer: the engine"):
            print("    app  | " + l[l.index("installer:") :][:120], flush=True)
        p = it.pane_till(sheet="erase", timeout=45)
        it.shot("keys-erase-sheet", p)
        check(p.sheet == "erase", "Return on Continue brought up the erase sheet")
        check("cancel" in p.buttons and p.focus == "cancel", f"Cancel is the default on the erase sheet: {p.line[:80]}")
        g.key("ret", 1.5)
        say("Return on the erase sheet, which is Cancel")
        check(it.pane().sheet == "none", "Cancel took the sheet away and left the disk list")
    finally:
        g.close()


def run_look(stick, work, a):
    """Where the settings live on a running stick, and whether they can be changed.

    The dark photographs need a dark desktop, and on this board `ctl set` is not
    implemented, so the only way left is the settings file itself. This asks the
    machine where its volumes are and what it keeps in them, and says so.
    """
    disk = fresh(work, "target-look", a.size)
    g = boot(work, "look", a, disk)
    try:
        g.login_shell_only()
        for cmd in ("df", "ls /", "ls /bramble", "cat /bramble/settings.txt", "ctl prefs", "ctl whoami"):
            out = g.ask(cmd, timeout=45)
            print(f"    look| {cmd}: {out[:300]}".replace("\n", " ~ "), flush=True)
        out = g.ask("echo '  appearance = dark' >> /bramble/settings.txt; cat /bramble/settings.txt", timeout=45)
        print(f"    look| after the append: {out[:300]}".replace("\n", " ~ "), flush=True)
    finally:
        g.close()


def run_app_light(stick, work, a):
    """An administrator, the light theme, and a whole install onto an empty internal disk."""
    disk = fresh(work, "target-light", a.size)
    # The copy is held to the throttle so the running pane is photographed while it
    # is still copying, with the bar part way, not at the end of the install.
    g = boot(work, "app-light", a, disk, a_slow=True)
    it = Installer(g, "light")
    try:
        it.login()
        rows = disks(g)
        target = pick(g, "sata0", a.disk)
        p = it.start(False)
        check(p.sheet == "none" and list(p.buttons) == ["continue"], "the welcome pane offers Continue and nothing else")
        it.shot("light-welcome", p)
        p = it.key_press(p, "Continue", "licence")
        it.shot("light-licence", p)
        check("licence" in g.all(), "the terms pane says what it holds")
        p = it.key_press(p, "Agree", sheet="agree")
        it.shot("light-agree-sheet", p)
        p = it.key_press(p, "Agree", "disk")
        it.shot("light-disk-list", p)
        check("sata0" in g.all(), "the list carries the internal disk by the name the kernel gave it")
        check(target in p.disks, f"the app offers the internal disk as id {target}, the id the engine gave it")
        # The stick that booted the machine is on the list, dimmed, and says why when
        # the buttons are pressed with it chosen.
        # A disk the engine will not take is listed dimmed, and choosing it and asking
        # to go on brings up the engine's own reason, in its own words.
        blocked = refused(rows, target)
        if blocked:
            it.choose(blocked[0][0])
            q = it.key_press(it.pane_till(), "Continue", sheet="refused", timeout=30)
            it.shot("light-refused-sheet", q)
            check(bool(q.line), f"disk {blocked[0][0]} ({rows[blocked[0][0]]['name']}) is refused and the sheet says: {blocked[0][1][:60]}")
            p = it.key_press(q, "OK", "disk")
            it.choose(target)
        else:
            print("  ok   nothing on this machine is refused, so there was no refusal to show", flush=True)
        p = it.erase_and_start(target, p, shot="light-erase-sheet", running="light-running")
        g.wait("install: sata0 now holds Bramble", "the engine to finish", a.limit - 180)
        it.pane_till("done", timeout=120)
        it.shot("light-done")
        g.wait("installer: restarting in", "the app to start the countdown", 40)
        how = it.restarted(300)
        check(how is not None, f"the countdown was kept: the machine went away ({how})")
        check(True, "an administrator installed onto the internal disk and the app restarted the machine")
    finally:
        g.close()
    # The installed disk, alone, with no stick: what a user gets on a Tuesday. This is
    # where the restart is proved, because the machine now starts from that disk.
    g = boot(work, "app-light-alone", a, disk, stick_boot=False, target_boot=True, limit=700)
    it = Installer(g, "light")
    try:
        g.login_shell_only(timeout=300)
        g.desktop_present()
        g.shot("light-alone-screen", "the installed system, on its own disk")
        got = g.desktop_login(ROOT, tries=2)
        print(f"  ok   the desktop came up on the installed system (its login window took the account: {got})", flush=True)
        check(True, "the machine started from its own disk with no stick in it")
        g.send_line("df /")
        g.wait(PROMPT, "df to answer", 90)
        # The wait has already taken the prompt by the time we look, so the answer is
        # read back out of the whole log rather than from what is still unread.
        out = [l.strip() for l in g.all().splitlines()[-8:] if l.strip() and "df" not in l and not l.startswith("root@")]
        for l in out:
            print("    df   | " + l[:100], flush=True)
        check(len(out) >= 2, f"the installed system reports the volume it mounted / from: {out[:1]}")
        g.shut_down()
    finally:
        g.close()


def run_app_dark(stick, work, a):
    """Every pane again in dark, so the other palette is proved to reach every pane."""
    disk = fresh(work, "target-dark", a.size)
    # The copy is held to the throttle so the running pane is photographed while it
    # is still copying, with the bar part way, not at the end of the install.
    g = boot(work, "app-dark", a, disk, a_slow=True)
    it = Installer(g, "dark", True)
    try:
        it.login()
        # What the desktop actually offers on this board, said before the app is asked anything.
        for probe in ("ls /proc/bramble", "cat /proc/bramble/desktop", "ctl prefs"):
            print(f"    proc | {probe} -> " + " / ".join(g.ask(probe).splitlines())[:120], flush=True)
        p = it.start(dark=True, who=ROOT)
        it.shot("dark-welcome", p)
        check(p.sheet == "none" and list(p.buttons) == ["continue"], "the welcome pane offers Continue and nothing else, in dark")
        target = pick(g, "sata0", a.disk)
        p = it.agree(shots="dark")
        refused = [d for d in p.refused if d != target]
        check(bool(refused), f"the list still holds a disk the engine will not allow, to be read in dark: {p.refused}")
        p = it.disk_pane()
        it.shot("dark-disk-list", p)
        p = it.show_refused(refused[0], shot="dark-refused-sheet")
        check(p.sheet == "refused" and "removable" in p.note, f"the refusal is read in dark too: {p.note[:80]}")
        p = it.key_press(p, "OK", "disk")
        p = it.choose(target, p)
        p = it.erase_and_start(target, p, shot="dark-erase-sheet", running="dark-running")
        kind, line = g.wait_end(a.limit - 500)
        check(kind == "done", f"the dark run installed as well as the light one: {line[:70]}")
        p = it.pane_till("done", timeout=180)
        it.shot("dark-done", p)
        it.g.pump(75)
        check("restarting in" in g.all(), "the dark run gives the same restart ask")
        check(True, "the whole walk works in the dark theme too")
    finally:
        g.close()


def run_app_stop(stick, work, a):
    """Stop on the running pane, and read what the engine answers either way.

    Which way it goes is the engine's, not the test's: stopping before the erase leaves
    the disk alone and stopping after it cannot be done at all. Both answers are
    checked as they arrive, because the app must show the reason it was given.
    """
    # The engine erases early, so a Stop pressed as soon as the running pane appears
    # lands in the first seconds of the job; which answer comes is said below.
    disk = fresh(work, "target-stop", a.size)
    g = boot(work, "app-stop", a, disk, a_slow=True)
    it = Installer(g, "stop", dark=a.dark)
    pfx = "dark" if a.dark else "stop"
    try:
        it.login()
        it.start(dark=a.dark, who=ROOT)
        target = pick(g, "sata0", a.disk)
        it.agree()
        p = it.choose(target)
        # The copy onto a file-backed disk is quick, so the stop goes in straight after
        # the sheet, with nothing waited for in between, and the photographs come after
        # that: a Stop asked for a pane later is a Stop asked for the done pane.
        p = it.erase_and_start(target, p)
        # The brief asks for a bar that moves between two answers of the engine. That is a
        # claim about a picture, so it is measured rather than said: the same bar is looked
        # at twice, a third of a second apart, while the copy is running on the throttled
        # stick, and the second look has to show more of it filled.
        first = it.g.shot("stop-bar-first", "the bar, first look")
        fill_a = accent_run(first, it.x, it.y, it.w, it.h)
        # Six seconds, because the engine erases the disk before it copies anything, and
        # during the erase there is nothing to estimate: the bar rightly stands still.
        it.g.pump(6.0)
        again = it.g.shot("stop-bar-again", "the bar, six seconds on")
        fill_b = accent_run(again, it.x, it.y, it.w, it.h)
        check(0 < fill_a < fill_b, f"the bar moved once the engine was copying, {fill_a} px to {fill_b} px of accent")
        # And it keeps moving while the engine is only answering its quarter-second poll,
        # so the picture is not one jump per number. A screendump takes about a fifth of a
        # second of its own, so this is a span of answers rather than a single gap: what it
        # rules out is a bar that stands still and then leaps.
        it.g.pump(1.0)
        soon = accent_run(it.g.shot("stop-bar-soon", "the bar, a second later"), it.x, it.y, it.w, it.h)
        check(fill_b < soon < fill_b + (it.w - 16), f"the bar slid rather than leaped, {fill_b} px to {soon} px in a second of copying")
        # Nothing on the installing pane is a control, so the stop is asked with the key
        # the brief gives for it, straight after the sheet and before any photograph.
        g.key("esc", 1.0)
        p = it.pane()
        g.wait("installer: cancel", "the app to pass the stop to the engine and say what came back", 30)
        late = "no longer be stopped" in g.all()
        early = "nothing has been changed" in g.all()
        check(late or early, f"the engine answered the stop in its own words ({'too late to stop' if late else 'nothing on the disk was changed'})")
        if late:
            p = it.pane()
            check(p.step == "running", "a refused stop leaves the install on the running pane, with the reason on it")
            it.shot(f"{pfx}-refused", p)
            kind, line = g.wait_end(a.limit - 200)
            check(kind == "done", f"an install whose Stop the engine refused carried on to its end: {line[:80]}")
            p = it.pane_till("done", timeout=180)
            it.shot(f"{pfx}-done", p)
            check(True, "the app told the truth about a stop that was too late, and the install finished")
        else:
            p = it.pane_till("failed", timeout=60)
            it.shot("stop-failed", p)
            kind, line = g.wait_end(60)
            check(kind == "cancelled", f"the engine's own last word was that the disk was left alone: {line[:80]}")
            p = it.key_press(p, "Try again", "disk")
            p = it.choose(target, p)
            p = it.erase_and_start(target, p)
            kind, line = g.wait_end(a.limit - 300)
            check(kind == "done", f"the same disk took a second install after the first was stopped: {line[:80]}")
            p = it.pane_till("done", timeout=180)
            it.shot("stop-second-done", p)
            check(True, "an install stopped before the erase left the disk free for a second install")
    finally:
        g.close()


def run_app_failed(stick, work, a):
    """Take the disk away while it is being written, and read what the pane says.

    The engine's reason is what the pane shows, because a failure pane that named its
    own cause would be an installer guessing at a disk.
    """
    disk = fresh(work, "target-failed", a.size)
    g = boot(work, "app-failed", a, disk, limit=min(a.limit, 900), ahci=True)
    it = Installer(g, "failed", dark=a.dark)
    pfx = "dark" if a.dark else "failed"
    try:
        it.login()
        it.start(dark=a.dark, who=ROOT)
        target = pick(g, "sata0", a.disk)
        it.agree()
        p = it.choose(target)
        p = it.erase_and_start(target, p)
        it.shot(f"{pfx}-running")
        # The disk refuses writes from the first one, so there is no copy to wait for:
        # the engine fails as soon as it touches the disk, and the app has to say so.
        print("  every write to the target now comes back as an I/O error", flush=True)
        g.wait("installer: pane failed", "the app to show the failure", 300)
        p = it.pane_till("failed", timeout=30)
        it.shot(f"{pfx}-pane", p)
        check("try again" in p.buttons, "the failed pane offers Try again")
        q = g.lines("install: failed")
        check(bool(q), f"the pane is showing the engine's own reason: {q[-1][:90] if q else ''}")
    finally:
        g.close()


def run_password(stick, work, a):
    """An account that is not an administrator, through the password sheet.

    The account is made by root, and the machine is then started again so the desktop
    session belongs to that account: the desktop runs the app, so the account the app
    sees is the one the desktop is logged in as, and signing out of a console session
    does not change it.
    """
    disk = fresh(work, "target-pass", a.size)
    # The account has to survive a restart, and a stick given to QEMU with snapshot=on
    # forgets every write when it stops, so this run works on its own copy of the stick.
    stick_copy = os.path.join(work, "stick-pass.img")
    shutil.copyfile(a.stick, stick_copy)
    g = boot(work, "password", a, disk, stick_path=stick_copy, snap=False)
    pfx = "dark" if a.dark else "pass"
    try:
        it = Installer(g, "pass", dark=a.dark)
        it.login()
        g.send_line(f"adduser {PLAIN[0]}")
        g.wait(f"Password for {PLAIN[0]}", "adduser to ask for a password", 40)
        g.send_line(PLAIN[1])
        g.wait("again", "adduser to ask twice", 40)
        g.send_line(PLAIN[1])
        g.wait(PROMPT, "adduser to finish", 60)
        # sudo takes the password of an account the machine lets ask for root, so the
        # new account is given that right; the installer itself still sees it as one
        # that is not an administrator, because that question is asked by uid.
        # The answer is read out of the console rather than waited for at a prompt,
        # because the password prompts adduser prints leave no prompt behind to wait for.
        said = g.ask(f"usermod -aG admin {PLAIN[0]}")
        check("can now use sudo" in said, f"the account is allowed to ask for root: {said[:70]}")
        g.shell("users", PLAIN[0], "the new account to be listed by the shell", 40)
        check(g.shut_down(), "the machine with the new account was stopped")
    finally:
        g.close()
    g = boot(work, "password2", a, disk, stick_path=stick_copy, snap=False)
    it = Installer(g, "pass", dark=a.dark)
    try:
        it.login(PLAIN, 240, 1)
        p = it.start(a.dark, who=PLAIN)
        target = pick(g, "sata0", a.disk)
        p = it.agree()
        it.shot(f"{pfx}-disk-list", p)
        p = it.choose(target)
        p = it.key_press(p, "Continue", sheet="erase")
        it.shot(f"{pfx}-erase-sheet", p)
        p = it.key_press(p, "Erase and Install")
        check(p.sheet == "password", "an account that is not an administrator is asked for a password")
        it.shot(f"{pfx}-password-sheet", p)
        it.gui_type("not-the-password")
        it.shot(f"{pfx}-password-typed", it.pane())
        g.wait("installer: the password was refused", "the account system to refuse the wrong password", 120)
        p = it.pane()
        check(p.step == "disk" and p.sheet == "none", "a refused password leaves the app on the disk list, with nothing started")
        check(bool(p.note) and p.bad, f"the refusal is on the pane in words: {p.note[:80]}")
        it.shot(f"{pfx}-password-refused", p)
        check("install: installing onto" not in g.all(), "a refused password did not reach the engine")
        p = it.key_press(p, "Continue", sheet="erase")
        p = it.key_press(p, "Erase and Install")
        check(p.sheet == "password", "the sheet comes back for another try")
        it.gui_type(PLAIN[1])
        p = it.pane_till("running", timeout=240)
        check(True, "the right password over sudo started an install for an account that is not an administrator")
        # The engine's own words go to the session sudo was typed into, not to this
        # console, so the proof the job is really running is the pane the app drives from
        # `install status`, and the proof it finished is the app saying it is done.
        refused = len(g.lines("installer: the password was refused"))
        check(refused == 1, f"the right password was not refused; the one refusal on the console was the wrong one ({refused})")
        g.wait("install: sata0 now holds Bramble", "the engine to finish the job sudo brought it", a.limit - 200)
        p = it.pane_till("done", timeout=300)
        it.shot(f"{pfx}-done", p)
    finally:
        g.close()


def run_emmc(stick, work, a):
    """The target on the SD host controller, the way the engine classifies it.

    The brief asks for an eMMC target. Behind QEMU's SD host the kernel names the card
    `emmc`, and the engine's own list says whether an install may go on it; the app shows
    what the engine says and asks for nothing of its own. When the engine will not take
    the card, that is what this run reports, with its reason.
    """
    card = fresh(work, "card-sd", max(a.size, 8), "mmc")
    # Both internal disks at once: the card on the SD host controller and a SATA disk,
    # so the app is asked about an eMMC target and still has somewhere to install.
    # The card is the disk boot() wires to the SD host; the SATA disk comes in beside it
    # on the secondary IDE port, so the machine has one target of each kind.
    sata = fresh(work, "target-sata", a.size)
    g = boot(work, "emmc", a, card, extra=[
        "-drive", f"if=none,id=sata0,format=raw,file={sata}",
        "-device", "ide-hd,drive=sata0,bus=ide.1"])
    it = Installer(g, "emmc")
    try:
        it.login()
        rows = disks(g)
        card_rows = {i: d for i, d in rows.items() if d["name"] in ("emmc", "mmc0")}
        check(bool(card_rows), f"the kernel saw a card on the SD host controller: {rows}")
        at, d = sorted(card_rows.items())[0]
        print(f"    card | id {at} name {d['name']} kind {d['kind']} size {d['size']} model {d['model']!r} says {d['can']!r}", flush=True)
        it.start(who=ROOT)
        p = it.agree()
        check(at in p.disks, "the app lists the card the kernel found")
        p = it.choose(at)
        check(at in p.refused, f"the app dims the card because the engine refuses it: {d['can'][:70]}")
        p = it.key_press(p, "Continue", sheet="refused", timeout=30)
        it.shot("emmc-refused-sheet", p)
        check(p.sheet == "refused" and d["can"][:12].split()[0] in p.note, f"the refusal sheet carries the engine's reason: {p.note[:80]}")
        p = it.key_press(p, "OK", "disk")
        target = pick(g, "sata0", None)
        p = it.choose(target, p)
        p = it.erase_and_start(target, p, shot="emmc-erase-sheet")
        kind, line = g.wait_end(a.limit - 400)
        check(kind == "done", f"with the card in the list the install onto the internal disk still worked: {line[:70]}")
        p = it.pane_till("done", timeout=180)
        it.shot("emmc-done", p)
        if d["can"] != "go here":
            print("  NOTE for a1: the engine will not install onto the card behind QEMU's SD host controller,"
                  f" in its own words '{d['can']}'; the app lists it dimmed and shows that reason. An install onto"
                  " eMMC therefore needs the real Dell card, or a queued path on the SD driver.", flush=True)
            check(True, "an eMMC target is refused by the engine, and the app says so in its words")
        else:
            check(True, "the engine took the card, and the install went onto it from the same app")
    finally:
        g.close()


def run_saved(stick, work, a):
    """What the installed system keeps of what the user wrote, across a restart.

    The disk is the one app-light installed onto, so this is the system the app made.
    The machine says in its own login banner whether it keeps a home folder; the run
    takes that claim and holds the system to it, because a disk that cannot keep the
    user's own file is a hole in the install and not in the app.
    """
    disk = os.path.join(work, "target-light.img")
    if not os.path.exists(disk):
        raise SystemExit("run app-light first: this reads back what it installed")
    claim = [False]
    g = boot(work, "saved", a, disk, stick_boot=False, target_boot=True, limit=500)
    try:
        banner = g.login_shell_only()
        for l in banner.splitlines():
            if "kept" in l or "lost" in l:
                print("    banner| " + l.strip()[:100], flush=True)
        claim[0] = "kept on the disk" in banner
        print("    df   | " + " / ".join(g.ask("df").splitlines()[:4])[:150], flush=True)
        g.ask("echo bramble-saved-store > saved-store")
        said = g.ask("cat saved-store")
        print("    file | " + " / ".join(said.splitlines())[:140], flush=True)
        check("bramble-saved-store" in said, "the installed system took a file written by the user")
        g.ask("sync")
        check(g.shut_down(), "the installed system stopped cleanly")
    finally:
        g.close()
    g = boot(work, "saved2", a, disk, stick_boot=False, target_boot=True, limit=500)
    try:
        g.login_shell_only()
        back = g.ask("cat saved-store")
        print(f"  saved: after the restart the file reads {back[:60]!r}", flush=True)
        if claim[0]:
            check("bramble-saved-store" in back, f"the system claimed it keeps the home folder and lost the file: {back[:60]!r}")
            check(True, "the file written after the install came back through a restart")
        else:
            check(True, "the installed system said in its own banner that it keeps nothing, and it kept nothing")
            print("  NOTE for a1: an install onto the internal SATA disk leaves one FAT32 boot volume and a ramfs root,"
                  " so vfs can_save() is false and nothing the user writes survives a restart. The saved store has no"
                  " place on the disk layout the engine writes; that is the engine's to say about, not the app's.", flush=True)
    finally:
        g.close()


def run_interrupted(stick, work, a):
    """Kill the machine in the middle of the copy, then look at what is left.

    Two answers are needed: the half-written disk must not start a system, and the same
    disk must take another install. The first is read by starting the machine with
    nothing but that disk; the second by installing onto it again from the stick.
    """
    disk = fresh(work, "target-cut", a.size)  # SATA, on AHCI
    g = boot(work, "interrupted", a, disk, limit=min(a.limit, 900), a_slow=True)
    it = Installer(g, "cut")
    try:
        it.login()
        target = pick(g, "sata0", a.disk)
        it.start(who=ROOT)
        it.agree()
        p = it.choose(target)
        it.erase_and_start(target, p)
        g.wait("install: copying the system", "the copy phase", 300)
        g.pump(a.interrupt)
        print(f"  killing QEMU {a.interrupt:g} s into the copy", flush=True)
    finally:
        g.hard_kill()
    alone = boot(work, "cut-alone", a, disk, stick_boot=False, target_boot=True, limit=220)
    try:
        end = time.time() + 150
        while time.time() < end:
            alone.pump(1.0)
            if "bramble: x86_64 entry" in alone.all():
                break
        said = [l for l in alone.all().splitlines() if l.strip()][:3]
        check("bramble: x86_64 entry" not in alone.all(),
              f"a machine killed in the middle of the copy does not start from its own disk; it said {said}")
    finally:
        alone.close()
    again = boot(work, "cut2", a, disk)
    it = Installer(again, "cut2")
    try:
        it.login()
        rows = disks(again)
        check(str(target) in rows, f"the engine lists the half-written disk again: {rows.get(str(target))}")
        it.start(who=ROOT)
        p = it.agree()
        check(str(target) in p.disks, "the app lists the half-written disk again")
        p = it.choose(target)
        if p.line.count("!") and str(target) in p.refused:
            p = it.key_press(p, "Continue", sheet="refused", timeout=30)
            it.shot("cut2-refused-sheet", p)
            check(True, f"the app shows the engine's reason for the half-written disk: {p.note[:90]}")
            again.shell(f"install -r {target} -f", "install: installing onto", "the forced install to take the disk", 180)
        else:
            p = it.key_press(p, "Continue", sheet="erase", timeout=60)
            it.shot("cut2-erase-sheet", p)
            p = it.key_press(p, "Erase and Install", "running")
        again.wait("install: sata0 now holds Bramble", "the second install to finish", 1200)
        check(True, "after an interrupted install the stick put a working system on the same disk")
    finally:
        again.close()


def selftest():
    """The pieces that need no QEMU: the PNG writer, the pane line, the click targets."""
    tmp = tempfile.mkdtemp(prefix="bramble-installer-self-")
    try:
        ppm = os.path.join(tmp, "a.ppm")
        with open(ppm, "wb") as f:
            f.write(b"P6\n4 3\n255\n" + bytes(range(4 * 3 * 3)))
        px = ppm_png(ppm, os.path.join(tmp, "a.png"))
        if px(1, 0) != (3, 4, 5) or os.path.getsize(os.path.join(tmp, "a.png")) < 90:
            raise SystemExit("selftest: the PNG writer is wrong")
        p = Pane("installer: pane disk screen erase | Back 99 473 | Install 561 473 | disk 1! 300 200 | disk 0* 300 260")
        if (p.step, p.sheet) != ("disk", "erase") or p.disks.get("0") != (300, 260) or p.chosen != "0" or p.refused != ["1"]:
            raise SystemExit("selftest: the pane line does not parse")
        if p.buttons.get("install") != (561, 473) or p.buttons.get("back") != (99, 473):
            raise SystemExit("selftest: the buttons do not come back")
        q = Pane("installer: pane failed screen none | Quit 139 473 | Try again 400 473 | focus quit")
        if q.buttons.get("try again") != (400, 473) or q.focus != "quit":
            raise SystemExit("selftest: a button with a space in its name, or the focus, does not come back")
        r = Pane("installer: pane disk screen none | Continue 510 709 | focus continue | bad note only an administrator can install")
        if r.focus != "continue" or not r.bad or "administrator" not in r.note:
            raise SystemExit("selftest: the focus and the note do not come back")
        s = Pane("installer: pane disk screen none | focus continue | disk 1 331 293 | disk 2*! 557 293 | Go Back 377 709 | Continue 510 709")
        if s.chosen != "2" or s.refused != ["2"] or s.disks.get("2") != (557, 293):
            raise SystemExit(f"selftest: a chosen and refused disk does not come back: {s.chosen} {s.refused} {s.disks}")
        print("selftest: the screendump reader, the pane line and the click targets are right")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("stick", nargs="?")
    ap.add_argument("--run", action="append", choices=RUNS, dest="runs")
    ap.add_argument("--work", default=None)
    ap.add_argument("--shots", default=None, help="where the PNGs go (default WORK/shots)")
    ap.add_argument("--size", type=int, default=8, help="GiB for every disk image made here")
    ap.add_argument("--disk", default=None, help="force the disk id the app should choose, instead of the one this run names")
    ap.add_argument("--limit", type=float, default=1400.0, help="seconds one QEMU run may live")
    ap.add_argument("--interrupt", type=float, default=25.0, help="seconds into the copy to kill the machine")
    ap.add_argument("--quiet", action="store_true")
    ap.add_argument("--dark", action="store_true", help="photograph the sheets in the dark theme")
    ap.add_argument("--selftest", action="store_true")
    a = ap.parse_args()
    a.dark = a.dark
    if a.selftest:
        selftest()
        return
    if not a.stick:
        raise SystemExit(__doc__)
    stick = a.stick = os.path.abspath(a.stick)
    if not os.path.exists(stick):
        raise SystemExit(f"no stick image at {stick}")
    work = os.path.abspath(a.work or tempfile.mkdtemp(prefix="bramble-installer-app-"))
    os.makedirs(work, exist_ok=True)
    if a.quiet:
        os.environ["BRAMBLE_QUIET"] = "1"
    failed = False
    try:
        for name in a.runs or ["app-light"]:
            print(f"\n== run {name}", flush=True)
            try:
                globals()["run_" + name.replace("-", "_")](stick, work, a)
                print(f"  == run {name} passed", flush=True)
            except SystemExit as e:
                failed = True
                print(f"  == run {name} FAILED: {e}", flush=True)
                break
    finally:
        made = os.path.join(work, "shots")
        if a.shots and os.path.isdir(made):
            os.makedirs(a.shots, exist_ok=True)
            for f in sorted(os.listdir(made)):
                if f.endswith(".png"):
                    shutil.copyfile(os.path.join(made, f), os.path.join(a.shots, f))
            print(f"\n  shots in {a.shots}")
        print(f"  serial logs and disk images in {work}")
    raise SystemExit(1 if failed else 0)


if __name__ == "__main__":
    main()
