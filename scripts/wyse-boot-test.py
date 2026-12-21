#!/usr/bin/env python3
"""Boot the Wyse USB stick image in QEMU and check the stage 1 goal lines.

Usage: python3 -I scripts/wyse-boot-test.py STICK.img [--timeout S] [--smp N]
       [--expect-cores N] [--keep-log FILE]
       python3 -I scripts/wyse-boot-test.py --selftest

Boots STICK.img the way the Dell Wyse 5070 would: q35 with EDK2/OVMF on the
serial port, the stick as a USB mass storage device with bootindex 0 and
snapshot=on so the image is never written. Reads the serial output line by
line, echoes it, and checks the stage 1 goal lines (kernel entry, board or
processor, memory, SMP cores, self-tests, ready time). Exits 0 only when
every check is found and no fatal line was seen.

--login types root/root at the login prompt, and each --send CMD is typed at
the shell prompt once the login is in. The kernel's prompts are not newline
terminated ("bramble login: ", "Password: ", "root@bramble:~# "), so the
talk is matched on the raw stream with a mark, never on complete lines;
--selftest covers that path against a canned stream.

--selftest runs the checker and the talk machine against canned transcripts
without QEMU and asserts the verdicts.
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

# Firmware console output carries ANSI escapes; strip them before matching
# and echoing so the goal-line regexes see plain text.
# QEMU's user-mode networking hands out 10.0.2.15 by default; the check looks for
# the address the kernel printed, and asking for it by name keeps the two honest.
DHCP_LEASE = "10.0.2.15"
NIC_MAC = "52:54:00:12:34:56"

ANSI = re.compile(r"\x1b\[[0-9;?]*[a-zA-Z=]")

ENTRY_RE = re.compile(r"^bramble: x86_64 entry")
# The board/processor line must name the platform (Wyse, QEMU or Intel) and
# carry a board/cpu/processor marker; the marker is the loose half of the
# check because the exact line format is still in flux in stage 1.
BOARD_RE = re.compile(r"board|cpu|processor", re.I)
PLATFORM_RE = re.compile(r"Wyse|QEMU|Intel")
MEM_RE = re.compile(r"memory|MiB", re.I)
SMP_RE = re.compile(r"smp: (\d+) of (\d+) cores online")
# Stage 2 step 1: the bus is enumerated and the summary line names the counts.
# The line is printed by `pci::Tally::write` (src/pci.rs) and carries the
# functions per device class, how many have no interrupt route at all, and how
# many memory BARs were left without an address.
# The line ends with whatever the printers of it have added since it was
# written - ", claimed N" today - so the match stops at the last field the check
# cares about rather than anchoring on the end.
PCI_RE = re.compile(r"^pci: (\d+) functions: (.*), no irq (\d+), BARs unassigned (\d+)")
FAIL_LINE_RE = re.compile(r"^\s*FAIL\s")
OK_LINE_RE = re.compile(r"^\s*ok\s")
READY_RE = re.compile(r"^ready in (\d+) us")

# A fatal line ends the boot: nothing after it can produce a goal line. The
# first three are the task's list; the last two were added during bring-up
# because both mean the boot is dead and waiting for the deadline only
# wastes time (observed on the real QEMU run):
#   - the EDK2 exception dump after a #GP or similar firmware crash
#   - BdsDxe giving up on the stick's boot option (fresh vars per run, so
#     Boot0001 is always the stick; failure means fallback to the shell)
FATALS = [
    ("panic", re.compile(r"panic")),
    ("self-test FAILED", re.compile(r"self-test FAILED")),
    ("fault", re.compile(r"triple fault|double fault", re.I)),
    ("firmware exception", re.compile(r"X64 Exception Type")),
    ("firmware boot failure", re.compile(r"BdsDxe: failed to load Boot0001")),
]

CHECK_NAMES = [
    "kernel entry",
    "board/processor",
    "memory",
    "smp cores online",
    "self-tests",
    "ready in N us",
    "pci summary",
]


def clip(line, width=72):
    line = line.strip()
    return line if len(line) <= width else line[: width - 3] + "..."


class Checker:
    """Feed serial lines in order; the live runner and the selftest share it.

    feed() returns "fatal", "pass" or None. Once done is set no further line
    can change the verdict, mirroring the runner stopping at the first
    fatal line or at the moment every check is found.
    """

    def __init__(self, expect_cores):
        self.expect_cores = expect_cores
        self.found = [None] * len(CHECK_NAMES)
        self.notes = [""] * len(CHECK_NAMES)
        self.ok_line = None
        self.fail_seen = None
        self.fatal = None
        self.ready_us = None
        self.done = None

    def feed(self, line):
        if self.done is not None:
            return None
        for reason, rx in FATALS:
            if rx.search(line):
                self.fatal = (reason, line)
                self.done = "FAIL"
                return "fatal"
        self._match(line)
        if all(f is not None for f in self.found):
            self.done = "PASS"
            return "pass"
        return None

    def _match(self, line):
        f = self.found
        if f[0] is None and ENTRY_RE.match(line):
            f[0] = line
        if f[1] is None and BOARD_RE.search(line) and PLATFORM_RE.search(line):
            f[1] = line
        if f[2] is None and MEM_RE.search(line):
            f[2] = line
        if f[3] is None:
            m = SMP_RE.search(line)
            if m:
                if int(m.group(1)) == self.expect_cores:
                    f[3] = line
                else:
                    self.notes[3] = f"matched {m.group(0)!r} but expected {self.expect_cores} cores"
        # Check 5 spans the whole transcript: an ok line with no FAIL line
        # anywhere. Recomputed per line so a late FAIL revokes an earlier ok.
        if self.fail_seen is None and FAIL_LINE_RE.match(line):
            self.fail_seen = line
        if self.ok_line is None and OK_LINE_RE.match(line):
            self.ok_line = line
        f[4] = self.ok_line if self.ok_line is not None and self.fail_seen is None else None
        if self.ready_us is None:
            m = READY_RE.match(line)
            if m:
                self.ready_us = int(m.group(1))
                f[5] = line
        if f[6] is None:
            m = PCI_RE.match(line)
            if m:
                # The line counts as found only when the bus is populated and every
                # memory BAR has an address: a function with nothing to reach is a
                # driver that prints a refusal later, and the gate should say so
                # here. The no-irq count is reported on the line itself and is not
                # a failure - a host bridge has no business interrupting.
                bad = []
                if int(m.group(1)) == 0:
                    bad.append("no function found")
                if int(m.group(4)) != 0:
                    bad.append(f"{m.group(4)} memory BARs left without an address")
                if bad:
                    self.notes[6] = "; ".join(bad)
                else:
                    f[6] = line

    def finish(self):
        if self.done is None:
            self.done = "FAIL"
        return self.done

    def missing(self):
        return [i + 1 for i, f in enumerate(self.found) if f is None]

    def rows(self):
        out = []
        for i, name in enumerate(CHECK_NAMES):
            if self.found[i] is None:
                why = self.notes[i] or "no matching line"
                out.append((f"{i + 1}. {name}", "MISSING", why))
            else:
                out.append((f"{i + 1}. {name}", "found", clip(self.found[i])))
        return out


def run_transcript(lines, expect_cores=4):
    """Feed a whole transcript; returns the checker (for the selftest)."""
    c = Checker(expect_cores)
    for line in lines:
        c.feed(line)
    c.finish()
    return c


# The shell's prompt renders "root@bramble:<path># ", with "~" only under the
# home directory - so a trigger of plain "~# " fires at home and nowhere else,
# and a command typed after a `cd` elsewhere is never sent (the harness waits
# for a prompt that is no longer printed). This matches the prompt by its
# whole shape instead: user@host, any path, then "# "; a plain string such as
# "root@bramble:" elsewhere in output does not match, because the "# " is
# required. Talk accepts this compiled bytes regex as a trigger.
PROMPT = re.compile(rb"root@bramble:[^\r\n]*?# ")


class Talk:
    """Keystroke delivery for --login/--send, against the RAW serial stream.

    The kernel's prompts are not newline-terminated - "bramble login: ",
    "Password: " and "root@bramble:~# " are printed and then the kernel waits
    for input on the same line - so a trigger looked for in complete lines
    never fires: the line is only completed by the echo of what is typed at
    it. This matches the trigger in the raw stream instead and walks the
    stream with a mark: each trigger is searched only after the previous
    one, so the echo of a typed command cannot re-trigger the prompt it was
    typed at, and a trigger split across two reads is still found. A trigger
    is a plain str/bytes (found with bytes.find), or a compiled bytes regex
    (matched with re.search; the mark moves to the end of its match).
    """

    def __init__(self, steps, write):
        self.steps = [(t.encode() if isinstance(t, str) else t,
                       x.encode() if isinstance(x, str) else x) for t, x in steps]
        self.write = write        # fn(bytes): one write per step, in order
        self.mark = 0             # search offset in buf, after the last trigger
        self.i = 0
        self.buf = b""
        self.written = []

    @property
    def finished(self):
        return self.i >= len(self.steps)

    def feed(self, chunk):
        self.buf += chunk
        while not self.finished:
            trigger, text = self.steps[self.i]
            if isinstance(trigger, re.Pattern):
                m = trigger.search(self.buf, self.mark)
                if m is None:
                    break
                self.mark = m.end()
            else:
                pos = self.buf.find(trigger, self.mark)
                if pos < 0:
                    break
                self.mark = pos + len(trigger)
            self.written.append(text)
            self.write(text)
            self.i += 1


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
    """Check the emulator and firmware are usable; exit 2 with a clear message."""
    if shutil.which(QEMU) is None:
        sys.exit(f"wyse-boot-test: {QEMU} not found on PATH")
    if not os.path.exists(CODE_FD) or not os.path.exists(VARS_FD):
        sys.exit(f"wyse-boot-test: EDK2 firmware missing under {os.path.dirname(CODE_FD)}")
    r = subprocess.run([QEMU, "-device", "help"], capture_output=True, text=True)
    for device in ("qemu-xhci", "usb-storage"):
        if f'"{device}"' not in r.stdout:
            sys.exit(f"wyse-boot-test: {QEMU} has no {device} device; cannot boot the stick")


def run_boot(stick, timeout, smp, expect_cores, keep_log, nic="none", linger=0.0, login=False, send=()):
    preflight()
    if not os.path.exists(stick):
        sys.exit(f"wyse-boot-test: no such stick image: {stick}")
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
        "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
    ]
    # QEMU emulates no RTL8111, so the NIC for the sim is virtio-net-pci: the
    # driver is a real PCI one, the vectors are real MSI-X ones, and the user
    # mode stack answers DHCP at 10.0.2.15. Off by default, because every other
    # agent's run must keep seeing the machine this test was written for.
    if nic == "virtio":
        cmd += ["-netdev", f"user,id=n0,dhcpstart={DHCP_LEASE}", "-device", f"virtio-net-pci,netdev=n0,mac={NIC_MAC}"]
    log = None
    if keep_log:
        try:
            log = open(keep_log, "w")
        except OSError as e:
            os.unlink(vars_path)
            sys.exit(f"wyse-boot-test: cannot write {keep_log}: {e}")
    try:
        proc = subprocess.Popen(
            cmd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )
    except OSError as e:
        os.unlink(vars_path)
        if log:
            log.close()
        sys.exit(f"wyse-boot-test: cannot start {QEMU}: {e}")

    checker = Checker(expect_cores)
    buf = ""
    # Talking to the login prompt, when asked: the serial line is a console like
    # any other, and a network that is only proved up to `bramble login:` is proved
    # up to the point where nothing polls it any more (see the note on --linger).
    # What to type, and what in the stream has to appear before it is typed:
    # the login name at the login prompt, the password at its prompt, then the
    # commands in order at a root shell. The prompts are not newline terminated,
    # so the talk runs on the raw stream (Talk), not on the split lines below.
    talk = None
    if login:
        steps = [("login: ", "root\n"), ("Password: ", "root\n")]
        steps += [(PROMPT, line + "\n") for line in send]
        talk = Talk(steps, lambda t: (proc.stdin.write(t), proc.stdin.flush()))

    why = f"timeout after {timeout:g} s"

    def handle(line):
        line = ANSI.sub("", line).rstrip("\r")
        print(f"serial| {line}", flush=True)
        if log:
            log.write(line + "\n")
            log.flush()
        return checker.feed(line)

    # How long the stream may sit quiet after the LAST keystroke was typed
    # before the guest is assumed to have finished printing its answer. A
    # command whose output has quieter gaps than this (a ping with one reply
    # a second apart) wants a longer --linger instead.
    TALK_SETTLE = 0.5
    try:
        deadline = time.monotonic() + timeout
        linger_deadline = 0.0
        settling = False
        settle_window = TALK_SETTLE
        quiet_since = 0.0
        while True:
            now = time.monotonic()
            left = deadline - now
            if linger_deadline:
                left = max(left, linger_deadline - now)
            if left <= 0 and (not linger_deadline or now >= linger_deadline):
                break
            if settling:
                # Wait for the rest of the quiet window only: a guest with nothing
                # more to say would otherwise hold the run until its time limit.
                left = min(left, quiet_since + settle_window - now)
                if left <= 0:
                    break
            ready, _, _ = select.select([proc.stdout], [], [], left)
            if settling and time.monotonic() - quiet_since >= settle_window:
                break
            if not ready:
                continue
            chunk = os.read(proc.stdout.fileno(), 65536)
            if not chunk:
                why = f"QEMU exited with status {proc.poll()} before PASS"
                break
            if talk is not None:
                talk.feed(chunk)
            quiet_since = time.monotonic() if settling else quiet_since
            buf += chunk.decode(errors="replace")
            while "\n" in buf:
                line, buf = buf.split("\n", 1)
                if handle(line) is not None:
                    break
            if checker.done is not None:
                if not settling and talk is not None and talk.finished:
                    # The last keystroke is in the pipe: the checks are done and
                    # no more typing is coming, so break on the settle window,
                    # not on the write - otherwise the answer is cut off.
                    settling = True
                    settle_window = max(TALK_SETTLE, linger,
                                        max(0.0, linger_deadline - time.monotonic()))
                    quiet_since = time.monotonic()
                    linger = 0.0
                elif linger > 0:
                    # The checks are done, but the interesting lines - a DHCP
                    # lease, an SNTP answer - come after the ready line, so keep
                    # the pipe open and the machine running a little longer.
                    linger_deadline = max(linger_deadline, time.monotonic() + linger)
                    linger = 0.0
                elif talk is None:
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
    if talk is not None:
        state = "logged in, commands typed" if talk.finished \
            else f"stalled after {talk.i} of {len(talk.steps)} steps"
        print(f"  {'talk':<20} {state}")
    for name, state, detail in checker.rows():
        print(f"  {name:<20} {state:<8} {detail}")
    ready = f"ready in {checker.ready_us} us" if checker.ready_us is not None else "ready: not reached"
    print(f"  {ready}")
    if checker.fatal:
        reason, line = checker.fatal
        print(f"  fatal ({reason}): {clip(line)}")
    elif verdict == "FAIL":
        print(f"  {why}")
    missing = checker.missing()
    if verdict == "PASS":
        print("PASS: all seven checks found, no fatal line")
        return 0
    print(f"FAIL: {len(missing)} of {len(CHECK_NAMES)} checks missing: {', '.join(map(str, missing))}")
    return 1


# Canned transcripts for --selftest, in the shape the kernel prints them.
PASSING = [
    "bramble: x86_64 entry",
    "board: QEMU, processor: Intel Gemini Lake family 6 model 0x7A",
    "memory: 1982 MiB usable",
    "smp: 4 of 4 cores online, 3 running apps",
    "  ok  memory map",
    "  ok  local APIC",
    "  ok  timer",
    "ready in 4217 us",
    "pci: 7 functions: usb 1, sata 1, sd 0, net 1, audio 0, display 1, bridge 0, other 3, no irq 0, BARs unassigned 0",
]
FAIL_LINE = PASSING[:5] + ["  FAIL  local APIC"] + PASSING[6:]
PARTIAL = PASSING[:4]
PARTIAL[3] = "smp: 2 of 4 cores online"
PANIC = PASSING[:2] + ["panic: page fault at 00000000DEADBEEF"]


def selftest():
    cases = [
        ("full passing transcript", PASSING, 4, "PASS", [], None, 4217),
        ("transcript with a FAIL line", FAIL_LINE, 4, "FAIL", [5], None, 4217),
        ("stops after smp: 2 of 4", PARTIAL, 4, "FAIL", [4, 5, 6, 7], None, None),
        ("transcript with a panic", PANIC, 4, "FAIL", [3, 4, 5, 6, 7], "panic", None),
        ("empty transcript", [], 4, "FAIL", [1, 2, 3, 4, 5, 6, 7], None, None),
        # Stage 2 step 1: a boot that says ready without the bus is not Stage 2.
        ("no pci line", [l for l in PASSING if not l.startswith("pci:")], 4, "FAIL", [7], None, 4217),
        ("pci found nothing", [l for l in PASSING if not l.startswith("pci: 7")]
            + ["pci: 0 functions: usb 0, sata 0, sd 0, net 0, audio 0, display 0, bridge 0, other 0, no irq 0, BARs unassigned 0"],
            4, "FAIL", [7], None, 4217),
        ("pci left a BAR unassigned", [l for l in PASSING if not l.startswith("pci: 7")]
            + ["pci: 7 functions: usb 1, sata 1, sd 1, net 1, audio 1, display 1, bridge 0, other 0, no irq 0, BARs unassigned 2"],
            4, "FAIL", [7], None, 4217),
    ]
    ok = True
    for name, lines, expect, verdict, missing, fatal, ready in cases:
        c = run_transcript(lines, expect)
        problems = []
        if c.finish() != verdict:
            problems.append(f"verdict {c.done}, want {verdict}")
        if c.missing() != missing:
            problems.append(f"missing {c.missing()}, want {missing}")
        got_fatal = c.fatal[0] if c.fatal else None
        if got_fatal != fatal:
            problems.append(f"fatal {got_fatal}, want {fatal}")
        if c.ready_us != ready:
            problems.append(f"ready {c.ready_us}, want {ready}")
        if problems:
            ok = False
            print(f"selftest: {name}: FAIL ({'; '.join(problems)})")
        else:
            print(f"selftest: {name}: ok")
    # --expect-cores must be honoured: the same partial transcript with
    # expect-cores 2 finds the SMP line (still FAIL on the missing tail).
    c = run_transcript(PARTIAL, 2)
    if c.finish() != "FAIL" or 4 in c.missing():
        ok = False
        print(f"selftest: expect-cores override: FAIL (verdict {c.done}, missing {c.missing()})")
    else:
        print("selftest: expect-cores override: ok")
    # Keystroke delivery, without QEMU: the canned stream is the byte-for-byte
    # shape of a real session - prompts with no newline, the echo of each typed
    # byte - cut at awkward boundaries, with the "login: " trigger split across
    # two reads. The talk machine must type exactly the four steps, in order,
    # and the second "~# " (after the date output) must start the second command,
    # not re-trigger the first.
    talk = Talk([("login: ", "root\n"), ("Password: ", "root\n"),
                 ("~# ", "date\n"), ("~# ", "uptime\n")],
                lambda t: None)
    for chunk in [
        b"Bramble 0.133.0 on Wyse 5070\r\n\r\nbramble log",
        b"in: root\r\nPassword: ****\r\nWelcome to Bramble 0.133.0.\r\nroot@bramble:~# da",
        b"te\r\nSun Dec 13 12:16:24 UTC 2026\r\nroot@bramble:~# up",
        b"time\r\n 12:16:24 up 1 min,  1 user\r\nroot@bramble:~# ",
    ]:
        talk.feed(chunk)
    want = [b"root\n", b"root\n", b"date\n", b"uptime\n"]
    if not talk.finished or talk.written != want:
        ok = False
        print(f"selftest: keystroke delivery: FAIL (finished={talk.finished}, written={talk.written})")
    else:
        print("selftest: keystroke delivery: ok")
    # The prompt after a `cd` elsewhere is "root@bramble:/path# ", not "~# ":
    # the compiled prompt trigger must fire there (a plain "~# " substring
    # would not), when it is split across two reads, and without firing on an
    # echoed command that merely contains "root@bramble:".
    talk = Talk([("login: ", "root\n"), ("Password: ", "root\n"),
                 (PROMPT, "cd /tmp\n"), (PROMPT, "echo root@bramble: hi\n"),
                 (PROMPT, "pwd\n")],
                lambda t: None)
    typed = []          # steps typed after each read: a trigger that fires early shows here
    for chunk in [
        b"Bramble 0.133.0 on Wyse 5070\r\n\r\nbramble login: root\r\n"
        b"Password: ****\r\nWelcome to Bramble 0.133.0.\r\nroot@bramble:~# ",
        b"cd /tmp\r\nroot@bramble:/tm",
        b"p# ",
        b"echo root@bramble: hi\r\nroot@bramble: hi\r\n",
        b"root@bramble:/tmp# ",
    ]:
        talk.feed(chunk)
        typed.append(len(talk.written))
    want = [b"root\n", b"root\n", b"cd /tmp\n", b"echo root@bramble: hi\n", b"pwd\n"]
    if typed != [3, 3, 4, 4, 5] or talk.written != want:
        ok = False
        print(f"selftest: prompt after cd: FAIL (typed={typed}, written={talk.written})")
    else:
        print("selftest: prompt after cd: ok")
    print(f"selftest: {'PASS' if ok else 'FAIL'}")
    return 0 if ok else 1


def main():
    ap = argparse.ArgumentParser(description="Boot a Wyse stick image in QEMU and check the stage 1 goal lines.")
    ap.add_argument("stick", nargs="?", help="the USB stick image to boot")
    ap.add_argument("--timeout", type=float, default=120.0, help="seconds to wait for the boot (default 120)")
    ap.add_argument("--smp", type=int, default=4, help="SMP cores for QEMU (default 4)")
    ap.add_argument("--expect-cores", type=int, default=None, help="cores the SMP line must report (default: --smp)")
    ap.add_argument("--keep-log", metavar="FILE", help="write the serial transcript to FILE")
    ap.add_argument("--login", action="store_true", help="log in as root at the login prompt (with --send commands)")
    ap.add_argument("--send", action="append", default=[], metavar="CMD", help="type a shell command once the root prompt is up (repeatable, needs --login)")
    ap.add_argument("--linger", type=float, default=0.0, help="keep reading the serial this long after the checks (for a DHCP lease or an SNTP answer)")
    ap.add_argument("--nic", choices=("none", "virtio"), default="none", help="add a PCI Ethernet controller to the sim (default none)")
    ap.add_argument("--selftest", action="store_true", help="run the checker against canned transcripts")
    args = ap.parse_args()
    if args.selftest:
        sys.exit(selftest())
    if not args.stick:
        ap.error("STICK.img is required unless --selftest is given")
    expect = args.expect_cores if args.expect_cores is not None else args.smp
    sys.exit(run_boot(args.stick, args.timeout, args.smp, expect, args.keep_log, args.nic, args.linger, args.login, tuple(args.send)))


if __name__ == "__main__":
    main()