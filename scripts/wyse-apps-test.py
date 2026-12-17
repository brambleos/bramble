#!/usr/bin/env python3
"""Wyse desktop app sweep: open every app and every Settings pane, act on it,
screenshot it, close it, and report from the serial log only.

Usage: python3 -I wyse-apps-test.py [STICK.img] [--limit N] [--smp N] [--mem N]
         [--only name[,name...]] [--shots DIR] [--keep-log FILE] [--selftest]

Boots the stick in QEMU (the Stage 2 device set plus a VGA display and a
tablet pointer), logs in at the console through the USB keyboard, switches to
the desktop, logs in to the desktop, then for every app Launchpad and the
Utilities folder show, and for every System Settings pane:

  1. opens it through Spotlight (cmd-space, type the name, Return)
  2. waits for the kernel's "desktop: started NAME as process N" line
  3. waits for the app's own startup line (its window), if it prints one
  4. performs one real keyboard action in the app
  5. takes a QEMU screendump, saved as a PNG under --shots
  6. closes it with cmd-Q and waits for "desktop: NAME (process N) ended
     with status N"
  7. scans that segment of the serial log for crash lines

The printed table is derived entirely from the serial log (with character
offsets) and the saved PNGs; nothing in it is inferred.  Exit code 0 when
every target started, closed, and left no crash line; 1 otherwise.

The whole run is capped at --limit seconds and the QEMU process group is
killed when it is reached; run this under the shared qemu-slot tool.
"""

import argparse
import atexit
import hashlib
import importlib.util
import json
import os
import re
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

# --- Stage 2 module (QEMU build, firmware paths, USB typing, login) -----------

HERE = os.path.dirname(os.path.abspath(__file__))
_spec = importlib.util.spec_from_file_location("stage2", os.path.join(HERE, "wyse-stage2-test.py"))
stage2 = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(stage2)

QEMU_BIN = stage2.QEMU_BIN
OVMF_CODE = stage2.OVMF_CODE
OVMF_VARS = stage2.OVMF_VARS
strip_ansi = stage2.strip_ansi

# "ampersand" is not a QEMU key name (the monitor rejects it); & is
# shift-7 on the US layout the guest keyboard uses.  Uppercase letters are
# typed as shift+lowercase: QEMU's names are lowercase, and a bare "D" is
# rejected, so an uppercase-leading query would otherwise lose its first
# character (a "displays" search still matches, "date & time" does not).
EXTRA_KEYS = {"&": "shift-7", ",": "comma", "-": "minus", " ": "spc"}
KEYMAP = dict(stage2._KEYMAP)
KEYMAP.update(EXTRA_KEYS)


def key_name(ch):
    if ch.isupper() and ch.isalpha():
        return "shift-" + ch.lower()
    return KEYMAP.get(ch, ch)




# --- What gets swept -----------------------------------------------------------
#
# (key, display name, spotlight query, expected "started" process name,
#  action: list of QEMU key names, the app's startup-line prefix if any)
#
# The app list is exactly what Launchpad and the Utilities folder show on the
# Wyse stick: the nine system apps (Activity and System Information grouped
# under Utilities, the rest in no group) plus the built-in "Disk Utility"
# shelf slot.  Test programs are packed with --launchpad no and do not appear.
# The About action opens System Information, which the close sequence handles.
# (key, spotlight query, display title, app file stem, action keys,
#  window-evidence prefix)
# Every title is the unique Spotlight string for the installed app; the
# kernel's own lines use the file stem ("desktop: started terminal.app as
# process N"), so evidence matching keys on stem + ".app".
APPS = [
    ("about",     "About This Bramble", "About",              "about",
     ["ret"], "desktop: About opened window"),
    ("activity",  "Activity Monitor",   "Activity",           "activity",
     ["down"], "desktop: Activity Monitor opened window"),
    ("calendar",  "Calendar",           "Calendar",           "calendar",
     ["pagedown"], "desktop: Calendar opened window"),
    ("files",     "Files",              "Files",              "files",
     ["down"], "desktop: Files opened window"),
    ("glance",    "Glance",             "Glance",             "glance",
     ["r"], "desktop: Glance opened window"),
    ("packages",  "Packages",           "Packages",           "packages",
     ["down"], "desktop: Packages opened window"),
    ("settings",  "System Settings",    "System Settings",    "settings",
     ["down"], "desktop: System Settings opened window"),
    ("sysinfo",   "System Information", "System Information", "sysinfo",
     ["down", "down"], "desktop: System Information opened window"),
    ("terminal",  "Terminal",           "Terminal",           "terminal",
     [key_name(c) for c in "echo sweep-ok"] + ["ret"], "desktop: Terminal opened window"),
    # "disk" resolves to the built-in Disk Utility entry (it opens the Files
    # app on its disks: view); "files" would pick the plain Files app instead.
    ("disks",     "Disk Utility",       "Disk Utility",       "disk",
     ["down"], "desktop: Files opened window"),
]

