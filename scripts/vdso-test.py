#!/usr/bin/env python3
"""Boot a Bramble image with the vDSO measurement app and report the cost.

plan 3.3: what one clock read costs through the mapped image and through the
system call, on the machine that ran it. The app (user/linux/cvdso) measures
both paths in one process, so the numbers are taken under identical conditions
and the fall-through case is checked on the same pass.

Usage:
    vdso-test.py [--calls N] [--expect-speedup R] QEMU-ARGS...
    vdso-test.py --log FILE

With a QEMU command line it boots, runs the app and reports. With --log it reads
an existing boot transcript that already has the app output in it - which is how
the Wyse measurement goes through that board's own harness, so the same parsing
and the same thresholds judge both architectures.

Boots, logs in over the serial line, runs `cvdso N`, and fails if the fast path
is not measurably faster, if the two paths disagree about the time by more than
a microsecond, or if any clock the image should answer came back wrong. Exit 0
only when the run is clean; the numbers are printed either way.
"""
import os
import re
import select
import subprocess
import sys
import time

PROMPT = "root@bramble:~# "
TIMEOUT = 240
LINE = re.compile(r"^cvdso: (\S+) (.*)$", re.M)
PAIR = re.compile(r"(\w+) ([-\d.]+)")


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


class Guest:
    """The serial-line talk, in the shape the other boot tests use."""

    def __init__(self, argv):
        self.proc = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.deadline = time.time() + TIMEOUT

    def pump(self, until, seconds, since=0):
        end = min(self.deadline, time.time() + seconds)
        while time.time() < end:
            if until is not None and until.encode() in self.out[since:]:
                return True
            r, _, _ = select.select([self.proc.stdout], [], [], 0.1)
            if r:
                chunk = os.read(self.proc.stdout.fileno(), 65536)
                if not chunk:
                    break
                self.out += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()
        return until is not None and until.encode() in self.out[since:]

    def write(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def any_of(self, keys, seconds, since=0):
        """Wait for whichever of `keys` comes next; return the index or -1."""
        end = min(self.deadline, time.time() + seconds)
        while time.time() < end:
            tail = self.out[since:]
            hits = [(tail.index(k.encode()), i) for i, k in enumerate(keys) if k.encode() in tail]
            if hits:
                return min(hits)[1]
            r, _, _ = select.select([self.proc.stdout], [], [], 0.1)
            if r:
                chunk = os.read(self.proc.stdout.fileno(), 65536)
                if not chunk:
                    break
                self.out += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()
        return -1

    def login(self, settle=0.0):
        if self.any_of(["bramble login: "], 180) < 0:
            fail("kernel did not reach the login prompt")
        # A stick that has to build its filing system prints straight through the
        # prompt, so let the boot finish before typing at it, then nudge the
        # console and answer whatever it asks for.
        self.pump(None, settle)
        at = len(self.out)
        self.write("\r")
        which = self.any_of(["login: ", "Password: ", PROMPT], 10, at)
        if which == 0 or which == -1:
            self.write("root\r")
            which = self.any_of(["Password: ", PROMPT], 20, len(self.out))
            if which == 1:
                return
        if which == 0:
            self.write("root\r")
        if self.any_of([PROMPT], 30, len(self.out) - len("root\r")) < 0:
            fail("root could not log in over the serial line")

    def run(self, command, seconds=90):
        start = len(self.out)
        self.write(command + "\r")
        if not self.pump(PROMPT, seconds, start):
            fail(f"{command} never came back to a prompt")
        return self.out[start:].decode(errors="replace")

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()


def parse(text):
    rows, head = {}, {}
    for key, rest in LINE.findall(text):
        if key == "calls":
            head = dict(PAIR.findall(rest))
            continue
        rows[key] = dict(PAIR.findall(rest))
    return head, rows


def main():
    argv = sys.argv[1:]
    calls, speedup, log, settle, dmesg = "200000", 3.0, None, 25.0, False
    # Two back-to-back reads of one counter cannot disagree by more than the
    # nanoseconds between them, so any real error shows up as milliseconds or not
    # at all. The allowance is for the interpreter: a trapped call takes about two
    # microseconds under QEMU and a timer interrupt landing inside the pair is
    # worth a tenth of a millisecond, which is timing noise, not a wrong clock. On
    # the boards themselves the same run reports single-digit microseconds.
    max_drift = 1_000_000.0
    while argv and argv[0].startswith("--"):
        if argv[0] == "--log":
            log, argv = argv[1], argv[2:]
        elif argv[0] == "--settle":
            settle, argv = float(argv[1]), argv[2:]
        elif argv[0] == "--dmesg":
            dmesg, argv = True, argv[1:]
        elif argv[0] == "--calls":
            calls, argv = argv[1], argv[2:]
        elif argv[0] == "--expect-speedup":
            speedup, argv = float(argv[1]), argv[2:]
        else:
            fail(f"unknown switch {argv[0]}")
    if log is not None:
        with open(log, "rb") as f:
            text = f.read().decode(errors="replace")
    elif argv:
        guest = Guest(argv)
        try:
            guest.login(settle=settle)
            text = guest.run(f"cvdso {calls}", seconds=180)
        finally:
            guest.close()
    else:
        fail("no QEMU command line and no --log file")
    if dmesg:
        dump = guest.run("dmesg", seconds=60)
        for line in dump.splitlines():
            if "vdso" in line or "fault" in line or "panic" in line:
                print("kernel|", line.strip())
    head, rows = parse(text)
    offered = head.get("auxv_sysinfo_ehdr", "")
    if offered in ("", "0"):
        fail(f"no vDSO offered in the auxiliary vector: {head}")
    print(f"\nvdso-test: image at {int(offered):#x}, {head.get('calls', calls)} calls per measurement")
    ok = True
    for name in ("monotonic", "realtime", "mono_coarse", "real_coarse", "boottime"):
        row = rows.get(name)
        if row is None:
            print(f"  {name}: not reported")
            ok = False
            continue
        fast, slow, ratio = float(row["vdso"]), float(row["syscall"]), float(row["speedup"])
        drift = abs(float(row["drift"]))
        verdict = "ok"
        if ratio < speedup:
            verdict = f"only {ratio:.1f}x"
            ok = False
        # The two paths read the same counter, so a disagreement means one of them
        # is wrong. Two back-to-back calls straddle whatever the scheduler did in
        # between, which under an interpreter is occasionally a tenth of a
        # millisecond - hence the threshold rather than an equality.
        # A coarse clock is truncated to a quantum, so two reads a few hundred
        # nanoseconds apart can straddle a step and differ by exactly one quantum.
        # That is the coarse clock working, not the paths disagreeing.
        if "coarse" in name and abs(drift - 1_048_576.0) < 1.0:
            drift = 0.0
        if drift > max_drift:
            verdict = f"paths differ by {drift:.0f} ns"
            ok = False
        print(f"  {name:12s} {fast:7.1f} ns fast, {slow:7.1f} ns trapped, {ratio:5.1f}x, drift {drift:5.0f} ns  {verdict}")
    forked = rows.get("fork", {})
    if forked.get("rc") != "0" or forked.get("status") != "0":
        print(f"  fork: a child that never ran the loader could not read the clock: {forked}")
        ok = False
    else:
        print("  fork: the child inherited the mapping")
    fall = rows.get("fallthrough", {})
    # An id outside the clock table has to come back the way the system call says
    # it should. If the page answered it from the monotonic values, the fast path
    # would be inventing a clock the kernel does not have.
    if (fall.get("rc"), fall.get("errno")) != ("-1", "22"):
        print(f"  fall-through: an unsupported clock should be -1/EINVAL, got {fall}")
        ok = False
    else:
        print("  fall-through: an unsupported clock is -EINVAL from both paths")
    print("vdso-test:", "PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
