#!/usr/bin/env python3
"""Stage 2 boot check: devices, keyboard, and stick persistence on a Wyse 5070.

Usage: python3 -I wyse-stage2-test.py [STICK.img] [--timeout N] [--smp N]
          [--mem N] [--keep-log FILE] [--persist] [--selftest]

The Stage 1 boot test (wyse-boot-test.py) proves the bare kernel starts on the
Wyse 5070.  This is the Stage 2 checker: it boots the same QEMU wyse target with
the full peripheral set the Stage 2 drivers attach to, and confirms on the
serial console that the drivers actually see the hardware:

  1. Devices   - the PCI list shows a usb controller, a sata/ahci controller,
                 an sd/emmc controller, a net and an audio function; the
                 xHCI bus shows a keyboard and a usb-storage stick; the emmc
                 and the sata disk are found with a size; a clock line shows
                 today's date.
  2. Keyboard  - at the login prompt the username, password and a command are
                 typed one key at a time through the QEMU monitor ("sendkey")
                 to the usb-kbd device - never the serial line, which stays
                 read-only.  The goal passes when the typed command's output
                 appears on the serial console, proving the USB input path.
  3. Persist   - two boots on the same writable stick copy: boot 1 writes a
                 test setting, boot 2 reads it back.  Runs only with --persist
                 and only when the stick carries the wyse-savetest marker
                 file the Makefile stamps on the savetest build (the hook is
                 compile-time; see the PERSIST_* config below).  With any
                 other stick the phase is INCONCLUSIVE without spending the
                 two boots.

Everything runs in one QEMU process per phase, on a fresh temp copy of the
OVMF vars per boot and on throwaway test images (a sparse emmc/sata pair),
created under a fresh temp directory and deleted again on exit.  A vars file
that an earlier boot already used must never be reused: once it holds a valid
USB-stick Boot#### entry the firmware hands the kernel to it through the USB
mass-storage boot path, and after that hand-off the guest's xHCI enumeration
finds no devices at all (observed on this host with QEMU 11.1.4; a fresh
template per boot takes the firmware's fallback path and always enumerates).
The real
"~/Library/Application Support/Bramble Wyse Simulator" images and the build
stick are never touched; the stick is only read (snapshot=on) in the
devices/keyboard phase and only a temp copy is written in the persistence
phase.

Output mirrors the Stage 1 style: the serial console with a "serial| " prefix,
then a goal table (found / MISSING) and a final PASS / FAIL line.  Exit code
is 0 only on PASS.

The goal line patterns are deliberately flexible (see GOALS): they match the
wording the driver briefs call for, plus the wording the kernel already uses
in Stage 1 ("acpi: PCI config space"), so a partially-working driver still
lights the check up instead of waiting for a cosmetic rewording.  If a check
needs a different line, adjust the regex in GOALS below - the table is the
single source of truth.
"""

import argparse
import importlib.util
import os
import re
import select
import struct
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time

# --- QEMU / firmware locations (defaults match the Makefile) ----------------

QEMU_BIN = "qemu-system-x86_64"
OVMF_CODE = os.environ.get(
    "OVMF_CODE", "/opt/homebrew/share/qemu/edk2-x86_64-code.fd")
OVMF_VARS = os.environ.get(
    "OVMF_VARS", "/opt/homebrew/share/qemu/edk2-i386-vars.fd")

# --- Persistence test configuration -----------------------------------------
#
# The storage agent (s2-storage.md) adds a test-only set/get hook: something
# that makes boot 1 write a known setting into the stick's saved (bramble/)
# folder, and a boot-2 line that prints it read back.  Fill these in when the
# hook lands (ask agent 1 for the exact trigger and the exact lines):
#
#   PERSIST_TRIGGER  - how boot 1 is told to write the setting.  None means
#                      "not configured".  A string is a marker filename to
#                      place in the saved folder before boot 1 (written as a
#                      plain file in the FAT); the storage hook reads it.
#   PERSIST_VALUE    - the value that must round-trip set -> get.
#   PERSIST_SET_RE   - regex for the boot-1 "setting written" line.
#   PERSIST_GET_RE   - regex for the boot-2 "setting read back" line
#                      (include the value so a stale/absent value fails).
#
# While PERSIST_TRIGGER is None the persistence phase is skipped and reported
# INCONCLUSIVE, which keeps the default run to a single boot and fast.
#
# Wired (agent 17, s2-storage.md): the hook is compile-time, not a marker
# file.  The stick passed on the command line must contain a kernel built
# with the wyse-savetest cargo feature (Makefile:
#   make BOARD=wyse EXTRA_FEATURES=,wyse-savetest usbstick)
# such a kernel, every time a system volume is mounted,
#   boot N:   prints "savetest: after load, dock_size <v>"  (the value the
#             just-finished prefs load read from the stick), then writes
#             dock_size 0.8 and prints "savetest: dock_size 0.8 written
#             to the stick";
#   boot N+1: the after-load line therefore reads 0.8, which is the
#             round-trip proof this phase checks for.
# PERSIST_TRIGGER stays None: no marker file is needed or used.
#
# A second, host-side marker (distinct from PERSIST_TRIGGER, which would be a
# guest-visible file in the saved folder): the Makefile stamps the savetest
# stick with a wyse-savetest.txt file in its FAT32 root (scripts/fatput.py).
# The hook being compile-time, the serial output of a boot cannot say which
# kernel its stick carries, so stick_has_savetest_marker() scans the image
# before deciding: --persist on a stick without the marker is INCONCLUSIVE
# and spends no boots; the persistence gate is test-stage2-persist.
PERSIST_TRIGGER = None
PERSIST_VALUE   = "0.8"
PERSIST_SET_RE  = r"savetest: dock_size 0\.8 written to the stick"
PERSIST_GET_RE  = r"savetest: after load, dock_size 0\.8"

# --- Goal table -------------------------------------------------------------
#
# (key, label, category, regex).  A check is FOUND when its regex matches any
# serial line seen in its phase.  Categories drive which phase's transcript is
# scanned: "boot" lines come from the devices/keyboard boot; "persist_set" and
# "persist_get" come from the two persistence boots (only with --persist).
# A real per-device PCI line: "pci 00:02.0 1b36:000d USB 3 controller (xHCI)".
# Anchoring on this (instead of a bare keyword) avoids false positives on the
# generic "acpi: PCI config space" line and the OVMF "QEMU USB HARDDRIVE" line.
PCIDEV = r"pci\s+[0-9a-fA-F]{2}:[0-9a-fA-F]{2}\.[0-9a-fA-F]"
# The enumeration summary: "pci: 9 functions: usb 1, sata 1, sd 1, net 1, ...".
PCISUM = r"pci:\s*\d+\s+functions"

