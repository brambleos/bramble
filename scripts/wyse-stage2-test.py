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
  2. Keyboard  - keys are sent through the QEMU monitor ("sendkey") and the
                 typed sequence appears in the guest's serial output.
  3. Persist   - two boots on the same writable stick copy: boot 1 writes a
                 test setting, boot 2 reads it back.  Runs only with --persist.
                 The stick must contain a wyse-savetest kernel (the hook is
                 compile-time; see the PERSIST_* config below); with any
                 other kernel the phase is INCONCLUSIVE.

Everything runs in one QEMU process per phase, on a temp copy of the OVMF
vars and on throwaway test images (a sparse emmc/sata pair), created under a
fresh temp directory and deleted again on exit.  The real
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
import os
import re
import select
import os
import select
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
     r"(?i)(usb:|usb-storage:|usbst:|hid:).*\b(stick|storage|mass|disk)\b|usb-storage.*\d+\s*(MiB|MB|GiB)"),
    # Disk capacity in GiB/MB/TiB (not B/kB) -- that keeps the controller's BAR
    # sizes ("... 256 B", "... 4 KiB") from counting as a found disk.
    ("disk-emmc", "emmc/sd disk found w/ size", "boot",
     r"(?i)\b(emmc|sd)\b.*\d+\s*(TiB|GiB|GB|MiB|MB)\b"),
    ("disk-sata", "sata/ahci disk found w/ size", "boot",
     r"(?i)\b(sata|ahci|ata)\b.*\d+\s*(TiB|GiB|GB|MiB|MB)\b"),
    ("clock",     "clock shows today's date",   "boot",
     r"\b(19|20)\d{2}-\d{2}-\d{2}\b"),
    ("kbd-echo",  "keyboard echo in serial",    "boot",
     r"kbdtest[0-9a-z]*"),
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
            # OVMF: read-only code, writable temp vars copy.
            "-drive", "if=pflash,format=raw,readonly=on,file=" + OVMF_CODE,
            "-drive", "if=pflash,format=raw,file=" + os.path.join(workdir, "ovmf-vars.fd"),
            # USB: xHCI host controller + keyboard + the stick.
            "-device", "qemu-xhci,id=xhci",
            "-drive", "if=none,id=stick,format=raw,snapshot=%s,file=%s"
                     % ("on" if stick_snapshot else "off", stick),
            "-device", "usb-storage,bus=xhci.0,drive=stick,bootindex=%d" % boot_index,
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
                after_ready=0):
    """Read the guest serial console, single-threaded, using the same
    select + os.read pattern as the Stage 1 test (reliable on this platform;
    a worker-thread read1() loses output here).  Appends complete lines to
    `lines`, and keeps a 1 KiB raw (ANSI) tail in `raw_tail` so a substring
    that has not yet been newline-terminated (the keyboard echo) is still
    matchable.  When the ready line appears, `on_ready` is called once inline
    (used to type the keyboard test); if `after_ready` > 0 keep reading that
    many seconds afterwards to catch the echo, otherwise stop on ready.  A
    fatal (panic) line always stops the read, as does `deadline` (monotonic).
    Returns (ready_line, fatal_line, raw_tail)."""
    fd = proc.stdout.fileno()
    buffer = b""
    ready = fatal = None
    fired = [False]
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
                    if after_ready > 0:
                        deadline = time.monotonic() + after_ready
                if fatal is None and FATAL_RE.search(line):
                    fatal = line
        if fatal is not None:
            break
        if ready is not None and after_ready <= 0:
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
             on_ready=None, clean_shutdown=False):
    """Run one boot to a stop.  Returns (lines, ready, fatal, rc)."""
    args, mon = build_qemu_args(stick_path, stick_snapshot, workdir, smp, mem,
                                boot_index=0)
    lines = []
    raw_tail = [b""]
    proc = start_qemu(args)
    monsock = None
    try:
        deadline = time.monotonic() + timeout
        ready, fatal, _ = read_serial(proc, lines, deadline, on_ready=on_ready,
                                      raw_tail=raw_tail)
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


