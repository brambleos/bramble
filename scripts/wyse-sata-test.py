#!/usr/bin/env python3
"""Boot the Wyse build in QEMU with a SATA disk on q35's built-in AHCI (ICH9)
and check the Stage 2 SATA goal lines.

Usage: python3 -I scripts/wyse-sata-test.py STICK.img [--timeout S] [--keep-log FILE]
       python3 -I scripts/wyse-sata-test.py --selftest

The disk image is created here, in a temporary file, unless --image names an
existing one. It is 256 MiB of zeros with one marker: sector 0 starts with
"BRMT". That marker is the guard the kernel checks before it writes anything:
the driver runs its scratch write/read-back only when sector 0 says the disk is
the test image, so a real M.2 SATA drive, an eMMC or a user's stick is never
written to by a boot.

The controller is q35's own AHCI function (00:1f.2, 8086:2922), the disk is a
raw image behind ide-hd on bus ide.0. The stick boots over USB as in
scripts/wyse-boot-test.py; the Stage 1 goal lines are checked as well, so this
one run proves both.

Exit 0 only when every check passes and no fatal line was seen.
"""

import argparse
import os
import re
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import time

QEMU = "qemu-system-x86_64"
CODE_FD = "/opt/homebrew/share/qemu/edk2-x86_64-code.fd"
VARS_FD = "/opt/homebrew/share/qemu/edk2-i386-vars.fd"

ANSI = re.compile(r"\x1b\[[0-9;?]*[a-zA-Z=]")

MARKER = b"BRMT"
IMAGE_BYTES = 256 << 20

# The SATA lines the kernel prints, and what each proves.
AHCI_RE = re.compile(r"^sata: [0-9a-f]{4}:[0-9a-f]{4} AHCI at ([0-9a-f]{2}:[0-9a-f]{2}\.[0-7])")
MODEL_RE = re.compile(r'^sata: sata\d+ port \d+: "(.*?)", ([\d.,]+ [KMG]?B) \(([\d,]+) sectors of (\d+) bytes\)')
SCRATCH_RE = re.compile(r"^sata: (sata\d+): scratch write/read-back on sector (\d+) passed")
SKIP_RE = re.compile(r"^sata: (sata\d+): scratch check skipped")

# Stage 1 lines the boot must still produce.
ENTRY_RE = re.compile(r"^bramble: x86_64 entry")
SMP_RE = re.compile(r"smp: (\d+) of (\d+) cores online")
READY_RE = re.compile(r"^ready in (\d+) us")

FATALS = [
    ("panic", re.compile(r"panic")),
    ("self-test FAILED", re.compile(r"self-test FAILED")),
    ("fault", re.compile(r"triple fault|double fault", re.I)),
    ("firmware exception", re.compile(r"X64 Exception Type")),
    ("firmware boot failure", re.compile(r"BdsDxe: failed to load Boot0001")),
]

CHECKS = [
    "kernel entry",
    "smp cores online",
    "AHCI controller found",
    "disk model and capacity",
    "guarded scratch write/read-back",
    "ready in N us",
]


def clip(line, width=78):
    line = line.strip()
    return line if len(line) <= width else line[: width - 3] + "..."


class Checker:
    def __init__(self, expect_cores=4):
        self.expect_cores = expect_cores
        self.found = [None] * len(CHECKS)
        self.notes = [None] * len(CHECKS)
        self.fatal = None
        self.ready_us = None
        self.done = None
        self.sata_lines = []

    def feed(self, line):
        m = ENTRY_RE.search(line)
        if m:
            self.found[0] = line
        m = SMP_RE.search(line)
        if m:
            if int(m.group(2)) == self.expect_cores and int(m.group(1)) == self.expect_cores:
                self.found[1] = line
            else:
                self.notes[1] = f"expected {self.expect_cores} of {self.expect_cores}"
        m = AHCI_RE.search(line)
        if m:
            self.found[2] = line
            self.sata_lines.append(line)
        m = MODEL_RE.search(line)
        if m:
            self.found[3] = line
            self.sata_lines.append(line)
        m = SCRATCH_RE.search(line)
        if m:
            self.found[4] = line
        m = SKIP_RE.search(line)
        if m and self.found[4] is None:
            self.notes[4] = line
        m = READY_RE.search(line)
        if m:
            self.ready_us = int(m.group(1))
            self.found[5] = line
        for reason, rx in FATALS:
            if rx.search(line):
                self.fatal = (reason, line)
                self.done = "FAIL"
                return self.done
        if all(f is not None for f in self.found):
            self.done = "PASS"
            return self.done
        return None

    def finish(self):
        if self.done is None:
            self.done = "PASS" if all(f is not None for f in self.found) else "FAIL"
        return self.done

    def missing(self):
        return [i + 1 for i, f in enumerate(self.found) if f is None]

    def rows(self):
        out = []
        for i, name in enumerate(CHECKS):
            if self.found[i] is None:
                out.append((f"{i + 1}. {name}", "MISSING", self.notes[i] or "no matching line"))
            else:
                out.append((f"{i + 1}. {name}", "found", clip(self.found[i])))
        return out