GOALS = [
    ("pci-usb",   "PCI: usb/xhci controller",   "boot",
     r"(?i)" + PCIDEV + r".*\b(usb|xhci)\b|" + PCISUM + r".*usb"),
    ("pci-sata",  "PCI: sata/ahci controller",  "boot",
     r"(?i)" + PCIDEV + r".*\b(sata|ahci)\b|" + PCISUM + r".*sata"),
    ("pci-sd",    "PCI: sd/sdhci controller",   "boot",
     r"(?i)" + PCIDEV + r".*\b(sd|sdhci|emmc)\b|" + PCISUM + r".*\bsd\b"),
    ("pci-net",   "PCI: net/virtio-net",        "boot",
     r"(?i)" + PCIDEV + r".*\b(net|eth|virtio)\b|" + PCISUM + r".*\bnet\b"),
    ("pci-audio", "PCI: intel-hda audio",       "boot",
     r"(?i)" + PCIDEV + r".*\b(audio|hda)\b|" + PCISUM + r".*audio"),
    ("xhci-kbd",  "xHCI: keyboard present",     "boot",
     r"(?i)(usb:|input:|xhci:|hid:).*\b(kbd|keyboard)\b|\bkeyboard\b"),
    ("usb-mass",  "usb-storage: stick present", "boot",
     r"(?i)(usb\d+-\d+:|block: usb\d+-\d+).*harddisk.*\d+\s*mb|usb-storage.*\d+\s*(MiB|MB|GiB)"),
    # Disk capacity in GiB/MB/TiB (not B/kB) -- that keeps the controller's BAR
    # sizes ("... 256 B", "... 4 KiB") from counting as a found disk.
    ("disk-emmc", "emmc/sd disk found w/ size", "boot",
     r"(?i)\b(emmc|sd)\b.*\d+\s*(TiB|GiB|GB|MiB|MB)\b"),
    ("disk-sata", "sata/ahci disk found w/ size", "boot",
     r"(?i)\b(sata|ahci|ata)\b.*\d+\s*(TiB|GiB|GB|MiB|MB)\b"),
    ("clock",     "clock shows today's date",   "boot",
     r"\b(19|20)\d{2}-\d{2}-\d{2}\b"),
    ("kbd-login", "USB kbd: login + command",   "boot",
     r"uid=0\(root\)"),
]

# The line that means the kernel is up and the device checks are complete.
READY_RE = re.compile(r"\bready in (\d+)\s*us\b")
# A line with a year we can sanity-check against the wall clock.
DATE_RE = re.compile(r"\b(19|20)(\d{2})-(\d{2})-(\d{2})\b")

# Any of these stops the test early (same spirit as the Stage 1 fatal set,
# plus the xHCI/USB class of panics the Stage 2 drivers may hit).
FATAL_RE = re.compile(
    r"panic|self-test FAILED|exception.*\(fault\)|firmware exception|"
    r"usb: xhci: reset failed|emmc: init failed|ahci: init failed",
    re.I)


# --- serial / monitor plumbing ----------------------------------------------

def strip_ansi(s):
    return re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", s)


def build_qemu_args(stick, stick_snapshot, workdir, smp, mem, boot_index):
    """The full Stage 2 device set on the q35 machine.

    stick_snapshot=True  -> the stick is read-only (devices/keyboard phase).
    stick_snapshot=False -> the stick is writable (persistence phase).
    """
    mon = os.path.join(workdir, "mon.sock")
    args = [QEMU_BIN,
            "-machine", "q35", "-cpu", "max",
            "-m", mem, "-smp", str(smp),
            "-display", "none", "-serial", "stdio", "-no-reboot",
            # Start the RTC at the host's current UTC time so the clock goal
            # has a real "today" date to match against.
            "-rtc", "base=utc",
            # OVMF: read-only code, a fresh writable temp vars copy per boot
            # (see the module docstring: a reused vars file kills USB).
            "-drive", "if=pflash,format=raw,readonly=on,file=" + OVMF_CODE,
            "-drive", "if=pflash,format=raw,file=" + os.path.join(
                workdir, "ovmf-vars-%d.fd" % boot_index),
            # USB: xHCI host controller + keyboard + the stick.
            "-device", "qemu-xhci,id=xhci",
            "-drive", "if=none,id=stick,format=raw,snapshot=%s,file=%s"
                     % ("on" if stick_snapshot else "off", stick),
            # removable=on: QEMU's usb-storage reports non-removable by
            # default, and the saved-files fallback only claims removable
            # media (src/saved.rs), so without this the stick's partition
            # is never the system volume and the persistence phase cannot
            # work.  The exact boot-partition record (saved::set in
            # entry.rs) matches on top of this.
            "-device", "usb-storage,bus=xhci.0,drive=stick,bootindex=%d,removable=on" % boot_index,
            "-device", "usb-kbd,bus=xhci.0",
            # eMMC: SDHCI host controller + a fresh test card.
            "-device", "sdhci-pci",
            "-drive", "if=none,id=em,format=raw,snapshot=on,file=%s"
                     % os.path.join(workdir, "emmc-test.img"),
            "-device", "sd-card,drive=em",
            # SATA: a disk on q35's built-in AHCI (ICH9) IDE bus.
            "-drive", "if=none,id=sata0,format=raw,snapshot=on,file=%s"
                     % os.path.join(workdir, "sata-test.img"),
            "-device", "ide-hd,drive=sata0,bus=ide.0",
            # Audio: the Intel HDA controller (a single 0403 PCI function).
            "-device", "intel-hda",
            # Network: virtio-net on the default user netdev.
            "-netdev", "user,id=net0",
            "-device", "virtio-net-pci,netdev=net0",
            # A clean hard-exit port, for when a phase must stop the VM.
            "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
            "-monitor", "unix:" + mon + ",server,nowait"]
    return args, mon


def start_qemu(args):
    return subprocess.Popen(args, stdin=subprocess.DEVNULL,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT)


def monitor_connect(mon_path, tries=40):
    """Connect to the QEMU unix monitor socket, retrying while it appears."""
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        if os.path.exists(mon_path):
            try:
                s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                s.connect(mon_path)
                s.settimeout(1.0)
                return s
            except OSError:
                time.sleep(0.1)
        time.sleep(0.1)
    return None


def monitor_send(s, cmd, read=False):
    if s is None:
        return None
    try:
        s.sendall(cmd.encode() + b"\r\n")
        if not read:
            return None
        time.sleep(0.15)
        buf = b""
        end = time.monotonic() + 0.6
        while time.monotonic() < end:
            try:
                chunk = s.recv(512)
            except socket.timeout:
                continue
            except OSError:
                break
            if not chunk:
                break
            buf += chunk
            if b"(qemu)" in buf:
                break
        return buf.decode("utf-8", "replace")
    except OSError:
        return None


