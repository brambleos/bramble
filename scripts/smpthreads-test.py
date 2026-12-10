#!/usr/bin/env python3
import os
import re
import select
import subprocess
import sys
import time

TIMEOUT = 300
PROMPT = "root@bramble:~# "
SPEEDUP = float(os.environ.get("SMPTHREADS_SPEEDUP", "3.0"))
BANDS = float(os.environ.get("SMPTHREADS_BANDS", "2.5"))
STRICT = os.environ.get("SMPTHREADS_MEASURE") != "1"


class Guest:
    def __init__(self, qemu):
        self.proc = subprocess.Popen(qemu, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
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

    def fail(self, why):
        print(f"\nFAIL: {why}")
        raise SystemExit(1)

    def write(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def run(self, command, expect, why, seconds=30):
        start = len(self.out)
        self.write(command + "\r")
        if not self.pump(expect, seconds, start):
            self.fail(why)
        found = self.out.index(expect.encode(), start) + len(expect)
        if expect != PROMPT and not self.pump(PROMPT, seconds, found):
            self.fail(f"no prompt after: {why}")
        return self.out[start:].decode(errors="replace")

    def app(self, command, mode, seconds=60):
        text = self.run(command, f"smpthreads {mode}: ", f"'{command}' did not finish", seconds)
        bad = [l for l in text.splitlines() if l.startswith("BAD")]
        if STRICT and (bad or f"smpthreads {mode}: all ok" not in text):
            self.fail(f"'{command}': {bad or text[-600:]}")
        return text

    def login(self):
        if not self.pump("bramble login: ", 90):
            self.fail("kernel did not reach the login prompt")
        time.sleep(0.3)
        self.write("root\r")
        if not self.pump("Password: ", 10):
            self.fail("no password prompt")
        self.write("root\r")
        if not self.pump(PROMPT, 10):
            self.fail("root could not log in over the serial line")

    def finish(self):
        start = len(self.out)
        self.write("poweroff\r")
        if not self.pump("input test: done", 20, start):
            self.fail("poweroff did not end the test")
        self.proc.wait(timeout=20)
        self.pump(None, 1)
        if self.proc.returncode != 0:
            self.fail(f"kernel exited with {self.proc.returncode}")

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()


def number(pattern, text, what):
    m = re.search(pattern, text)
    if not m:
        print(f"\nFAIL: no {what} in the output")
        raise SystemExit(1)
    return m


def main():
    qemu = sys.argv[1:]
    want = SPEEDUP if STRICT else 0
    g = Guest(qemu)
    results = []
    try:
        g.login()
        text = g.app(f"smpthreads.app bench 4 1500 {want}", "bench", 60)
        if "smpthreads: 4 cores online" not in text:
            g.fail("the test needs 4 cores online")
        one = number(r"1 thread: wall (\d+) ms, cpu (\d+) ms", text, "single-thread time")
        many = number(r"4 threads: wall (\d+) ms, cpu (\d+) ms, ([\d.]+) cores busy, speedup ([\d.]+)", text, "4-thread time")
        used = number(r"cores used (0x[0-9a-f]+|0)", text, "core list")
        results.append(f"4 busy threads: {many.group(4)}x faster than one ({one.group(1)} ms against {many.group(1)} ms), {many.group(3)} cores busy, sched_getcpu saw cores {used.group(1)}")
        text = g.app("smpthreads.app pin", "pin", 60)
        pinned = number(r"4 pinned threads: wall (\d+) ms", text, "pinned time")
        shared = number(r"two threads pinned to core (\d+): wall (\d+) ms; unpinned: wall (\d+) ms", text, "shared-core time")
        results.append(f"sched_setaffinity pins a thread to each core ({pinned.group(1)} ms for 4 pinned threads); two threads pinned to core {shared.group(1)} take {shared.group(2)} ms against {shared.group(3)} ms free; pthread_setaffinity_np, ESRCH and EINVAL")
        text = g.app(f"smpthreads.app bands 4 200 2000 {BANDS if STRICT else 0}", "bands", 60)
        b = number(r"1 thread (\d+) ms, 4 threads (\d+) ms \(cpu (\d+) ms\), speedup ([\d.]+)", text, "banded frame times")
        results.append(f"200 frames of 4 bands with a barrier each frame: {b.group(4)}x faster on 4 threads ({b.group(1)} ms against {b.group(2)} ms)")
        text = g.app("smpthreads.app crowd 2 4 1500", "crowd", 60)
        c = number(r"beside 2 busy processes: wall (\d+) ms for (\d+) ms of work, cpu (\d+) ms, ([\d.]+) cores busy", text, "crowded time")
        results.append(f"4 threads beside 2 busy processes kept {c.group(4)} cores busy (a fair share is 2.67)")
        g.finish()
    finally:
        g.close()
    print("\n" + "\n".join(f"  {r}" for r in results))
    print("\nPASS: threads of one process run on every core, affinity pins them, sched_getcpu reports the core")
    return 0


if __name__ == "__main__":
    sys.exit(main())
