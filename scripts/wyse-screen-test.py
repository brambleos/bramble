#!/usr/bin/env python3
"""Prove stage 1 step 5: the boot messages are drawn on the firmware's screen.

Usage: python3 -I scripts/wyse-screen-test.py STICK.img [--timeout S] [--smp N]
       [--keep-log FILE] [--outdir DIR]
       python3 -I scripts/wyse-screen-test.py --selftest

Boots STICK.img the way scripts/wyse-boot-test.py does (q35, EDK2/OVMF,
qemu-xhci, the stick as USB storage, snapshot on) and adds -vga std plus a
QEMU monitor on a unix socket. Two things are proven from screendumps of the
GOP framebuffer, not from the serial line:

1. The boot log is on the screen. A screendump is taken at the login prompt
   (or at the ready line, or a few seconds after the console line if the
   boot never gets there). The analysis counts the rows of the top half of
   the framebuffer that hold non-background pixels and requires more than
   MIN_TEXT_ROWS: a blank or firmware-only screen has at most a couple.

2. The early `boot:` progress marks are drawn. They are screen only and are
   erased by the console clear at interrupt bring-up (src/arch/x86_64/entry.rs),
   so a burst of screendumps is taken in the window between the serial line
   "bramble: x86_64 entry" and the post-clear "bramble: console" line. Any
   dump that holds text rows in the origin region on a firmware-black
   background is the mark proof: the EDK2 console sits in the middle of the
   screen, so the origin region is black until the kernel draws its marks.
   The window is scanned by frozen stop/dump/cont cycles (see win_scan).

A PNG crop of the top-left text of the best dump is saved (stdlib zlib
PNG; verified with sips when present), plus a PPM screendump of each phase.
--selftest runs the pixel analysis and the PNG writer on canned PPM data:
one blank screen, one with text. No QEMU, no kernel.
"""

import argparse
import importlib.util
import os
import pathlib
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