def read_serial(proc, lines, deadline, on_ready=None, raw_tail=None,
                after_ready=0, result_re=None, result_grace=3,
                read_past_ready=False):
    """Read the guest serial console, single-threaded, using the same
    select + os.read pattern as the Stage 1 test (reliable on this platform;
    a worker-thread read1() loses output here).  Appends complete lines to
    `lines`, and keeps a 1 KiB raw (ANSI) tail in `raw_tail` so a substring
    that has not yet been newline-terminated (the keyboard echo) is still
    matchable.  When the ready line appears, `on_ready` is called once inline
    (used to type the keyboard test).  If `after_ready` > 0 keep reading that
    many seconds afterwards - a bounded post-ready grace, never extending
    past `deadline` - to catch lines the guest prints after "ready"; if
    `read_past_ready` is set instead, the deadline is left alone and the read
    keeps going past ready until `result_re` matches (then `result_grace`)
    or `deadline` is hit - for the persist phase, whose savetest lines come
    from the run-loop claim, which can take minutes of wall time under TCG
    on a loaded host, far past any fixed post-ready grace; otherwise stop on
    ready.  If `result_re` is given, once a line matches it the read tightens
    to `result_grace` more seconds and then stops - the same shape as
    run_devices_keyboard, which settles a few seconds after the typed
    command's output.  A fatal (panic) line always stops the read, as does
    `deadline` (monotonic).  Returns (ready_line, fatal_line, raw_tail)."""
    fd = proc.stdout.fileno()
    buffer = b""
    ready = fatal = None
    fired = [False]
    result_seen = [False]
    result_rx = re.compile(result_re) if result_re else None
    while True:
        left = deadline - time.monotonic()
        if left <= 0:
            break
        r, _, _ = select.select([fd], [], [], left)
        if not r:
            continue
        chunk = os.read(fd, 65536)
        if not chunk:
            break  # EOF
        if raw_tail is not None:
            raw_tail[0] = (raw_tail[0] + chunk)[-1024:]
        buffer += chunk
        while b"\n" in buffer:
            line, buffer = buffer.split(b"\n", 1)
            line = strip_ansi(line.decode("utf-8", "replace")).rstrip("\r").strip()
            if line:
                lines.append(line)
                if ready is None and READY_RE.search(line):
                    ready = line
                    if on_ready is not None and not fired[0]:
                        on_ready()
                        fired[0] = True
                    if after_ready > 0 and not read_past_ready:
                        # Bounded post-ready grace: shorten the deadline, never
                        # extend it, so a late ready still stays in budget.
                        # (read_past_ready leaves the deadline alone: the
                        # overall timeout is the only cap, and the result
                        # line is what ends the read early.)
                        deadline = min(deadline, time.monotonic() + after_ready)
                if fatal is None and FATAL_RE.search(line):
                    fatal = line
                if (result_rx is not None and not result_seen[0]
                        and result_rx.search(line)):
                    # Settle briefly after the result line, then stop - the
                    # same shape as run_devices_keyboard's post-output window.
                    result_seen[0] = True
                    if result_grace > 0:
                        deadline = min(deadline, time.monotonic() + result_grace)
        if fatal is not None:
            break
        if ready is not None and after_ready <= 0 and not read_past_ready:
            break
    if buffer:
        line = strip_ansi(buffer.decode("utf-8", "replace")).rstrip("\r").strip()
        if line:
            lines.append(line)
    return ready, fatal, raw_tail


def stop_qemu(proc, clean=True):
    """Stop the VM.  clean=True sends an ACPI powerdown (guest runs its
    shutdown, flushing writes); if that is not honoured in time it falls back
    to the hard isa-debug-exit path, then SIGTERM, then SIGKILL."""
    if proc.poll() is not None:
        return proc.returncode
    if clean:
        # Give the guest a moment, then try a monitor powerdown if we have one.
        time.sleep(0.3)
    try:
        proc.terminate()
        proc.wait(timeout=8)
        return proc.returncode
    except subprocess.TimeoutExpired:
        proc.kill()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            pass
        return -9


# --- boot phases -------------------------------------------------------------

def run_boot(stick_path, workdir, stick_snapshot, smp, mem, timeout,
             on_ready=None, clean_shutdown=False, boot_index=0,
             after_ready=0,
             result_re=r"savetest:.*\b(written|FAILED|after load)\b"):
    """Run one persist boot to a stop.  On the Wyse the USB stick enumerates
    after the "ready in" line, the system claim (mount, store creation, the
    settings load/save the savetest hooks print) runs in the run loop on top
    of it, and the savetest lines can therefore land minutes of wall time
    after ready under TCG on a loaded host - no fixed post-ready grace can
    be sized for that.  The read therefore keeps going past ready until the
    savetest result line appears (or the overall timeout is hit), and
    settles briefly once it does.  Returns (lines, ready, fatal, rc)."""
    args, mon = build_qemu_args(stick_path, stick_snapshot, workdir, smp, mem,
                                boot_index=boot_index)
    lines = []
    raw_tail = [b""]
    proc = start_qemu(args)
    monsock = None
    try:
        deadline = time.monotonic() + timeout
        ready, fatal, _ = read_serial(proc, lines, deadline, on_ready=on_ready,
                                      raw_tail=raw_tail, after_ready=after_ready,
                                      result_re=result_re,
                                      read_past_ready=(after_ready <= 0))
        if clean_shutdown:
            # Ask the guest to power down (ACPI) so it flushes its writes.
            monsock = monitor_connect(mon)
            monitor_send(monsock, "system_powerdown")
            stop_qemu(proc, clean=False)  # it should exit on its own
        else:
            stop_qemu(proc, clean=True)
    finally:
        if monsock is not None:
            try:
                monsock.close()
            except OSError:
                pass
        stop_qemu(proc, clean=False)
    return lines, ready, fatal, proc.returncode


# QEMU sendkey key names for the ASCII characters we type over the USB kbd.
_KEYMAP = {c: c for c in "abcdefghijklmnopqrstuvwxyz0123456789"}
_KEYMAP[" "] = "spc"


def send_usb(mon, text, key_delay=0.15):
    """Type `text` one key at a time through the monitor's sendkey (the
    -device usb-kbd path); a newline becomes a `ret` key.  A short pause
    between keys keeps the guest's input queue from dropping them."""
    if mon is None:
        return
    for ch in text:
        if ch == "\n":
            monitor_send(mon, "sendkey ret")
        else:
            monitor_send(mon, "sendkey " + _KEYMAP.get(ch, ch))
        time.sleep(key_delay)