def run_transcript(lines, expect_cores=4):
    c = Checker(expect_cores)
    for line in lines:
        c.feed(line)
    c.finish()
    return c


def make_image(path, bytes_=IMAGE_BYTES):
    """A sparse test image whose first sector says it is ours to write to."""
    with open(path, "wb") as f:
        f.truncate(bytes_)
        f.seek(0)
        f.write(MARKER)
        # A little more of sector 0, so the marker is not the only content.
        f.write(b"BRAMBLE SATA TEST IMAGE - safe to overwrite\n")


def terminate(proc):
    if proc.poll() is not None:
        return
    proc.send_signal(signal.SIGTERM)
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait()


def preflight():
    if shutil.which(QEMU) is None:
        sys.exit(f"wyse-sata-test: {QEMU} not found on PATH")
    if not os.path.exists(CODE_FD) or not os.path.exists(VARS_FD):
        sys.exit(f"wyse-sata-test: EDK2 firmware missing under {os.path.dirname(CODE_FD)}")
    r = subprocess.run([QEMU, "-device", "help"], capture_output=True, text=True)
    for device in ("qemu-xhci", "usb-storage", "ide-hd"):
        if f'"{device}"' not in r.stdout:
            sys.exit(f"wyse-sata-test: {QEMU} has no {device} device")


def run_boot(stick, image, timeout, keep_log):
    preflight()
    if not os.path.exists(stick):
        sys.exit(f"wyse-sata-test: no such stick image: {stick}")
    fd, vars_path = tempfile.mkstemp(suffix=".fd", prefix="wyse-vars-")
    os.close(fd)
    shutil.copyfile(VARS_FD, vars_path)
    cmd = [
        QEMU, "-machine", "q35", "-cpu", "max", "-m", "2G", "-smp", "4",
        "-display", "none", "-serial", "stdio", "-no-reboot",
        "-drive", f"if=pflash,format=raw,readonly=on,file={CODE_FD}",
        "-drive", f"if=pflash,format=raw,file={vars_path}",
        "-device", "qemu-xhci",
        "-drive", f"if=none,id=stick,format=raw,snapshot=on,file={stick}",
        "-device", "usb-storage,drive=stick,bootindex=0",
        # The SATA disk: q35's ICH9 AHCI at 00:1f.2, one raw image on ide.0.
        "-drive", f"if=none,id=sata0,format=raw,snapshot=on,file={image}",
        "-device", "ide-hd,drive=sata0,bus=ide.0",
        "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
    ]
    log = None
    if keep_log:
        try:
            log = open(keep_log, "w")
        except OSError as e:
            os.unlink(vars_path)
            sys.exit(f"wyse-sata-test: cannot write {keep_log}: {e}")
    try:
        proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    except OSError as e:
        os.unlink(vars_path)
        if log:
            log.close()
        sys.exit(f"wyse-sata-test: cannot start {QEMU}: {e}")

    checker = Checker(4)
    buf = ""
    why = f"timeout after {timeout:g} s"

    def handle(line):
        line = ANSI.sub("", line).rstrip("\r")
        print(f"serial| {line}", flush=True)
        if log:
            log.write(line + "\n")
            log.flush()
        return checker.feed(line)

    try:
        deadline = time.monotonic() + timeout
        while True:
            left = deadline - time.monotonic()
            if left <= 0:
                break
            ready, _, _ = select.select([proc.stdout], [], [], left)
            if not ready:
                continue
            chunk = os.read(proc.stdout.fileno(), 65536)
            if not chunk:
                why = f"QEMU exited with status {proc.poll()} before PASS"
                break
            buf += chunk.decode(errors="replace")
            while "\n" in buf:
                line, buf = buf.split("\n", 1)
                if handle(line) is not None:
                    break
            if checker.done is not None:
                break
        if buf:
            handle(buf)
    finally:
        terminate(proc)
        try:
            proc.stdin.close()
        except (OSError, ValueError):
            pass
        if log:
            log.close()
        os.unlink(vars_path)

    verdict = checker.finish()
    print()
    for name, state, detail in checker.rows():
        print(f"  {name:<32} {state:<8} {detail}")
    if checker.fatal:
        reason, line = checker.fatal
        print(f"  fatal ({reason}): {clip(line)}")
    elif verdict == "FAIL":
        print(f"  {why}")
    if verdict == "PASS":
        print("PASS: AHCI up, the disk registered, the guarded scratch check passed")
        return 0
    print(f"FAIL: {len(checker.missing())} of {len(CHECKS)} checks missing: {', '.join(map(str, checker.missing()))}")
    return 1