# Login/keystroke and serial support is the boot test's: import it, do not fork it.
def _import_boot_test():
    path = pathlib.Path(__file__).resolve().parent / "wyse-boot-test.py"
    spec = importlib.util.spec_from_file_location("wyse_boot_test", path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod

WBT = _import_boot_test()
QEMU, CODE_FD, VARS_FD, ANSI = WBT.QEMU, WBT.CODE_FD, WBT.VARS_FD, WBT.ANSI

# The console's colours (src/console.rs): background 0x0010_1010, foreground
# 0x00D0_D0D0. The firmware's console is black. Both are < 48 on every
# channel; every drawn glyph (0xD0, 0xFF, the EDK2 palette) exceeds it, so a
# byte-translation table flags foreground without a per-pixel Python loop.
BG = 16
FG_MIN = BG + 32
TBL = bytes(1 if b >= FG_MIN else 0 for b in range(256))

MIN_TEXT_ROWS = 10     # the boot log at the login prompt must fill more of these
EARLY_MARK_ROWS = 2    # text rows in the origin region of a pre-clear dump: the marks
EARLY_WINDOW_S = 30.0  # wall-clock budget for the single-step mark walk after entry
EARLY_SHOTS = 40
FALLBACK_AFTER_CONSOLE_S = 8.0

class Monitor:
    """The QEMU monitor on a unix socket: connect, then one screendump at a time.

    QEMU pauses the vCPUs while a screendump is taken, so a shot landing in the
    early window holds the marks in place long enough to be captured; that is
    why a burst is reliable even though the pre-clear window is short.
    """

    def __init__(self, sock_path, wait_s=30.0):
        self.sock = None
        deadline = time.monotonic() + wait_s
        while time.monotonic() < deadline:
            if os.path.exists(sock_path):
                try:
                    s = socket.socket(socket.AF_UNIX)
                    s.connect(sock_path)
                    s.settimeout(15.0)
                    self.sock = s
                    break
                except OSError:
                    time.sleep(0.1)
        if self.sock is None:
            sys.exit(f"wyse-screen-test: no monitor on {sock_path} within {wait_s:g} s")
        try:
            while b"(qemu)" not in self.sock.recv(65536):
                pass
        except OSError:
            pass

    def _cmd(self, cmd, wait_s=10.0):
        """Send a monitor command and wait for the reply. QEMU 11 replies with

        an echoed command (with cursor-escape redraws) and a prompt rather
        than an 'OK' line for stop/cont/screendump, so the prompt is the
        completion marker; the actual effect is verified elsewhere (the PPM
        file for screendump). The call never blocks longer than wait_s.
        """
        try:
            self.sock.sendall(cmd + b"\n")
        except OSError:
            return False
        t0 = time.monotonic()
        buf = b""
        while b"(qemu)" not in buf and b"error" not in buf \
                and time.monotonic() - t0 < wait_s:
            try:
                chunk = self.sock.recv(65536)
            except OSError:
                return False
            if not chunk:
                break
            buf += chunk
        return b"(qemu)" in buf or b"OK" in buf

    def stop(self):
        """Freeze the vCPUs. A stop lands at the next guest I/O or MMIO access,

        because the main loop holds the BQL request until the guest yields it -
        so a stop issued just after the entry serial line freezes the guest a
        handful of guest instructions later, before the marks are drawn.
        """
        return self._cmd(b"stop", 10.0)

    def cont(self):
        return self._cmd(b"cont", 10.0)

    def steps(self, n, wait_s=30.0):
        """Advance a stopped guest by n instructions, staying stopped.

        'step' executes one instruction on CPU 0 and returns to the stopped
        state, so a burst of them walks the guest forward deterministically -
        the only way to land a screendump inside a window that lasts only a
        few thousand guest instructions (the boot: mark to the console clear).
        """
        try:
            self.sock.sendall(b"step\n" * n)
        except OSError:
            return False
        t0 = time.monotonic()
        seen = 0
        buf = b""
        while seen < n and time.monotonic() - t0 < wait_s:
            try:
                chunk = self.sock.recv(65536)
            except OSError:
                break
            if not chunk:
                break
            buf += chunk
            seen += buf.count(b"OK\r\n")
        return seen >= n

    def screendump_stopped(self, path, wait_s=15.0):
        """A dump with no stop/cont around it: for a guest that is already
        frozen, so a single-step scan can keep it frozen between shots."""
        ok = self._cmd(b"screendump " + path.encode(), wait_s)
        return ok or self._file_ok(path, 5.0)

    def screendump(self, path, wait_s=15.0):
        """stop, dump, cont. The file, not the reply, is the evidence.

        A guest polling MMIO (AHCI link, keyboard) starves the main loop of
        the BQL, so the reply can sit unflushed for minutes with the guest
        running (observed: file written, no reply in 60 s). Stopping first
        removes the contention: while the vCPUs are frozen the dump and its
        reply complete in well under a second. Every step is best effort -
        the parseable file is the only success test.
        """
        self._cmd(b"stop", 3.0)
        self._cmd(b"screendump " + path.encode(), wait_s)
        ok = self._file_ok(path, 5.0)
        self._cmd(b"cont", 3.0)
        return ok

    @staticmethod
    def _file_ok(path, extra_wait_s=0.0):
        t0 = time.monotonic()
        while True:
            if os.path.exists(path) and os.path.getsize(path) > 40:
                try:
                    parse_ppm(open(path, "rb").read())
                    return True
                except ValueError:
                    pass  # still being written
            if time.monotonic() - t0 > max(0.0, extra_wait_s):
                return False
            time.sleep(0.1)


def write_png(path, w, h, rgb):
    """A minimal 8-bit RGB PNG from screendump pixels (stdlib zlib only)."""
    def chunk(tag, data):
        body = tag + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)
    rowlen = 3 * w
    raw = bytearray()
    for y in range(h):
        raw += b"\x00"
        raw += rgb[y * rowlen:(y + 1) * rowlen]
    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(bytes(raw), 9))
    png += chunk(b"IEND", b"")
    with open(path, "wb") as f:
        f.write(png)


def verify_with_sips(path):
    """Confirm the evidence PNG reads back as a sane image, via sips when present."""
    if shutil.which("sips") is None:
        return "sips not present, signature only"
    r = subprocess.run(["sips", "-g", "pixelWidth", "-g", "pixelHeight", path],
                       capture_output=True, text=True)
    if r.returncode != 0:
        return f"sips failed: {r.stderr.strip()[:80]}"
    line = [l.strip() for l in r.stdout.splitlines() if "pixel" in l.lower()]
    return line[0] if line else "sips ok"


ENTRY = "bramble: x86_64 entry"
CONSOLE = "bramble: console"
HANDOFF = "bramble-uefi: handoff"
LOGIN = "bramble login:"
READY = "ready in"