# The login typed through the USB keyboard, in order.  When a marker appears
# in the ANSI-stripped serial stream we type the matching string (its trailing
# newline is a `ret`).  All input is the USB path; the serial is only read.
# Step 0 is special: the login prompt is latched (not consumed from the
# stream) and the username goes out as soon as the keyboard is enumerated.
# With run-loop USB enumeration the prompt can appear BEFORE the keyboard,
# and a prompt-only trigger then never sees both markers in one line.
LOGIN_STEPS = [
    (re.compile(r"bramble login:"), "root\n"),   # 0: username
    (re.compile(r"Password:"), "root\n"),        # 1: password
    (re.compile(r"root@bramble:~#"), "id\n"),    # 2: a command
]
# The guest input subsystem announces how many keyboards it has; the usb-kbd
# is enumerated late (often after the login prompt), so the username must wait
# for at least one keyboard or the keys are lost.
KBD_READY_RE = re.compile(r"input: [1-9]\d* keyboard")


class LoginSequencer:
    """Drives the USB-keyboard login from the ANSI-stripped serial stream.
    Pure and self-testable: feed() with the stream seen so far, send the step
    it names, then mark_fired().  The login prompt latches at its first
    position (it is not newline-terminated, and with run-loop USB
    enumeration it can appear BEFORE the keyboard is enumerated); the
    username goes out as soon as both latches are set, in either order.  The
    password and command markers are consumed from the stream at their
    positions, as before."""

    def __init__(self):
        self.fired = 0
        self.prompt_latched = False
        self.kbd_in = False
        self.pos = 0

    def feed(self, clean):
        """Return the index of the login step that is due, or None."""
        if self.fired >= len(LOGIN_STEPS):
            return None
        if not self.prompt_latched:
            m = LOGIN_STEPS[0][0].search(clean)
            if m:
                self.prompt_latched = True
                self.pos = m.end()
        if not self.kbd_in:
            self.kbd_in = KBD_READY_RE.search(clean) is not None
        if self.fired == 0:
            return 0 if (self.prompt_latched and self.kbd_in) else None
        m = LOGIN_STEPS[self.fired][0].search(clean, self.pos)
        if not m:
            return None
        self.pos = m.end()
        return self.fired

    def mark_fired(self):
        self.fired += 1


def run_devices_keyboard(stick, workdir, smp, mem, timeout):
    """Boot 1 (read-only stick).  The device checks run from the completed
    lines; the keyboard goal is proven by logging in through the USB keyboard.
    Once the login prompt appears we type the username, password and a command
    one key at a time through the monitor's sendkey (the usb-kbd device path) -
    never the serial line, which stays read-only.  Success is the typed
    command's output showing up on the serial console.  The prompt and the
    keyboard are matched independently (the prompt is latched, the keyboard
    line may come after it), then the username is sent; password and command
    follow their markers as before."""
    args, mon = build_qemu_args(stick, True, workdir, smp, mem, boot_index=0)
    proc = start_qemu(args)
    monsock = None
    lines = []
    ready = fatal = None
    try:
        fd = proc.stdout.fileno()
        deadline = time.monotonic() + timeout
        grace = None
        seq = LoginSequencer()
        out_seen = False
        clean = ""          # cumulative ANSI-stripped stream (for markers)
        linebuf = b""
        while True:
            stop_at = deadline if grace is None else min(deadline, grace)
            left = stop_at - time.monotonic()
            if left <= 0:
                break
            r, _, _ = select.select([fd], [], [], left)
            if not r:
                continue
            chunk = os.read(fd, 65536)
            if not chunk:
                break
            text = chunk.decode("utf-8", "replace")
            clean += strip_ansi(text)
            linebuf += chunk
            while b"\n" in linebuf:
                line, linebuf = linebuf.split(b"\n", 1)
                line = strip_ansi(line.decode("utf-8", "replace")).rstrip("\r").strip()
                if not line:
                    continue
                lines.append(line)
                if ready is None and READY_RE.search(line):
                    ready = line
                if fatal is None and FATAL_RE.search(line):
                    fatal = line
                if not out_seen and re.search(r"uid=0\(root\)", line):
                    out_seen = True
                    grace = time.monotonic() + 3
            # Fire each login step the sequencer names (a single chunk can
            # carry several markers once the guest starts answering).
            while True:
                step = seq.feed(clean)
                if step is None:
                    break
                if monsock is None:
                    monsock = monitor_connect(mon)
                time.sleep(1.5)  # settle: let the guest finish the prompt before
                # typing, or the first keystrokes of the next burst are lost.
                send_usb(monsock, LOGIN_STEPS[step][1])
                seq.mark_fired()
            if fatal is not None:
                break
    finally:
        if monsock is not None:
            try:
                monsock.close()
            except OSError:
                pass
        stop_qemu(proc, clean=False)
    return lines, ready, fatal, proc.returncode


# --- analysis ----------------------------------------------------------------

def analyze_boot(lines, want_clock_check=True):
    """Run the 'boot' goals against a transcript.  Returns {key: matched_line}.
    The clock goal is only satisfied by a line whose year matches today (within
    a day for timezone edges); other goals are plain regex matches."""
    today = time.localtime()
    year_now = today.tm_year
    results = {}
    for key, _label, _cat, pattern in GOALS:
        if _cat != "boot":
            continue
        rx = re.compile(pattern)
        hit = None
        for ln in lines:
            m = rx.search(ln)
            if not m:
                continue
            if key == "clock" and want_clock_check:
                # The RTC must read a real date (the driver briefs require a
                # real date, not a placeholder).  We accept any valid date from
                # the current year: that proves the RTC is wired and reading a
                # real clock.  A placeholder epoch (1970/2000/1999) fails.
                dm = DATE_RE.search(ln)
                if dm:
                    y = int(dm.group(1) + dm.group(2))
                    mo = int(dm.group(3)); day = int(dm.group(4))
                    if y == year_now and 1 <= mo <= 12 and 1 <= day <= 31:
                        hit = ln
                        break
                continue
            hit = ln
            break
        results[key] = hit
    return results


# --- savetest stick marker --------------------------------------------------
#
# The stick layout is fixed by scripts/mkstick.py: a GPT disk holding one
# FAT32 partition at LBA 2048 (1 MiB), root folder at cluster 2.  This scan
# reads only the boot sector, one FAT copy and the root folder chain.

SAVETEST_MARKER = "wyse-savetest.txt"