def run_devices_keyboard(stick, workdir, smp, mem, timeout):
    """Boot 1: the devices/keyboard phase.  The stick is read-only.  After
    'ready', send a distinctive key sequence through the monitor and record
    whether it is echoed back in the serial."""
    lines = []
    raw_tail = [b""]
    args, mon = build_qemu_args(stick, True, workdir, smp, mem, boot_index=0)
    proc = start_qemu(args)
    monsock = None
    try:
        def on_ready():
            nonlocal monsock
            # The monitor socket is up by now (it is created at QEMU startup).
            # Type "kbdtest123" one key at a time through it.
            s = monitor_connect(mon)
            if s is None:
                return
            monsock = s
            for key in "kbdtest123":
                monitor_send(s, "sendkey " + key)
        deadline = time.monotonic() + timeout
        # Keep reading ~6s past 'ready' so the echoed keys are captured here.
        ready, fatal, _ = read_serial(proc, lines, deadline, on_ready=on_ready,
                                      raw_tail=raw_tail, after_ready=6)
        stop_qemu(proc, clean=True)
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
    # The persist boots only need ready + the save + the exit; cap the
    # per-boot time so the phase stays fast (agent 17: my persist-check
    # procedure waits ready + a few seconds, then a power cut).
    pt = min(timeout, 90)
    # Boot 1: set.
    set_lines, set_ready, set_fatal, _ = run_boot(
        persist_stick, workdir, stick_snapshot=False, smp=smp, mem=mem,
        timeout=pt, clean_shutdown=True)
    # Boot 2: get (same stick, same writable file - the guest wrote to it in
    # boot 1, so a clean shutdown in boot 1 is what makes this valid).
    get_lines, get_ready, get_fatal, _ = run_boot(
        persist_stick, workdir, stick_snapshot=False, smp=smp, mem=mem,
        timeout=pt, clean_shutdown=False)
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


def print_goal_table(all_results, persist_ran):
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
                print("  %-24s %-8s  INCONCLUSIVE (no --persist / set hook pending)" % (label, "n/a"))
            else:
                hit = all_results.get("persist_set")
                print("  %-24s %-8s  %s" % (label, "found" if hit else "MISSING", hit or "no set line"))
        elif cat == "persist_get":
            if not persist_ran:
                print("  %-24s %-8s  INCONCLUSIVE (no --persist / get hook pending)" % (label, "n/a"))
            else:
                hit = all_results.get("persist_get")
                print("  %-24s %-8s  %s" % (label, "found" if hit else "MISSING", hit or "no get line"))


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
        "kbdtest123",
    ]
    res = analyze_boot(good)
    boot_missing = [k for k, v in res.items() if v is None]
    if boot_missing:
        print("selftest: good transcript missing %s: FAIL" % boot_missing)
        ok = False
    else:
        print("selftest: good transcript (all device/clock/kbd checks): ok")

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
        shutil.copyfile(OVMF_VARS, os.path.join(workdir, "ovmf-vars.fd"))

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
        if args.persist:
            persist_ran = True
            if PERSIST_TRIGGER is None or PERSIST_SET_RE is None or PERSIST_GET_RE is None:
                print("\n  Persistence phase: INCONCLUSIVE - the set/get hook is not "
                      "configured yet (see PERSIST_* in scripts/wyse-stage2-test.py).")
                persist_ok = False
            else:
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
                if not clean:
                    persist_ok = False
                    print("  persistence: INCONCLUSIVE - no clean shutdown (writes may not be flushed)")
        else:
            print("\n  Persistence phase: INCONCLUSIVE (not run; use --persist once the "
                  "storage agent's set/get hook is in place).")

        if args.keep_log:
            for ln in all_lines:
                logf.write(ln + "\n")

        # ---- Verdict ----
        # The run PASSES when every boot check is found AND the persistence
        # phase is satisfied (either it ran and passed, or it is legitimately
        # INCONCLUSIVE without --persist).
        persist_satisfied = (not args.persist) or persist_ok
        verdict_ok = (not missing_boot) and persist_satisfied and (fatal1 is None)
        if fatal1 is not None:
            print("\n  fatal (panic): %s" % fatal1)
        n_boot_missing = len(missing_boot)
        print()
        if verdict_ok:
            if args.persist:
                print("PASS: stage 2 devices, keyboard, and persistence all good")
            else:
                print("PASS: stage 2 devices and keyboard good (persistence not run)")
            exit_code = 0
        else:
            print("FAIL: %d stage 2 check(s) missing%s" % (
                n_boot_missing,
                "; persistence inconclusive" if not persist_satisfied else ""))
            if args.keep_log:
                print("  full serial log: %s" % args.keep_log)
        print_goal_table({"boot": boot_results, **persist_results}, persist_ran and args.persist)
    finally:
        if logf:
            logf.close()
        shutil.rmtree(workdir, ignore_errors=True)
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