PASSING = [
    "bramble: x86_64 entry",
    "smp: 4 of 4 cores online, 3 running apps",
    "sata: 8086:2922 AHCI at 00:1f.2, ABAR 0xfe880000 8 KiB, MSI, vector 0x21 on core 1, 32 command slots",
    'sata: sata0 port 0: "QEMU HARDDISK", 256.0 MB (500000 sectors of 512 bytes), NCQ queued commands',
    "sata: sata0: scratch write/read-back on sector 499999 passed (guard: \"BRMT\" marker in sector 0), queued read matched, 12 interrupts, 3 queued completions by interrupt",
    "ready in 4217 us",
]

SKIPPED = PASSING[:4] + ['sata: sata0: scratch check skipped (sector 0 does not hold the "BRMT" test-image marker)'] + PASSING[5:]

PANIC = PASSING[:2] + ["panic: page fault at 00000000DEADBEEF"]


def selftest():
    cases = [
        ("full passing transcript", PASSING, "PASS", [], None),
        ("scratch check skipped by the guard", SKIPPED, "FAIL", [5], None),
        ("panic stops the boot", PANIC, "FAIL", [3, 4, 5, 6], "panic"),
        ("empty transcript", [], "FAIL", [1, 2, 3, 4, 5, 6], None),
    ]
    ok = True
    for name, lines, verdict, missing, fatal in cases:
        c = run_transcript(lines)
        problems = []
        if c.done != verdict:
            problems.append(f"verdict {c.done}, want {verdict}")
        if c.missing() != missing:
            problems.append(f"missing {c.missing()}, want {missing}")
        got_fatal = c.fatal[0] if c.fatal else None
        if got_fatal != fatal:
            problems.append(f"fatal {got_fatal}, want {fatal}")
        if problems:
            ok = False
            print(f"selftest: {name}: FAIL ({'; '.join(problems)})")
        else:
            print(f"selftest: {name}: ok")
    print(f"selftest: {'PASS' if ok else 'FAIL'}")
    return 0 if ok else 1


def main():
    ap = argparse.ArgumentParser(description="Boot a Wyse stick in QEMU with a SATA disk and check the SATA goal lines.")
    ap.add_argument("stick", nargs="?", help="the USB stick image to boot")
    ap.add_argument("--timeout", type=float, default=180.0, help="seconds to wait for the boot (default 180)")
    ap.add_argument("--keep-log", metavar="FILE", help="write the serial transcript to FILE")
    ap.add_argument("--image", metavar="FILE", help="use an existing disk image instead of a fresh test image")
    ap.add_argument("--selftest", action="store_true", help="run the checker against canned transcripts")
    args = ap.parse_args()
    if args.selftest:
        return selftest()
    if not args.stick:
        ap.error("a stick image is required unless --selftest is given")
    if args.image:
        image = args.image
    else:
        fd, image = tempfile.mkstemp(suffix=".img", prefix="sata-test-")
        os.close(fd)
        make_image(image)
        print(f"wyse-sata-test: test image {image} ({IMAGE_BYTES >> 20} MiB, \"BRMT\" marker in sector 0)")
    try:
        return run_boot(args.stick, image, args.timeout, args.keep_log)
    finally:
        if not args.image:
            os.unlink(image)


if __name__ == "__main__":
    sys.exit(main())