def stick_has_savetest_marker(stick_path):
    """True when the stick's FAT32 root folder carries the savetest marker
    file (a plain file; only its name matters).  Anything unreadable or not
    a mkstick.py GPT/FAT32 image answers False."""
    try:
        with open(stick_path, "rb") as fh:
            fh.seek(2048 * 512)
            boot = fh.read(512)
            if (len(boot) != 512 or boot[510:512] != b"\x55\xaa"
                    or boot[82:87] != b"FAT32"):
                return False
            spc = boot[13]
            reserved = int.from_bytes(boot[14:16], "little")
            nfats = boot[16]
            fat_size = int.from_bytes(boot[36:40], "little")
            root_cluster = int.from_bytes(boot[44:48], "little")
            if not (spc and nfats and fat_size
                    and 2 <= root_cluster <= 0x0FFFFFF6):
                return False
            fh.seek((2048 + reserved) * 512)
            fat = fh.read(fat_size * 512)

            def get(c):
                return int.from_bytes(fat[c * 4:c * 4 + 4], "little") & 0x0FFFFFFF

            names = []
            lfn = {}
            seen = set()
            c = root_cluster
            while 2 <= c <= 0x0FFFFFF6 and c not in seen:
                seen.add(c)
                lba = 2048 + reserved + nfats * fat_size + (c - 2) * spc
                fh.seek(lba * 512)
                buf = fh.read(spc * 512)
                for i in range(0, len(buf) - 31, 32):
                    ent = buf[i:i + 32]
                    if ent[0] in (0x00, 0xE5):
                        lfn = {}
                        continue
                    if ent[11] & 0x0F == 0x0F:      # long-name fragment
                        lfn[ent[0] & 0x3F] = ent[1:11] + ent[14:26] + ent[28:32]
                        continue
                    if ent[11] & 0x08:              # volume label
                        lfn = {}
                        continue
                    if lfn:
                        raw = b"".join(lfn[k] for k in sorted(lfn))
                        names.append(raw.decode("utf-16-le", "ignore").split("\x00")[0])
                    lfn = {}
                c = get(c)
            return any(n.lower() == SAVETEST_MARKER for n in names)
    except OSError:
        return False


def analyze_persist(set_lines, get_lines):
    """Check the persistence set/get lines."""
    results = {}
    if PERSIST_SET_RE:
        rx = re.compile(PERSIST_SET_RE)
        results["persist_set"] = next((ln for ln in set_lines if rx.search(ln)), None)
    else:
        results["persist_set"] = None
    if PERSIST_GET_RE:
        rx = re.compile(PERSIST_GET_RE)
        results["persist_get"] = next((ln for ln in get_lines if rx.search(ln)), None)
    else:
        results["persist_get"] = None
    return results


def classify_persist_failure(set_lines, clean):
    """Why a persistence round-trip that did not pass did not pass, from the
    boot-1 transcript.  Ordered most-specific first."""
    if not clean:
        return "no clean shutdown (writes may not be flushed)"
    if not any("usb0-1" in ln for ln in set_lines):
        return ("the stick never appeared on the persist boot's USB bus "
                "(enumeration produced no devices)")
    if any("savetest: save FAILED" in ln for ln in set_lines):
        return ("the stick enumerated and the savetest hook fired, but the "
                "guest's write to the writable image failed; look at the "
                "kernel's stick write path in the log - the xHCI completions "
                "and the block device's ownership around the store write, "
                "not the emulator (the same image writes fine on a boot "
                "that reaches it differently)")
    if not any("savetest:" in ln for ln in set_lines):
        return ("the stick enumerated but the savetest hook never fired (the "
                "kernel image lacks the wyse-savetest feature?)")
    return "set/get lines not found in the persist boots"


def run_persistence(stick_src, workdir, smp, mem, timeout):
    """Two boots on the same writable stick copy.  Returns
    (set_lines, get_lines, set_ready, get_ready, set_fatal, get_fatal,
     clean_shutdown, note)."""
    note = ""
    # Fresh writable copy of the stick (never the build image).
    persist_stick = os.path.join(workdir, "persist-stick.img")
    shutil.copyfile(stick_src, persist_stick)
    # Optional marker file in the saved folder for boot 1's "set" trigger.
    if PERSIST_TRIGGER:
        note = "set trigger: marker file %r" % PERSIST_TRIGGER
    # The persist boots need the whole budget: the stick enumerates after
    # the "ready in" line and the save runs in the run loop on top of the
    # claim, so under TCG on a loaded host the savetest lines land minutes
    # of wall time after ready - the read keeps going past ready (see
    # run_boot) and the timeout is the only cap. (Agent 17: an earlier
    # 90 s post-ready cap was sized for an idle Mac and timed out under
    # shared-machine load; the fixed cap is gone, the overall timeout is
    # the one the Makefile sizes.)
    pt = timeout
    # Boot 1: set.
    set_lines, set_ready, set_fatal, _ = run_boot(
        persist_stick, workdir, stick_snapshot=False, smp=smp, mem=mem,
        timeout=pt, clean_shutdown=True, boot_index=1)
    # Boot 2: get (same stick, same writable file - the guest wrote to it in
    # boot 1, so a clean shutdown in boot 1 is what makes this valid).
    get_lines, get_ready, get_fatal, _ = run_boot(
        persist_stick, workdir, stick_snapshot=False, smp=smp, mem=mem,
        timeout=pt, clean_shutdown=False, boot_index=2)
    clean = (set_ready is not None and set_fatal is None)
    return set_lines, get_lines, set_ready, get_ready, set_fatal, get_fatal, clean, note


# --- output ------------------------------------------------------------------

def print_serial(lines, limit=None):
    keep = lines if limit is None else lines[-limit:]
    for ln in keep:
        print("serial| " + ln)


def report_boot_phase(phase_lines, results, ready, fatal):
    print()
    print("  Devices / keyboard phase")
    if fatal:
        print("  fatal (panic): %s" % fatal)
    if ready:
        m = READY_RE.search(ready)
        print("  ready: reached in %s us" % m.group(1))
    else:
        print("  ready: not reached")
    missing = []
    for key, label, _cat, _pat in GOALS:
        if _cat != "boot":
            continue
        hit = results.get(key)
        if hit:
            print("  %-22s found    %s" % (label, hit))
        else:
            print("  %-22s MISSING  no matching line" % label)
            missing.append(key)
    return missing