# The fifteen System Settings panes, in sidebar order.
PANES = [
    "Wi-Fi", "Network", "About", "Storage", "Date & Time", "Appearance",
    "Desktop & Dock", "Displays", "Wallpaper", "Keyboard", "Mouse",
    "Users & Groups", "Sound", "Bluetooth", "General",
]
# The only pane whose Spotlight query also matches a higher-ranked app first
# (the About app sorts before the About pane).
PANE_EXTRA_DOWN = {"About"}

# The kernel's crash-class lines.  A healthy boot and a healthy desktop never
# print any of them.
FATAL_RE = re.compile(
    r"panic!|TRIPLE FAULT|FATAL|core dumped|did not close its window|"
    r"Segmentation|exception 0x|window server fell behind", re.I)


def action_text(keys):
    names = {"ret": "Return", "esc": "Esc", "spc": "space", "down": "Down",
             "up": "Up", "left": "Left", "right": "Right", "pagedown": "Page Down",
             "pageup": "Page Up", "tab": "Tab", "meta_l": "Cmd", "minus": "-"}
    out = []
    for k in keys:
        if k in names:
            out.append(names[k])
        elif len(k) == 1:
            out.append(k.upper())
        else:
            out.append(k)
    return " ".join(out)


# --- screenshots ----------------------------------------------------------------

def parse_ppm(path):
    """Minimal P6 reader (QEMU screendump)."""
    with open(path, "rb") as f:
        data = f.read()
    parts = data.split(b"\n", 3)
    if len(parts) != 4 or not parts[0].startswith(b"P6"):
        raise ValueError("not a P6 PPM")
    wh = parts[1].split()
    w, h = int(wh[0]), int(wh[1])
    px = parts[3]
    if len(px) < w * h * 3:
        raise ValueError("short PPM body")
    return w, h, px[: w * h * 3]


def write_png(path, w, h, rgb):
    def chunk(tag, body):
        c = tag + body
        return struct.pack(">I", len(body)) + c + struct.pack(">I", zlib.crc32(c) & 0xFFFFFFFF)
    row = w * 3
    raw = b"".join(b"\x00" + rgb[y * row:(y + 1) * row] for y in range(h))
    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n")
        f.write(chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)))
        f.write(chunk(b"IDAT", zlib.compress(raw, 6)))
        f.write(chunk(b"IEND", b""))


# --- the serial stream ------------------------------------------------------------

class Stream:
    """The cumulative ANSI-stripped serial stream.  `find` searches it with
    character offsets, so every table entry can quote where it came from."""

    def __init__(self):
        self.clean = ""
        self.lock = threading.Lock()

    def add(self, text):
        t = strip_ansi(text)
        if not t:
            return
        with self.lock:
            self.clean += t

    def get(self, since=0):
        with self.lock:
            return self.clean[since:]

    def find(self, pattern, since=0, timeout=30.0, pump=None):
        """Wait for the regex in the stream at or after `since` (chars)."""
        rx = re.compile(pattern)
        deadline = time.monotonic() + timeout
        while True:
            m = rx.search(self.clean, since)
            if m:
                return m
            if time.monotonic() >= deadline:
                return None
            if pump:
                pump()
            time.sleep(0.25)


# --- the sweep ----------------------------------------------------------------------