def parse_ppm(data):
    """Parse a P6 PPM (QEMU's screendump format); returns (w, h, rgb bytes)."""
    if not data.startswith(b"P6"):
        raise ValueError("not a P6 PPM")
    parts = data.split(b"\n", 3)
    if len(parts) != 4 or b" " not in parts[1]:
        raise ValueError("bad PPM header")
    w, h = (int(x) for x in parts[1].split())
    if int(parts[2]) != 255:
        raise ValueError("maxval not 255")
    px = parts[3]
    if len(px) < w * h * 3:
        raise ValueError("PPM pixel data truncated")
    return w, h, px[: w * h * 3]


class Dump:
    """One screendump: resolution, per-row foreground flags and counts."""

    def __init__(self, path, note, phase=""):
        self.path, self.note = path, note
        self.phase = phase      # "pre" | "win" | "post" | "final"
        self.w = self.h = 0
        self.px = b""           # full pixel data, kept for the PNG crop
        self.rows = []          # 1 if the row holds foreground pixels
        self.ok = False

    def load(self):
        data = open(self.path, "rb").read()
        self.w, self.h, px = parse_ppm(data)
        self.px = px
        tr = px.translate(TBL)
        rowlen = 3 * self.w
        self.rows = [1 if tr[y * rowlen:(y + 1) * rowlen].count(1) else 0
                     for y in range(self.h)]
        self.ok = True
        return self

    def text_rows(self, region=None):
        """Rows holding text, over all rows or the top half (the text area)."""
        if region is None:
            return sum(self.rows)
        return sum(self.rows[: region])

    @property
    def top_half_rows(self):
        return self.text_rows(self.h // 2)

    @property
    def mark_rows(self):
        """Text rows in the top eighth of the screen (the origin region).

        The firmware's EDK2 console sits in the middle of the screen and its
        logo in the bottom corner, so the origin region is pure black before
        the kernel; the kernel's screen-only `boot:` marks are the first text
        it ever draws, there. A dump with rows in this region after entry is
        the mark proof; the same rows on the 0x10 background are the boot log.
        """
        return self.text_rows(max(8, self.h // 8))

    def bg_kind(self):
        """Firmware (black 0,0,0) or kernel (0x10) background, sampled.

        The mark proof needs it: a pre-clear dump is black background with
        text, a post-clear dump is 0x10 background with the same kind of text,
        and only the former can contain the erased marks.
        """
        n = self.w * self.h
        stride = max(1, n * 3 // 4000)
        k = f = 0
        for i in range(0, len(self.px) - 2, stride):
            p = self.px[i:i + 3]
            if p == b"\x10\x10\x10":
                k += 1
            elif p == b"\x00\x00\x00":
                f += 1
        if k + f == 0:
            return "unknown"
        return "kernel" if k > 3 * f else "firmware"


class Shot:
    """A screendump taken over the monitor, with what it was for."""

    def __init__(self, note, phase=""):
        self.note, self.phase = note, phase
        self.t = 0.0
        self.dump = None

    def take(self, mon, outdir, name, stopped=False):
        path = os.path.join(outdir, name)
        if stopped:
            ok = mon.screendump_stopped(path)  # guest already frozen: no cont
        else:
            ok = mon.screendump(path)
        if not ok:
            return None
        d = Dump(path, self.note, self.phase)
        d.load()
        self.dump = d
        return d


INTEREST = ("bramble:", "acpi:", "pci:", "smp:", "memory", "ready in",
            "bramble-uefi:", "BdsDxe", "reset:", " login:", "Password:",
            " ok ", " FAIL ", "irq:", "self-test")


def echo(line):
    """Echo the lines that matter for the report; a dbg trace flood gets one line."""
    print(f"serial| {WBT.clip(line)}", flush=True)


def run_screen(stick, timeout, smp, keep_log, outdir):
    WBT.preflight()
    if not os.path.exists(stick):
        sys.exit(f"wyse-screen-test: no such stick image: {stick}")
    tmp = tempfile.mkdtemp(prefix="wyse-screen-")
    sock_path = os.path.join(tmp, "mon.sock")
    fd, vars_path = tempfile.mkstemp(suffix=".fd", prefix="wyse-vars-")
    os.close(fd)
    shutil.copyfile(VARS_FD, vars_path)
    cmd = [
        QEMU, "-machine", "q35", "-cpu", "max", "-m", "2G", "-smp", str(smp),
        "-display", "none", "-serial", "stdio", "-no-reboot",
        "-drive", f"if=pflash,format=raw,readonly=on,file={CODE_FD}",
        "-drive", f"if=pflash,format=raw,file={vars_path}",
        "-device", "qemu-xhci",
        "-drive", f"if=none,id=stick,format=raw,snapshot=on,file={stick}",
        "-device", "usb-storage,drive=stick,bootindex=0",
        "-vga", "std",
        "-monitor", f"unix:{sock_path},server,nowait",
    ]
    log = None
    if keep_log:
        log = open(keep_log, "w")
    try:
        proc = subprocess.Popen(cmd, stdin=subprocess.PIPE,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    except OSError as e:
        sys.exit(f"wyse-screen-test: cannot start {QEMU}: {e}")
    mon = Monitor(sock_path)

    why = f"timeout after {timeout:g} s"
    t0 = time.monotonic()
    t_pre = t_entry = t_console = want_final = None
    final_reason = None
    shots, final_shot = [], Shot("final", "final")
    dbg_seen = 0
    buf, settled = "", False

    win_done = False
    step_total = 0

    def do_shot(phase, note, stopped=False):
        s = Shot(note, phase)
        s.t = time.monotonic()
        d = s.take(mon, tmp, f"early{len(shots)}.ppm", stopped=stopped)
        shots.append(s)
        if d is not None:
            print(f"  shot {len(shots) - 1:<3} {d.phase:4} {d.note}: {d.mark_rows} "
                  f"origin rows / {d.text_rows()} total, {d.bg_kind()} background",
                  flush=True)
        return d

    def pre_shot(now):
        """Firmware phase: stop-shoot-resume, a few baseline shots."""
        if t_pre is None or now - t_pre > 8.0 or len(shots) >= 8:
            return
        if shots and now - shots[-1].t < 0.3:
            return
        if not mon.stop():
            return
        do_shot("pre", f"{now - t_pre:.2f}s after handoff", stopped=True)
        mon.cont()

    def win_scan():
        """Freeze the guest at entry and single-step it through the mark window.

        The mark is drawn a few thousand guest instructions after the entry
        line and erased by the console clear a few tens of thousands later -
        far too short to catch with plain wall-clock shots. This QEMU build
        has no usable single-step (no 'step' monitor command, and its gdb
        stub accepts a connection but never answers), so the walk runs on
        the monitor's stop/cont: stop freezes the guest at its next BQL
        yield - a microsecond-scale advance in guest time - and the entry
        to clear path is I/O-heavy (every mark character and every clear
        pixel is an MMIO write), so the guest takes many small quantized
        hops across the window. Each cycle: frozen screendump, cont, a
        short sleep (doubling from 2 ms), stop again. A dump on the
        firmware-black background with origin-region text rows is the
        mark proof.
        """
        nonlocal win_done, step_total
        t0 = time.monotonic()
        if not mon.stop():
            win_done = True
            print("  win  scan: could not stop the guest; mark not provable", flush=True)
            return
        sleep_ms = 2
        n = 0
        while time.monotonic() - t0 < EARLY_WINDOW_S and len(shots) < EARLY_SHOTS:
            n += 1
            d = do_shot("win", f"freeze {n} after entry", stopped=True)
            if d is None:
                time.sleep(0.05)
                continue
            if d.bg_kind() == "kernel":
                break  # the clear has landed; the previous dump is the proof
            mon.cont()
            time.sleep(sleep_ms / 1000.0)
            if not mon.stop():
                break
            sleep_ms = min(sleep_ms * 2, 500)
        mon.cont()
        win_done = True
        step_total = n
        print(f"  win  scan done: {n} frozen dumps across the entry window, guest resumed",
              flush=True)

    try:
        deadline = t0 + timeout
        while True:
            now = time.monotonic()
            if want_final is not None:
                if now >= want_final:
                    break
            elif t_entry is not None and now - t_entry > EARLY_WINDOW_S:
                pass  # early window closed; keep waiting for a final trigger
            if t_console is not None and final_reason is None and t_entry is not None \
                    and now - t_console > FALLBACK_AFTER_CONSOLE_S:
                final_reason = "fallback"
                want_final = now + 0.5
            if now >= deadline:
                break
            ready, _, _ = select.select([proc.stdout], [], [], 0.2)
            if want_final is None and t_pre is not None and not win_done:
                if t_entry is not None:
                    win_scan()
                else:
                    pre_shot(time.monotonic())
            if not ready:
                continue
            chunk = os.read(proc.stdout.fileno(), 65536)
            if not chunk:
                why = f"QEMU exited with status {proc.poll()} before the final dump"
                break
            buf += chunk.decode(errors="replace")
            while "\n" in buf:
                line, buf = buf.split("\n", 1)
                line = ANSI.sub("", line).rstrip("\r")
                if line.startswith("dbg"):
                    if dbg_seen < 5:
                        dbg_seen += 1
                        echo(line)
                    elif dbg_seen == 5:
                        print("serial| ... (dbg trace continues)", flush=True)
                    dbg_seen += 1
                    continue
                if any(line.startswith(p) or p in line for p in INTEREST):
                    echo(line)
                if log:
                    log.write(line + "\n")
                    log.flush()
                if t_pre is None and line.startswith(HANDOFF):
                    t_pre = time.monotonic()
                if t_entry is None and line.startswith(ENTRY):
                    t_entry = time.monotonic()
                    # freeze as soon as the chunk with the entry line is out of
                    # the pipe: the next monitor stop lands a handful of guest
                    # instructions later, before the marks are drawn
                    if not win_done:
                        win_scan()
                if t_console is None and line.startswith(CONSOLE):
                    t_console = time.monotonic()
                if final_reason is None and LOGIN in line:
                    final_reason = "login"
                    want_final = time.monotonic() + 0.5
                elif final_reason is None and line.startswith(READY):
                    final_reason = "ready"
                    want_final = time.monotonic() + 0.5
        # the loop ended: take the final dump while QEMU is still alive -
        # after the terminate in the finally block the monitor is gone
        if final_reason is None:
            final_reason = "never"
        for _ in range(3):  # one can be unlucky against the keyboard spin
            if final_shot.take(mon, tmp, "final.ppm") is not None:
                break
            time.sleep(0.3)
        # The text console must still own the screen 10 s later: with the
        # desktop serving but not presented, nothing may have covered it.
        late_shot = Shot("late", "10 s after " + final_reason)
        time.sleep(10.0)
        for _ in range(3):
            if late_shot.take(mon, tmp, "late.ppm") is not None:
                break
            time.sleep(0.3)
    finally:
        WBT.terminate(proc)
        if log and buf.strip():
            log.write(ANSI.sub("", buf).rstrip("\r") + "\n")
            log.flush()
        if log:
            log.close()

    if buf.strip():
        print(f"serial| (tail) {ANSI.sub('', buf).rstrip()[:100]}", flush=True)
    d = final_shot.dump
    if d is not None:
        print(f"  final ({final_reason}): {d.top_half_rows} text rows in the top half, "
              f"{d.bg_kind()} background", flush=True)
    else:
        print(f"  final ({final_reason}): screendump failed")
    ld = late_shot.dump
    late_ok = ld is not None and ld.ok and ld.top_half_rows > MIN_TEXT_ROWS
    if ld is not None and ld.ok:
        print(f"  console {'PASS' if late_ok else 'COVERED'}: {ld.top_half_rows} text rows "
              f"in the top half 10 s after {final_reason} (want > {MIN_TEXT_ROWS})", flush=True)
    else:
        print("  console MISSING: the late screendump failed", flush=True)

    # Evidence PNGs: a top-left crop of the best mark dump (falling back to
    # the fullest early dump) and of the final one.
    evidence = []
    mark_dumps = [s.dump for s in shots if s.dump and s.dump.phase == "win"
                  and s.dump.bg_kind() == "firmware"
                  and s.dump.mark_rows >= EARLY_MARK_ROWS]
    best = max(mark_dumps, key=lambda x: x.mark_rows, default=None) \
        or max((s.dump for s in shots if s.dump), key=lambda x: x.text_rows(), default=None)
    for name, dump in (("marks", best), ("boot-log", d)):
        if dump is None or not dump.ok:
            continue
        png = os.path.join(outdir, f"wyse-screen-{name}.png")
        w2, h2 = dump.w // 2, dump.h // 2
        crop = bytearray()
        for y in range(h2):
            crop += dump.px[y * 3 * dump.w:(y + 1) * 3 * dump.w][: 3 * w2]
        write_png(png, w2, h2, bytes(crop))
        print(f"  png   {png}  ({verify_with_sips(png)})")
        evidence.append(png)
    if keep_log:
        shutil.copyfile(os.path.join(tmp, "final.ppm"), os.path.join(outdir, "final.ppm")) \
            if os.path.exists(os.path.join(tmp, "final.ppm")) else None

    mark_ok, log_ok, mark_rows, log_rows, pre_max = judge([s.dump for s in shots], d)
    print(f"  mark   {'PASS' if mark_ok else 'MISSING'}: {mark_rows} rows in the "
          f"pre-clear window ({len([s for s in shots if s.dump])} dumps, want >= {EARLY_MARK_ROWS})")
    print(f"  pre    baseline: {pre_max} rows of firmware text before the kernel "
          f"(context only, not the proof)")
    print(f"  screen {'PASS' if log_ok else 'MISSING'}: {log_rows} text rows in the "
          f"top half at {final_reason} (want > {MIN_TEXT_ROWS})")
    if not d:
        print(f"  {why}")
    verdict = "PASS" if (mark_ok and log_ok and late_ok) else "FAIL"
    print(f"{verdict}: the boot screen is {('proven drawn: marks + boot log + console still up') if verdict == 'PASS' else 'not fully proven'}")
    return 0 if verdict == "PASS" else 1


def judge(early, final):
    """Verdicts shared by the live run and the selftest.

    early: list of Dump (may be empty or None entries for failed shots);
    final: the Dump at the end of the boot, or None.
    Returns (mark_ok, log_ok, mark_rows, log_rows)."""
    # Only a black-background dump can predate the kernel's clear: after it,
    # the screen is the kernel's 0x10 background, so a text dump there is the
    # boot log, not the marks, however early the shot landed.
    # The mark proof needs a window-phase shot (between the kernel entry and
    # the console clear) on a firmware-black background, with text in the
    # origin region: pre-entry shots show the firmware's own console (which
    # sits in the middle of the screen), a pre-mark window shot shows that
    # too, and post-clear shots show the boot log on the 0x10 background.
    win_marks = [d.mark_rows for d in early
                 if d is not None and d.ok and d.phase == "win"
                 and d.bg_kind() == "firmware"]
    mark_ok = any(r >= EARLY_MARK_ROWS for r in win_marks)
    mark_rows = max(win_marks) if win_marks else 0
    pre_rows = [d.text_rows() for d in early
                if d is not None and d.ok and d.phase == "pre"
                and d.bg_kind() == "firmware"]
    pre_max = max(pre_rows) if pre_rows else 0
    log_rows = final.top_half_rows if (final is not None and final.ok) else 0
    log_ok = log_rows > MIN_TEXT_ROWS
    return mark_ok, log_ok, mark_rows, log_rows, pre_max


def make_ppm(w, h, fill, rects=()):
    """Canned P6 PPM: a fill colour, plus bright rectangles as text stand-ins."""
    px = bytearray(w * h * 3)
    for i in range(w * h):
        px[i * 3:i * 3 + 3] = bytes(fill)
    for x0, y0, x1, y1, colour in rects:
        for y in range(y0, y1):
            for x in range(x0, x1):
                px[(y * w + x) * 3:(y * w + x) * 3 + 3] = bytes(colour)
    return b"P6\n%d %d\n255\n" % (w, h) + bytes(px)


def dump_from_bytes(data, note="canned"):
    fd, path = tempfile.mkstemp(suffix=".ppm", prefix="screen-selftest-")
    with os.fdopen(fd, "wb") as f:
        f.write(data)
    return Dump(path, note).load()


def selftest():
    ok = True

    def check(name, got, want):
        nonlocal ok
        if got != want:
            ok = False
            print(f"selftest: {name}: FAIL ({got}, want {want})")
        else:
            print(f"selftest: {name}: ok")

    # A blank screen: the kernel's cleared background, nothing drawn.
    blank = dump_from_bytes(make_ppm(160, 100, (16, 16, 16)))
    check("blank screen: resolution", (blank.w, blank.h), (160, 100))
    check("blank screen: no text rows", blank.text_rows(), 0)
    check("blank screen: background", blank.bg_kind(), "kernel")

    # A screen with the boot log: twelve rows of glyphs near the top.
    text = dump_from_bytes(make_ppm(
        160, 100, (16, 16, 16),
        [(4, y, 44, y + 1, (208, 208, 208)) for y in range(2, 14)]))
    check("text screen: rows with glyphs", text.text_rows(), 12)
    check("text screen: top-half rows", text.top_half_rows, 12)
    check("text screen: background", text.bg_kind(), "kernel")

    # The pre-clear screen, geometry matching the real one: the EDK2 console
    # block sits in the middle of the screen (origin region black), and the
    # kernel's marks are the first text at the origin.
    def canned(rows, phase, bg=(0, 0, 0)):
        d = dump_from_bytes(make_ppm(
            160, 100, bg, [(4, r, 60, r + 1, (208, 208, 208)) for r in rows]))
        d.phase = phase
        return d

    mid = [40, 41, 42, 43]           # the EDK2 block, out of the origin region
    origin = [2, 3, 4, 5]            # the kernel marks, in the origin region
    marks = canned(origin + mid, "win")
    pre = canned(mid, "pre")
    winpre = canned(mid, "win")      # a window shot before the marks are drawn
    check("marks screen: origin rows", marks.mark_rows, 4)
    check("marks screen: background", marks.bg_kind(), "firmware")
    check("pre screen: origin rows", pre.mark_rows, 0)

    # Verdicts. The origin-region rows on the 0x10 background are the boot
    # log after the clear, not the marks, so they must not pass the mark
    # check; neither does a pre-entry shot (firmware text only) nor a window
    # shot that landed before the marks were drawn.
    check("verdict: marks + log", judge([marks], text), (True, True, 4, 12, 0))
    check("verdict: post-clear dump is not a mark",
          judge([text], text), (False, True, 0, 12, 0))
    check("verdict: blank final fails the log check",
          judge([marks], blank), (True, False, 4, 0, 0))
    check("verdict: pre shot is not mark proof",
          judge([pre], text), (False, True, 0, 12, 4))
    check("verdict: window shot before the marks is not proof",
          judge([winpre], text), (False, True, 0, 12, 0))
    check("verdict: mixed pre and mark shots",
          judge([pre, marks], text), (True, True, 4, 12, 4))
    check("verdict: no early shot at all", judge([], blank), (False, False, 0, 0, 0))
    check("verdict: no final dump", judge([marks], None), (True, False, 4, 0, 0))

    # The PPM parser rejects a non-P6 file.
    try:
        parse_ppm(b"P5\n2 2\n255\n\x00\x00")
        check("parser rejects P5", "accepted", "rejected")
    except ValueError:
        print("selftest: parser rejects P5: ok")

    # The PNG evidence writer round-trips a small crop.
    png = os.path.join(tempfile.mkdtemp(prefix="screen-selftest-"), "crop.png")
    crop = make_ppm(4, 2, (0, 0, 0), [(0, 0, 4, 2, (208, 208, 208))])
    _, _, px = parse_ppm(crop)
    write_png(png, 4, 2, px)
    head = open(png, "rb").read(24)
    check("png signature", head[:8], b"\x89PNG\r\n\x1a\n")
    check("png dimensions", struct.unpack(">II", head[16:24]), (4, 2))
    print(f"selftest: png via sips: {verify_with_sips(png)}")
    print(f"selftest: {'PASS' if ok else 'FAIL'}")
    return 0 if ok else 1


def main():
    ap = argparse.ArgumentParser(
        description="Prove the boot messages are drawn on the firmware's screen, not only on the serial port.")
    ap.add_argument("stick", nargs="?", help="the USB stick image to boot")
    ap.add_argument("--timeout", type=float, default=180.0, help="seconds for the whole boot (default 180)")
    ap.add_argument("--smp", type=int, default=4, help="SMP cores for QEMU (default 4)")
    ap.add_argument("--keep-log", metavar="FILE", help="write the serial transcript to FILE")
    ap.add_argument("--outdir", metavar="DIR",
                    help="where the PNG evidence and the final PPM go (default build/wyse/screen)")
    ap.add_argument("--selftest", action="store_true", help="run the pixel analysis on canned PPM data")
    args = ap.parse_args()
    if args.selftest:
        sys.exit(selftest())
    if not args.stick:
        ap.error("STICK.img is required unless --selftest is given")
    outdir = args.outdir or os.path.join("build", "wyse", "screen")
    os.makedirs(outdir, exist_ok=True)
    sys.exit(run_screen(args.stick, args.timeout, args.smp, args.keep_log, outdir))


if __name__ == "__main__":
    main()