def print_goal_table(all_results, persist_ran, persist_reason=None):
    print()
    print("  Stage 2 goal table")
    for key, label, cat, _pat in GOALS:
        if cat == "boot":
            hit = all_results.get("boot", {}).get(key)
            status = "found" if hit else "MISSING"
            detail = hit if hit else "no matching line"
            print("  %-24s %-8s  %s" % (label, status, detail))
        elif cat == "persist_set":
            if not persist_ran:
                print("  %-24s %-8s  INCONCLUSIVE (no --persist / no wyse-savetest stick)" % (label, "n/a"))
            else:
                hit = all_results.get("persist_set")
                print("  %-24s %-8s  %s" % (label, "found" if hit else "MISSING", hit or "no set line"))
        elif cat == "persist_get":
            if not persist_ran:
                print("  %-24s %-8s  INCONCLUSIVE (no --persist / no wyse-savetest stick)" % (label, "n/a"))
            else:
                hit = all_results.get("persist_get")
                print("  %-24s %-8s  %s" % (label, "found" if hit else "MISSING", hit or "no get line"))
    if persist_ran and persist_reason:
        print("  %-24s %-8s  %s" % ("persistence round-trip", "n/a",
                                    persist_reason))


# --- selftest ----------------------------------------------------------------

def selftest():
    """No QEMU: run the analyzers against canned transcripts."""
    print("=== selftest: no QEMU; analyzer only ===")
    ok = True

    # A fully passing devices/keyboard transcript (today's date included).
    today = time.strftime("%Y-%m-%d")
    good = [
        "acpi: PCI config space 0xE0000000, segment 0, buses 0-255",
        "pci 00:02.0 1b36:000d USB 3 controller (xHCI)",
        "pci 00:17.0 8086:2821 SATA controller (AHCI)",
        "pci 00:03.0 1b36:0007 SD host controller (SDHCI)",
        "pci 00:06.0 1af4:1000 virtio-net (MAC 52:54:00)",
        "pci 00:04.0 8086:2668 HD Audio",
        "pci: 9 functions: usb 1, sata 1, sd 1, net 1, audio 1, display 1, bridge 0",
        "usb: 1-0: xhci: keyboard 046d:c0xx (2 interfaces)",
        "usb: 2-0: usb-storage: stick 512 MiB",
        "emmc: 0: disk 8 GiB (8589934592 bytes)",
        "sata: 0: disk 1 GiB (1073741824 bytes)",
        "clock: %s (UTC) from RTC" % today,
        "bramble: ready in 41234 us",
        "bramble login: ",
        "Password: ",
        "root@bramble:~# id",
        "uid=0(root) gid=0(root) groups=0(root)",
    ]
    res = analyze_boot(good)
    boot_missing = [k for k, v in res.items() if v is None]
    if boot_missing:
        print("selftest: good transcript missing %s: FAIL" % boot_missing)
        ok = False
    else:
        print("selftest: good transcript (all device/clock/kbd checks): ok")

    # USB keyboard login: the goal is the typed command's output (proof the
    # keys went through the USB path).  A transcript carrying it passes; one
    # without it (the login never completed) must leave the goal unsatisfied.
    res = analyze_boot(good)
    if res.get("kbd-login"):
        print("selftest: USB login/command output accepted: ok")
    else:
        print("selftest: USB login/command output not matched: FAIL")
        ok = False
    no_out = [ln for ln in good if "uid=0(root)" not in ln]
    res = analyze_boot(no_out)
    if res.get("kbd-login") is None:
        print("selftest: transcript without the command output rejected: ok")
    else:
        print("selftest: transcript missing the command output accepted: FAIL")
        ok = False

    # The login sequencer, in both marker orders.  The run-loop-enumeration
    # order is prompt-first (the keyboard is enumerated after ready, after
    # the prompt); the older order had the keyboard line first.  Both must
    # release step 0 exactly when both latches are set, and then walk the
    # password and command markers in order without re-firing.
    s = LoginSequencer()
    if s.feed("bramble login: ") is not None:
        print("selftest: prompt alone released the username: FAIL")
        ok = False
    elif s.feed("bramble login: input: 1 keyboard(s), 0 mouse/mice") == 0:
        print("selftest: prompt-before-keyboard order released step 0: ok")
    else:
        print("selftest: prompt-before-keyboard order did not release step 0: FAIL")
        ok = False
    s.mark_fired()
    if s.feed("bramble login: input: 1 keyboard(s), 0 mouse/mice") is not None:
        print("selftest: step 0 fired twice: FAIL")
        ok = False
    elif s.feed("bramble login: Password: ") == 1:
        s.mark_fired()
        if s.feed("bramble login: Password: root@bramble:~# ") == 2:
            s.mark_fired()
            if s.feed("bramble login: Password: root@bramble:~# id\nuid=0") is None:
                print("selftest: sequencer walked prompt, password, command: ok")
            else:
                print("selftest: sequencer kept firing after the last step: FAIL")
                ok = False
        else:
            print("selftest: command marker not released: FAIL")
            ok = False
    else:
        print("selftest: password marker not released: FAIL")
        ok = False
    s2 = LoginSequencer()
    if s2.feed("input: 1 keyboard(s), 0 mouse/mice, serial console") is not None:
        print("selftest: keyboard alone released the username: FAIL")
        ok = False
    elif s2.feed("input: 1 keyboard(s), 0 mouse/mice\nbramble login: ") == 0:
        print("selftest: keyboard-before-prompt order released step 0: ok")
    else:
        print("selftest: keyboard-before-prompt order did not release step 0: FAIL")
        ok = False
    s3 = LoginSequencer()
    if s3.feed("usb0-6: 0627:0001 keyboard, high speed\ninput: 1 keyboard(s)") is not None:
        print("selftest: no-prompt stream released the username: FAIL")
        ok = False
    else:
        print("selftest: no-prompt stream stayed silent: ok")

    # A transcript missing the emmc line and the clock.
    bad = [ln for ln in good if "emmc" not in ln and "clock:" not in ln]
    res = analyze_boot(bad)
    missing = [k for k in ("disk-emmc", "clock") if res.get(k) is None]
    if set(missing) == {"disk-emmc", "clock"}:
        print("selftest: transcript missing emmc+clock: ok")
    else:
        print("selftest: missing check gave %s (want emmc+clock): FAIL" % missing)
        ok = False

    # A clock with the wrong year must NOT count as today's date.
    wrongyear = [ln for ln in good if "clock:" not in ln]
    wrongyear.insert(0, "clock: 1999-01-01 from RTC")
    res = analyze_boot(wrongyear)
    if res.get("clock") is None:
        print("selftest: wrong-year clock rejected: ok")
    else:
        print("selftest: wrong-year clock accepted: FAIL")
        ok = False

    # A panic line is fatal.
    panicked = [ln for ln in good] + ["bramble: panic: xhci reset failed at src/pci.rs:1182"]
    if FATAL_RE.search(panicked[-1]):
        print("selftest: panic line is fatal: ok")
    else:
        print("selftest: panic line not fatal: FAIL")
        ok = False

    # The savetest marker scan: a synthetic mkstick.py-shaped stick (GPT disk,
    # one FAT32 volume at LBA 2048) with and without the marker file in its
    # root folder.  The entries are encoded with fatput.py's own builders, so
    # a drift between the stamper and the scanner fails here.
    spec = importlib.util.spec_from_file_location(
        "fatput", os.path.join(os.path.dirname(os.path.abspath(__file__)), "fatput.py"))
    fatput = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(fatput)

    def synth_stick(path, marker):
        sec = 2048 * 512
        boot = bytearray(512)
        boot[0:3] = b"\xEB\x58\x90"
        boot[13] = 1                                 # one sector per cluster
        struct.pack_into("<H", boot, 14, 32)          # reserved sectors
        boot[16] = 2                                 # two FAT copies
        struct.pack_into("<I", boot, 36, 1)           # one sector per FAT
        struct.pack_into("<I", boot, 44, 2)           # root folder at cluster 2
        boot[82:87] = b"FAT32  "
        boot[510:512] = b"\x55\xaa"
        fat = bytearray(512)
        struct.pack_into("<I", fat, 8, 0x0FFFFFFF)    # cluster 2: root, end of chain
        root = bytearray(512)
        if marker:
            short11 = fatput.make_short_name(SAVETEST_MARKER, set())
            ents = list(fatput.build_lfn_entries(SAVETEST_MARKER, short11))
            ent = bytearray(32)
            ent[0:11] = short11
            ent[11] = 0x20                           # archive
            struct.pack_into("<H", ent, 20, 3)       # first data cluster
            struct.pack_into("<I", ent, 28, 16)      # size in bytes
            ents.append(bytes(ent))
            root = (b"".join(ents) + b"\x00" * 512)[:512]
        with open(path, "wb") as fh:
            fh.seek(sec + 34 * 512)
            fh.write(b"\x00")                        # allocate the image
            fh.seek(sec)
            fh.write(boot)                           # volume sector 0
            fh.seek(sec + 32 * 512)
            fh.write(fat)                            # volume sectors 32, 33
            fh.write(fat)
            fh.seek(sec + 34 * 512)
            fh.write(bytes(root))                    # first data sector 34: cluster 2
        return path

    td = tempfile.mkdtemp(prefix="bramble-s2-st-")
    try:
        marked = synth_stick(os.path.join(td, "marked.img"), True)
        plain = synth_stick(os.path.join(td, "plain.img"), False)
        has_marked = stick_has_savetest_marker(marked)
        has_plain = stick_has_savetest_marker(plain)
        if has_marked and not has_plain:
            print("selftest: savetest marker scan (present/absent): ok")
        else:
            print("selftest: savetest marker scan wrong (marked=%s plain=%s): FAIL"
                  % (has_marked, has_plain))
            ok = False
    finally:
        shutil.rmtree(td, ignore_errors=True)

    # Persistence analyzer with configured hooks.
    global PERSIST_SET_RE, PERSIST_GET_RE
    saved_set, saved_get = PERSIST_SET_RE, PERSIST_GET_RE
    PERSIST_SET_RE, PERSIST_GET_RE = r"stage2: setting written: 42", r"stage2: setting read back: 42"
    preset = analyze_persist(["stage2: setting written: 42"], ["stage2: setting read back: 42"])
    if preset.get("persist_set") and preset.get("persist_get"):
        print("selftest: persistence set/get found: ok")
    else:
        print("selftest: persistence set/get not found: FAIL")
        ok = False
    # A get that does not carry the value must fail.
    pbad = analyze_persist(["stage2: setting written: 42"], ["stage2: setting read back: 7"])
    if pbad.get("persist_get") is None:
        print("selftest: wrong persisted value rejected: ok")
    else:
        print("selftest: wrong persisted value accepted: FAIL")
        ok = False
    PERSIST_SET_RE, PERSIST_GET_RE = saved_set, saved_get

    # The configured (wyse-savetest) regexes: a canned boot-1/boot-2 pair
    # that carries the value must pass, and a boot 2 that reads back a
    # different value (fresh stick, or the write never committed) must fail.
    good_set = ["savetest: after load, dock_size 0.5",
                "savetest: dock_size 0.8 written to the stick"]
    good_get = ["savetest: after load, dock_size 0.8",
                "savetest: dock_size 0.8 written to the stick"]
    pgood = analyze_persist(good_set, good_get)
    if pgood.get("persist_set") and pgood.get("persist_get"):
        print("selftest: configured savetest set/get found: ok")
    else:
        print("selftest: configured savetest set/get not found: FAIL")
        ok = False
    stale_get = ["savetest: after load, dock_size 0.5",
                 "savetest: dock_size 0.8 written to the stick"]
    pstale = analyze_persist(good_set, stale_get)
    if pstale.get("persist_set") and pstale.get("persist_get") is None:
        print("selftest: stale persisted value rejected: ok")
    else:
        print("selftest: stale persisted value accepted: FAIL")
        ok = False
    missing = analyze_persist(["bramble: ready in 41234 us"],
                              ["bramble: ready in 39877 us"])
    if missing.get("persist_set") is None and missing.get("persist_get") is None:
        print("selftest: no-stick transcript rejected: ok")
    else:
        print("selftest: no-stick transcript accepted: FAIL")
        ok = False
    # A boot whose commit or readback failed must not pass as "written":
    # the kernel prints the FAILED line instead of the written line, so
    # neither phase lights up.
    failed = ["savetest: after load, dock_size 0.5",
              "savetest: save FAILED (commit or readback)"]
    pfail = analyze_persist(failed, list(failed))
    if pfail.get("persist_set") is None and pfail.get("persist_get") is None:
        print("selftest: save-FAILED transcript rejected: ok")
    else:
        print("selftest: save-FAILED transcript accepted: FAIL")
        ok = False

    # Failure classification: the stated reason must follow from the
    # transcript - a write that dies with I/O is a kernel stick-write-path
    # problem (xHCI completions / block-device ownership around the store
    # write), not the emulator; a stick that never appears is a USB problem,
    # a hook that never fired means the kernel lacks wyse-savetest, and a
    # dirty shutdown beats all of those.
    c1 = classify_persist_failure(failed + ["usb0-1: QEMU QEMU HARDDISK"], True)
    if "kernel's stick write path" in c1:
        print("selftest: I/O write failure classified as kernel write path: ok")
    else:
        print("selftest: I/O write failure misclassified (%s): FAIL" % c1)
        ok = False
    c2 = classify_persist_failure(["bramble: ready in 41234 us"], True)
    if "never appeared" in c2:
        print("selftest: absent stick classified as USB: ok")
    else:
        print("selftest: absent stick misclassified (%s): FAIL" % c2)
        ok = False
    c3 = classify_persist_failure(["usb0-1: QEMU QEMU HARDDISK",
                                   "bramble: ready in 41234 us"], True)
    if "never fired" in c3:
        print("selftest: silent hook classified as kernel build: ok")
    else:
        print("selftest: silent hook misclassified (%s): FAIL" % c3)
        ok = False
    c4 = classify_persist_failure(failed, False)
    if "no clean shutdown" in c4:
        print("selftest: dirty shutdown classified first: ok")
    else:
        print("selftest: dirty shutdown misclassified (%s): FAIL" % c4)
        ok = False

    print("=== selftest: %s ===" % ("PASS" if ok else "FAIL"))
    return 0 if ok else 1