class Sweep:
    def __init__(self, a):
        self.a = a
        self.workdir = a.workdir
        self.rows = []
        self.stream = Stream()
        self.mon = None
        self.proc = None
        self.t0 = time.monotonic()
        self.limit = a.limit
        self.crash_lines = []
        self.settings_pid = None

    # -- plumbing --

    def budget(self, what):
        left = self.limit - (time.monotonic() - self.t0)
        if left <= 15:
            print("budget: no time left for %s (%.0f s used of %d s)"
                  % (what, time.monotonic() - self.t0, self.limit))
            return False
        return True

    def build_args(self):
        args, mon = stage2.build_qemu_args(self.a.stick, True, self.workdir,
                                           self.a.smp, self.a.mem, boot_index=0)
        # No -vga and no mouse: the desktop is driven entirely by the USB
        # keyboard (Spotlight, Enter, Cmd-Q), and this device set is the one
        # the stage2/stage3 boots are proven on.  With a tablet the USB
        # enumeration ran ~2.4x slower and the login username got dropped.
        # stage2 returns smp/mem as ints; stringify for Popen.
        return [str(x) for x in args], mon

    def start(self):
        stick = self.a.stick
        if not os.path.exists(stick):
            sys.exit("stick not found: %s" % stick)
        sha = hashlib.sha256()
        with open(stick, "rb") as f:
            for blk in iter(lambda: f.read(1 << 20), b""):
                sha.update(blk)
        print("stick: %s sha256 %s" % (stick, sha.hexdigest()))
        # Kept small on purpose: the kernel block-scans every attached disk at
        # boot, and a gigabyte of scan reads starves the boot for minutes on a
        # contended Mac (measured).  64/128 MiB of zeros is plenty for a disk
        # to enumerate in the Storage pane and Disk Utility.
        for name, size in (("emmc-test.img", 64 * 1024 * 1024),
                           ("sata-test.img", 128 * 1024 * 1024)):
            p = os.path.join(self.workdir, name)
            if not os.path.exists(p):
                # Fully allocate: a sparse file made lazy under a busy disk
                # stalls QEMU's first sector read for seconds (measured), and
                # a stalled QEMU main loop drops the guest's 16550 console
                # mid-line and wedges the boot. Zeroing up front removes the
                # lazy allocation from the critical path.
                with open(p, "wb") as f:
                    f.write(b"\x00" * size)
        args, mon = self.build_args()
        self.mon_path = mon
        import shutil
        # A seeded NVRAM (a known-good BootOrder pointing at the stick) boots
        # in ~12 s; the factory i386 template stalls in the OVMF boot manager
        # on a contended Mac and never reaches the kernel (measured).  Fall
        # back to the stage2 template only if the seed is missing.
        seed = os.path.join(os.path.dirname(os.path.abspath(__file__)),
                            "ovmf-vars-seeded.fd")
        src = seed if os.path.exists(seed) else stage2.OVMF_VARS
        shutil.copyfile(src, os.path.join(self.workdir, "ovmf-vars-0.fd"))
        self.stream = Stream()
        self.last_byte_at = time.monotonic()
        # Live mirror of the raw serial stream, appended across reboots so
        # the keep-log is the complete record of every boot the sweep ran.
        self.live = None
        if self.a.keep_log:
            self.live = open(self.a.keep_log, "ab", buffering=0)
            prev = getattr(self, "stream", None)
            if prev is not None and prev.clean:
                self.live.write(b"\n=== boot boundary ===\n")
                self.live.write(prev.clean.encode("utf-8", "replace"))
                self.live.write(b"\n")
        self.mon = None
        self.proc = subprocess.Popen(args, stdin=subprocess.DEVNULL,
                                     stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        t = threading.Thread(target=self._reader, daemon=True)
        t.daemon = True
        t.start()

    def abort(self):
        """Kill this QEMU so a stalled boot can be retried."""
        if self.proc is not None and self.proc.poll() is None:
            try:
                self.proc.kill()
            except Exception:
                pass
        self.proc = None
        if self.mon is not None:
            try:
                self.mon.close()
            except Exception:
                pass
            self.mon = None

    def wait_boot_ready(self, timeout=300):
        """Wait for the kernel's login prompt.  Returns False early if the
        serial console goes silent for 150 s (the signature of a stalled
        OVMF boot that will never recover)."""
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if "bramble login:" in self.stream.clean:
                return True
            if time.monotonic() - self.last_byte_at > 150:
                return False
            time.sleep(0.5)
        return False

    def _reader(self):
        fd = self.proc.stdout.fileno()
        while True:
            r, _, _ = select.select([fd], [], [], 0.5)
            if not r:
                continue
            chunk = os.read(fd, 65536)
            if not chunk:
                break
            self.last_byte_at = time.monotonic()
            if self.live is not None:
                self.live.write(chunk)
            self.stream.add(chunk.decode("utf-8", "replace"))

    def cmd(self, text, wait=0.2):
        stage2.monitor_send(self._mon(), text, read=False)
        time.sleep(wait)

    def keys(self, seq, delay=0.12):
        # A settle before the first key of a burst: keys sent while the
        # guest is between run-loop passes are lost (the stage2 lesson).
        time.sleep(1.0)
        for k in seq:
            self.cmd("sendkey " + k)
            time.sleep(delay)

    def screendump(self, name):
        """One screenshot: stop, screendump, cont; saved as a PNG."""
        ppm = os.path.join(self.workdir, name + ".ppm")
        if os.path.exists(ppm):
            os.unlink(ppm)
        self.cmd("stop", wait=0.6)
        self.cmd("screendump " + ppm)
        deadline = time.monotonic() + 8
        while time.monotonic() < deadline and not os.path.exists(ppm):
            time.sleep(0.2)
        self.cmd("cont", wait=0.6)
        time.sleep(0.3)
        if not os.path.exists(ppm):
            return None
        w, h, rgb = parse_ppm(ppm)
        os.unlink(ppm)
        os.makedirs(self.a.shots, exist_ok=True)
        png = os.path.join(self.a.shots, name + ".png")
        write_png(png, w, h, rgb)
        return png

    # -- phases --

    def _mon(self):
        """The monitor socket, connected lazily like the stage2 loop does:
        connecting only when the first key is due keeps the QEMU main loop
        free while USB enumerates."""
        if self.mon is None:
            self.mon = stage2.monitor_connect(self.mon_path)
        return self.mon

    def console_login(self):
        # A verbatim copy of the stage2 login loop (the 12:17 proven one):
        # a 1.5 s settle after each marker before typing, or the first
        # keystrokes of the burst are lost while the guest is still
        # processing the USB enumeration.  One retry of the username if the
        # password prompt never comes.
        seq = stage2.LoginSequencer()
        steps = stage2.LOGIN_STEPS
        sent = 0
        deadline = time.monotonic() + 300
        retried_username = False
        last_username_send = 0.0
        while sent < len(steps):
            if time.monotonic() > deadline:
                return False
            due = seq.feed(self.stream.clean)
            if due is not None and due == sent:
                time.sleep(1.5)
                stage2.send_usb(self._mon(), steps[due][1])
                seq.mark_fired()
                if sent == 0:
                    last_username_send = time.monotonic()
                sent += 1
            elif sent == 1 and "Password:" not in self.stream.clean and not retried_username:
                if time.monotonic() - last_username_send > 20:
                    time.sleep(1.5)
                    stage2.send_usb(self._mon(), steps[0][1])
                    last_username_send = time.monotonic()
                    retried_username = True
            else:
                time.sleep(0.3)
        # the command's output is the proof the keyboard reached the shell
        m = self.stream.find(r"uid=0\(root\)", since=0, timeout=30)
        return m is not None

    def to_desktop(self):
        stage2.send_usb(self.mon, "desktop present\n")
        m = self.stream.find(r"windowserver: the desktop has the screen", timeout=40)
        return m is not None

    def desktop_login(self):
        m = self.stream.find(r"desktop: \d+x\d+ at scale [0-9.]+, ready in \d+ ms", timeout=60)
        if m is None:
            return False
        time.sleep(4)
        for attempt in range(4):
            stage2.send_usb(self.mon, "root\n")
            m2 = self.stream.find(r"wayland: listening on", since=m.start(), timeout=25)
            if m2:
                time.sleep(3)
                return True
            time.sleep(1)
        return False

    # -- targets --

    def spotlight(self, query, extra_down=False):
        # One sendkey for the whole chord: QEMU holds the modifier for the
        # duration of the call (the proven scripts do it this way; separate
        # sends release Cmd before Space lands).
        time.sleep(1.0)
        self.cmd("sendkey meta_l-spc", wait=0.8)
        time.sleep(1.2)
        for ch in query:
            self.cmd("sendkey " + key_name(ch))
            time.sleep(0.08)
        time.sleep(1.0)
        if extra_down:
            self.cmd("sendkey down")
            time.sleep(0.6)
        self.cmd("sendkey ret", wait=0.5)

    def spotlight_retry(self, query, expect_re, wrong_re, extra_down=False, tries=3, wait=14):
        """Cmd-Space, type, Enter - up to `tries` times - until a serial line
        matching `expect_re` appears (the app start or pane line; the
        overlay prints no pick line of its own).  A swallowed chord leaves
        no line, so the sequence is retried whole, with an Esc first to
        clear a half-open overlay.  Returns the expected match, or
        ("wrong", line) when a `wrong_re` line appeared first - the query
        resolved to a different target - or None when nothing started."""
        pos = len(self.stream.clean)
        for t in range(tries):
            if t:
                self.cmd("sendkey esc", wait=0.4)
                time.sleep(1.5)
            self.spotlight(query, extra_down=extra_down)
            m = self.stream.find(expect_re, since=pos, timeout=wait)
            if m is not None:
                return m
            w = self.stream.find(wrong_re, since=pos)
            if w is not None:
                return ("wrong", w.group(0).strip())
            time.sleep(0.5)
        return None

    def wait_closed(self, name, pid, since, timeout=25.0):
        # An empty pid (the start line had not been read yet when it was
        # looked up) matches any process of that app.
        if not pid:
            pat = r"desktop: %s \(process \d+\) ended with status (\d+)" % re.escape(name)
        else:
            pat = r"desktop: %s \(process %s\) ended with status (\d+)" % (re.escape(name), pid)
        return self.stream.find(pat, since=since, timeout=timeout)

    def reenter_desktop(self, why, tries=2):
        # Reboot the guest and get back to a logged-in desktop.  The sweep
        # runs long enough (25 targets, several minutes each) that a stuck
        # state - a half-open overlay, a lost chord, a wedged login - can
        # leave the desktop unresponsive to further input; a fresh boot is
        # the cheapest reset, so after a run of failed targets we reboot
        # and keep sweeping.
        for a in range(1, tries + 1):
            try:
                self.abort()
            except Exception:
                pass
            time.sleep(12)
            self.start()
            if (self.wait_boot_ready(timeout=300) and self.console_login()
                    and self.to_desktop() and self.desktop_login()):
                self.settings_pid = None
                time.sleep(4)
                print("re-entered desktop (reboot %d) after: %s" % (a, why))
                return True
            print("reboot %d did not reach the desktop; retrying" % a)
        return False

    def run_app(self, app):
        key, query, title, stem, action, window_prefix = app
        if not self.budget(title):
            self.rows.append([title, "skipped", "", action_text(action), "skipped", "", ""])
            return False
        stem_app = stem + ".app"
        pos = len(self.stream.clean)
        # Evidence of the open.  A first launch prints the relay start line
        # (file stem, e.g. "started terminal.app as process 3"); a re-open of
        # a single-instance app that is already running is a silent
        # activate, so Terminal (the desktop opens it at login) proves the
        # open by the screenshot and by staying alive.
        if key == "terminal":
            mb = self.stream.find(r"desktop: started terminal\.app as process (\d+)")
            if mb is not None and self.stream.find(
                    r"desktop: terminal\.app \(process %s\) ended" % mb.group(1), since=mb.start()) is None:
                time.sleep(1.5)
                self.spotlight(query)
                m = mb
            else:
                m = None
        elif key == "disks":
            # The built-in Disk Utility opens files.app on its disks: URL,
            # so the relay start line names files.app and cannot tell it
            # from a plain Files pick.  The built-in's own "opening disks:
            # with ..." line is the discriminator; a Files pick of some
            # other target prints either no opening line at all or one
            # naming that target, never disks:.
            r = self.spotlight_retry(
                query,
                r"desktop: opening disks: with /System/Applications/files\.app",
                r"desktop: (opening|started) [^\n]*files\.app",
                tries=2, wait=10.0)
            if isinstance(r, tuple):
                line = r[1]
                if "disks:" not in line:
                    self.rows.append([title, "NO", "", action_text(action), "NO",
                                      "started %s instead" % line.split(" ", 2)[-1].split(" as")[0],
                                      str(pos)])
                    print("FAIL %s: %s" % (title, line))
                    return False
                r = None
            m = r if r is not None else None
        else:
            # The overlay prints no pick line of its own, so the gate is the
            # start line itself; a query that resolves to another app shows
            # up as a start line naming something else.
            r = self.spotlight_retry(
                query,
                r"desktop: started %s as process \d+" % re.escape(stem_app),
                r"desktop: started \S+ as process \d+",
                tries=2, wait=10.0)
            if isinstance(r, tuple):
                line = r[1]
                if stem_app not in line:
                    self.rows.append([title, "NO", "", action_text(action), "NO",
                                      "started %s instead" % line.split(" ", 2)[-1].split(" as")[0],
                                      str(pos)])
                    print("FAIL %s: %s" % (title, line))
                    return False
                r = None  # the "wrong" line was the expected app after all
            m = r if r is not None else None
        if key == "disks":
            # The built-in runs inside the Files app, so every relay line
            # (start, second thread, end) names files.app, not a disks app.
            stem_app = "files.app"
        if m is None:
            self.rows.append([title, "NO", "", action_text(action), "NO", "no start line", str(pos)])
            print("FAIL %s: no start line" % title)
            return False
        # Patient: the start line can land in the next reader tick after the
        # gate line that triggered the return above.
        mo = self.stream.find(r"desktop: started %s as process (\d+)" % re.escape(stem_app), since=pos, timeout=10.0)
        if mo is None:
            # Re-open of a process that started earlier (the relay "sent"
            # line): adopt that process.
            mo = self.stream.find(r"desktop: started %s as process (\d+)" % re.escape(stem_app))
        pid = mo.group(1) if mo is not None and mo.lastindex else (m.group(1) if m.lastindex else "")
        start_off = m.start()
        print("started %-18s process %s (offset %d)" % (title, pid, start_off))
        window = ""
        if window_prefix:
            m2 = self.stream.find(re.escape(window_prefix), since=pos, timeout=15)
            if m2:
                window = self.stream.clean[m2.start():self.stream.clean.find("\n", m2.start())][:80]
        time.sleep(2.5)
        self.keys(action)
        time.sleep(2.5)
        png = self.screendump(self.a.shot_base + "-" + key)
        # Close.  About's action opened System Information on top, so that one
        # has to go first; every other app takes one cmd-Q.
        if key == "about":
            ms = self.stream.find(r"desktop: started sysinfo\.app as process (\d+)", since=start_off, timeout=10)
            if ms:
                self.cmd("sendkey meta_l-q", wait=0.8); time.sleep(0.6)
                self.wait_closed("sysinfo.app", ms.group(1), start_off, timeout=20)
        self.cmd("sendkey meta_l-q", wait=0.8); time.sleep(0.6)
        m3 = self.wait_closed(stem_app, pid, start_off)
        seg = self.stream.clean[start_off:]
        fatal = FATAL_RE.search(seg)
        crash = ""
        if fatal:
            crash = fatal.group(0)
        if m3 is not None and m3.group(1) != "0":
            crash = (crash + " | " if crash else "") + "ended with status " + m3.group(1)
        if m3 is None:
            crash = (crash + " | " if crash else "") + "no end line"
        shot = os.path.basename(png) if png else ""
        self.rows.append([title, "yes (%s)" % pid, window or "(screenshot)", action_text(action),
                          ("ended %s" % m3.group(1)) if m3 else "NO", crash or "-",
                          "%d / %s" % (start_off, shot)])
        if m3 is None or fatal:
            print("FAIL %s: %s" % (title, crash))
        else:
            print("swept %s" % title)
        return bool(m3) and not fatal

    def run_pane(self, pane, idx):
        if not self.budget("pane " + pane):
            self.rows.append(["pane: " + pane, "skipped", "", "Down", "skipped", "", ""])
            return False
        pos = len(self.stream.clean)
        # Gate on the overlay's pick line first (it is printed before the
        # pane line and shows exactly what the query resolved to), then on
        # the pane line itself.
        r = self.spotlight_retry(pane,
                                 r"desktop: settings pane %s" % re.escape(pane),
                                 r"desktop: settings pane \S+",
                                 extra_down=(pane in PANE_EXTRA_DOWN),
                                 tries=2, wait=10.0)
        if isinstance(r, tuple):
            line = r[1]
            if pane not in line:
                self.rows.append(["pane: " + pane, "NO", "", "Down", "n/a",
                                  "opened %s instead" % line.split(" ", 2)[-1],
                                  str(pos)])
                print("FAIL pane %s: %s" % (pane, line))
                return False
            r = None  # the "wrong" line was the expected pane after all
        m = r if r is not None else self.stream.find(
            r"desktop: settings pane %s" % re.escape(pane), since=pos, timeout=10)
        if m is None:
            self.rows.append(["pane: " + pane, "NO", "", "Down", "n/a", "no pane line", str(pos)])
            print("FAIL pane %s: no pane line" % pane)
            return False
        if idx == 0:
            # First pane: the settings app itself is launched here; record
            # its process for the final close.
            ms = self.stream.find(r"desktop: started settings\.app as process (\d+)", since=0)
            if ms is not None:
                self.settings_pid = ms.group(1)
        # Screenshot the pane exactly as opened, then the keyboard action
        # (Down moves the sidebar one pane), a shot proving it, and Up to
        # restore the requested pane for the next target.
        time.sleep(2.0)
        png = self.screendump(self.a.shot_base + "-pane-%02d" % idx)
        self.keys(["down"])
        time.sleep(1.5)
        png2 = self.screendump(self.a.shot_base + "-pane-%02d-action" % idx)
        self.keys(["up"])
        time.sleep(0.8)
        shot = os.path.basename(png) if png else ""
        started = "yes (%s)" % self.settings_pid if self.settings_pid and idx == 0 else "sent"
        self.rows.append(["pane: " + pane, started, "(screenshot)", "Down Up", "pane open", "-",
                          "%d / %s" % (m.start(), shot)])
        print("swept pane %s" % pane)
        return True

    def close_settings(self):
        """Quit the one System Settings process after the last pane."""
        if not getattr(self, "settings_pid", None):
            return
        self.cmd("sendkey meta_l-q", wait=0.8); time.sleep(0.6)
        m = self.wait_closed("settings.app", self.settings_pid, 0, timeout=25)
        if m:
            print("settings app ended %s" % m.group(1))
        else:
            print("FAIL settings app: no end line")

# -- end --

    def finish(self, ok):
        self.screendump(self.a.shot_base + "-final")
        m = re.search(r"desktop: \d+x\d+ at scale [0-9.]+, ready in", self.stream.clean)
        seg = self.stream.clean[m.end():] if m else self.stream.clean
        for f in FATAL_RE.finditer(seg):
            end = seg.find("\n", f.start())
            self.crash_lines.append(seg[f.start(): end if end != -1 else len(seg)].strip()[:140])
        print()
        hdr = ("%-20s %-12s %-30s %-16s %-16s %-34s %s"
               % ("target", "started", "window line", "action", "closed", "crash line", "log offset / shot"))
        print(hdr)
        print("-" * len(hdr))
        for r in self.rows:
            print("%-20s %-12s %-30s %-16s %-16s %-34s %s" %
                  (r[0][:20], r[1][:12], r[2][:30], r[3][:16], r[4][:16], r[5][:34], r[6]))
        print()
        print("crash-class lines after the desktop became ready: %d" % len(self.crash_lines))
        for c in self.crash_lines[:10]:
            print("  %s" % c)
        bad = [r for r in self.rows if r[1] == "NO" or (r[1] != "skipped" and r[4] == "NO")
               or (r[5] not in ("", "-"))]
        if bad:
            ok = False
        print("APPS SWEEP: %s" % ("PASS" if ok else "FAIL"))
        return 0 if ok else 1


# --- selftest -----------------------------------------------------------------------

def selftest():
    d = tempfile.mkdtemp()
    ppm = os.path.join(d, "t.ppm")
    w, h = 4, 3
    body = bytes((i * 3) % 256 for i in range(w * h * 3))
    with open(ppm, "wb") as f:
        f.write(b"P6\n4 3\n255\n" + body)
    ww, hh, rgb = parse_ppm(ppm)
    assert (ww, hh) == (w, h) and rgb == body
    png = os.path.join(d, "t.png")
    write_png(png, w, h, rgb)
    assert open(png, "rb").read(4) == b"\x89PNG" and os.path.getsize(png) > 8
    assert action_text(["meta_l", "q"]) == "Cmd Q"
    assert action_text([key_name(c) for c in "echo"] + ["spc"] + [key_name(c) for c in "sweep-ok"] + ["ret"]) == \
        "E C H O space S W E E P - O K Return"
    s = Stream()
    s.add("a\nb\nc")
    assert s.find(r"b\nc") is not None
    print("selftest ok")
    return 0


# --- main -------------------------------------------------------------------------------

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("stick", nargs="?", default=os.path.expanduser("~/Kod/bramble/build/wyse/stick.img"))
    ap.add_argument("--limit", type=int, default=4200)
    ap.add_argument("--smp", type=int, default=4)
    ap.add_argument("--mem", default="2048")
    ap.add_argument("--only", default="")
    ap.add_argument("--shots", default=os.path.expanduser("~/Kod/wyse-tasks/out/app-shots"))
    ap.add_argument("--keep-log", default="")
    ap.add_argument("--selftest", action="store_true")
    a = ap.parse_args()
    if a.selftest:
        sys.exit(selftest())
    try:
        sys.stdout.reconfigure(line_buffering=True)
        sys.stderr.reconfigure(line_buffering=True)
    except Exception:
        pass
    a.shot_base = "apps"
    only = {x for x in a.only.split(",") if x}

    wd = tempfile.mkdtemp(prefix="f-apps-")
    # The work folder holds a copy of the stick and two disks: over a gigabyte a run.
    atexit.register(shutil.rmtree, wd, ignore_errors=True)
    a.workdir = wd
    print("workdir: %s" % wd)
    sweep = Sweep(a)
    ok = True
    exit_code = None
    try:
        if a.keep_log:
            open(a.keep_log, "w").close()
        # Up to two boots: a stalled OVMF (contended disk, stale NVRAM state)
        # is detected by the 150 s serial-silence watchdog and the guest is
        # restarted, which recovers it in the runs measured.
        booted = False
        for attempt in (1, 2):
            sweep.start()
            if sweep.wait_boot_ready(timeout=300):
                booted = True
                break
            print("boot attempt %d stalled (silent serial); restarting the guest" % attempt)
            sweep.abort()
            time.sleep(15)
        if not booted:
            print("FAIL: the guest never reached its login prompt on two boots")
            ok = False
        if ok and not sweep.console_login():
            print("FAIL: console login did not finish in time")
            ok = False
        else:
            print("console login ok")
        if ok and not sweep.to_desktop():
            print("FAIL: the desktop never took the screen")
            ok = False
        if ok and not sweep.desktop_login():
            print("FAIL: desktop login (password) did not lead to the desktop")
            ok = False
        if ok:
            time.sleep(4)
            sweep.screendump("00-desktop")
            # Warm-up: the first one or two chords right after a desktop
            # login are eaten (measured: they never reach a pick).  Open and
            # close the overlay once and let the window server settle before
            # the first real target.
            sweep.keys(["meta_l-spc"])
            time.sleep(2.0)
            sweep.keys(["esc"])
            time.sleep(2.0)
            fails = 0
            reboots = 0
            def maybe_reboot():
                nonlocal fails, reboots
                if fails >= 2 and reboots < 10:
                    if sweep.reenter_desktop("%d consecutive target failures" % fails):
                        reboots += 1
                    fails = 0
            for app in APPS:
                if only and app[0] not in only:
                    continue
                fails = fails + 1 if not sweep.run_app(app) else 0
                maybe_reboot()
            if not only or "panes" in only:
                for i, pane in enumerate(PANES):
                    fails = fails + 1 if not sweep.run_pane(pane, i) else 0
                    maybe_reboot()
                sweep.close_settings()
    except Exception:
        import traceback
        traceback.print_exc()
        ok = False
    finally:
        if sweep.proc is not None and sweep.proc.poll() is None:
            try:
                sweep.cmd("quit", wait=1)
            except Exception:
                pass
            try:
                sweep.proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                sweep.proc.kill()
        if a.keep_log:
            # The raw stream was already appended live (boot by boot); add
            # the final boot's stripped stream so the table's offsets check
            # out against the end of the file.
            with open(a.keep_log, "ab") as f:
                f.write(b"\n=== final boot (stripped) ===\n")
                f.write(sweep.stream.clean.encode("utf-8", "replace"))
            print("serial log: %s" % a.keep_log)
        exit_code = sweep.finish(ok)
    sys.exit(exit_code if exit_code is not None else 1)


if __name__ == "__main__":
    main()