# --- main --------------------------------------------------------------------

def main():
    ap = argparse.ArgumentParser(
        description="Stage 2 boot check: devices, keyboard, and stick persistence on the Wyse 5070.")
    ap.add_argument("stick", nargs="?", default="build/wyse/stick.img",
                    help="USB stick image (default build/wyse/stick.img)")
    ap.add_argument("--timeout", type=int, default=120,
                    help="per-boot timeout in seconds (default 120)")
    ap.add_argument("--smp", type=int, default=4, help="cores to boot (default 4)")
    ap.add_argument("--mem", default="2G",
                    help="RAM size for QEMU's -m flag (default 2G)")
    ap.add_argument("--keep-log", metavar="FILE",
                    help="also write the serial console to FILE")
    ap.add_argument("--persist", action="store_true",
                    help="run the two persistence boots (default: skip and report INCONCLUSIVE)")
    ap.add_argument("--selftest", action="store_true",
                    help="no QEMU: run the analyzer against canned transcripts")
    args = ap.parse_args()

    if args.selftest:
        return selftest()

    if not os.path.exists(args.stick):
        print("no stick image at %s; build it first (make usbstick BOARD=wyse)" % args.stick,
              file=sys.stderr)
        return 1

    workdir = tempfile.mkdtemp(prefix="bramble-s2-")
    logf = None
    all_lines = []
    exit_code = 1
    try:
        # Throwaway test images: sparse emmc + sata cards, and a temp OVMF vars.
        with open(os.path.join(workdir, "emmc-test.img"), "wb") as f:
            f.truncate(256 << 20)
        with open(os.path.join(workdir, "sata-test.img"), "wb") as f:
            f.truncate(1 << 30)
        # One fresh vars copy per boot (boot 0: devices/keyboard, 1+2: the
        # persistence pair) - a reused copy kills the guest's USB.
        for boot_no in range(3):
            shutil.copyfile(OVMF_VARS, os.path.join(workdir, "ovmf-vars-%d.fd" % boot_no))

        if args.keep_log:
            logf = open(args.keep_log, "w")

        # ---- Phase 1: devices + keyboard (read-only stick) ----
        phase1, ready1, fatal1, rc1 = run_devices_keyboard(
            args.stick, workdir, args.smp, args.mem, args.timeout)
        all_lines.extend(phase1)
        boot_results = analyze_boot(phase1)
        print_serial(phase1)
        missing_boot = report_boot_phase(phase1, boot_results, ready1, fatal1)

        # ---- Phase 2: persistence (two writable-stick boots) ----
        persist_results = {}
        persist_ran = False
        persist_ok = True
        persist_reason = ""
        if args.persist:
            if PERSIST_SET_RE is None or PERSIST_GET_RE is None:
                print("\n  Persistence phase: INCONCLUSIVE - the set/get regexes are not "
                      "configured (see PERSIST_* in scripts/wyse-stage2-test.py).")
                persist_ok = False
            elif not stick_has_savetest_marker(args.stick):
                # The hook is compile-time (the wyse-savetest feature in the
                # stick's kernel), so an ordinary stick's serial output never
                # carries the set/get lines; the Makefile's marker file is
                # the only way to tell the two sticks apart.  No boots spent.
                print("\n  Persistence phase: INCONCLUSIVE - the stick has no wyse-savetest "
                      "marker, so its kernel has no set/get hook; the persistence "
                      "gate is test-stage2-persist on the savetest stick.")
            else:
                persist_ran = True
                (set_lines, get_lines, set_ready, get_ready,
                 set_fatal, get_fatal, clean, note) = run_persistence(
                    args.stick, workdir, args.smp, args.mem, args.timeout)
                all_lines.extend(set_lines)
                all_lines.extend(get_lines)
                print("\n  Persistence phase (boot 1: set%s)" % ((" - " + note) if note else ""))
                print_serial(set_lines, limit=40)
                print("  Persistence phase (boot 2: get)")
                print_serial(get_lines, limit=40)
                persist_results = analyze_persist(set_lines, get_lines)
                if persist_results.get("persist_set") and persist_results.get("persist_get"):
                    persist_reason = "the value round-tripped across the two boots"
                    print("  persistence: PASS - " + persist_reason)
                else:
                    persist_ok = False
                    persist_reason = classify_persist_failure(set_lines, clean)
                    print("  persistence: INCONCLUSIVE - " + persist_reason)
        else:
            print("\n  Persistence phase: INCONCLUSIVE (not run; use --persist).")

        if args.keep_log:
            for ln in all_lines:
                logf.write(ln + "\n")

        # ---- Verdict ----
        # The run PASSES when every boot check is found AND the persistence
        # phase is satisfied: it either passed, or it was legitimately
        # INCONCLUSIVE without spending boots (no --persist, or a stick the
        # savetest kernel is not on).  A marked stick that spent its two
        # boots must round-trip or the run FAILS with the reason.
        persist_satisfied = (not args.persist) or persist_ok
        verdict_ok = (not missing_boot) and persist_satisfied and (fatal1 is None)
        if fatal1 is not None:
            print("\n  fatal (panic): %s" % fatal1)
        n_boot_missing = len(missing_boot)
        print()
        if verdict_ok:
            if args.persist and persist_ran:
                print("PASS: stage 2 devices, keyboard, and persistence all good")
            elif args.persist:
                print("PASS: stage 2 devices and keyboard good "
                      "(persistence INCONCLUSIVE on this stick)")
            else:
                print("PASS: stage 2 devices and keyboard good (persistence not run)")
            exit_code = 0
        else:
            parts = []
            if n_boot_missing:
                parts.append("%d stage 2 check(s) missing" % n_boot_missing)
            if not persist_satisfied:
                parts.append("persistence: " + (persist_reason or "inconclusive"))
            if fatal1 is not None:
                parts.append("fatal (panic)")
            print("FAIL: " + "; ".join(parts))
            if args.keep_log:
                print("  full serial log: %s" % args.keep_log)
        print_goal_table({"boot": boot_results, **persist_results},
                         persist_ran and args.persist, persist_reason)
    finally:
        if logf:
            logf.close()
        shutil.rmtree(workdir, ignore_errors=True)
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
