#!/usr/bin/env python3
import os
import re
import select
import subprocess
import sys
import time

TIMEOUT = 900
PROMPT = "root@bramble:~# "
CHECKS = 43
BENCH_CALLS = {"virt": 100000, "pi3": 20000}
LOGGED = [
    (r"seccomp log: system call 173 at pc 0x", "log action"),
    (r"seccomp errno: system call 160 at pc 0x", "errno under FLAG_LOG"),
    (r"seccomp kill_process: system call 173 at pc 0x", "kill_process"),
    (r"seccomp kill_thread: system call 173 at pc 0x", "kill_thread"),
    (r"seccomp strict mode kill: system call 173 at pc 0x", "strict mode kill"),
    (r"seccomp strict mode kill: system call 94 at pc 0x", "strict mode exit_group"),
]
UNLOGGED = [
    (r"seccomp errno: system call 173 ", "an errno without FLAG_LOG"),
    (r"unknown system call 277", "seccomp as an unknown call"),
    (r"crashed", "a crash"),
]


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

    def run(self, command, expect, why, seconds):
        start = len(self.out)
        self.write(command + "\r")
        if not self.pump(expect, seconds, start):
            self.fail(why)
        found = self.out.index(expect.encode(), start) + len(expect)
        if not self.pump(PROMPT, 60, found):
            self.fail(f"no prompt after: {why}")
        return self.out[start:].decode(errors="replace").replace("\r", "")

    def login(self):
        if not self.pump("bramble login: ", 180):
            self.fail("kernel did not reach the login prompt")
        time.sleep(0.3)
        self.write("root\r")
        if not self.pump("Password: ", 10):
            self.fail("no password prompt")
        self.write("root\r")
        if not self.pump(PROMPT, 15):
            self.fail("root could not log in over the serial line")

    def finish(self):
        start = len(self.out)
        self.write("poweroff\r")
        if not self.pump("input test: done", 30, start):
            self.fail("poweroff did not end the test")
        self.proc.wait(timeout=30)
        self.pump(None, 1)
        if self.proc.returncode != 0:
            self.fail(f"kernel exited with {self.proc.returncode}")

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()


def main():
    board, qemu = sys.argv[1], sys.argv[2:]
    g = Guest(qemu)
    results = []
    try:
        g.login()
        text = g.run("cseccomp.app", " checks, ", "the seccomp test program did not finish", 600)
        bad = re.findall(r"BAD[^\r\n]*", text)
        oks = re.findall(r": ok(?! )", text)
        summary = re.search(r"cseccomp: (\d+) checks, (\d+) failed", text)
        if bad or not summary or summary.group(2) != "0" or "cseccomp: all ok" not in text:
            g.fail(f"seccomp checks failed: {bad or text[-800:]}")
        if int(summary.group(1)) != CHECKS or len(oks) != CHECKS:
            g.fail(f"expected {CHECKS} checks, the program ran {summary.group(1)} and {len(oks)} said ok")
        results.append(f"{CHECKS} checks passed")
        log = g.out.decode(errors="replace")
        for pattern, what in LOGGED:
            if not re.search(pattern, log):
                g.fail(f"the kernel log has no line for {what} ({pattern})")
        for pattern, what in UNLOGGED:
            if re.search(pattern, log):
                g.fail(f"the kernel log shows {what} ({pattern})")
        results.append("kernel log: log, FLAG_LOG errno, kill_process, kill_thread and strict mode kills logged; plain errno not logged")
        calls = BENCH_CALLS.get(board, 20000)
        text = g.run(f"cseccomp.app bench {calls}", "cseccomp bench: done", "the benchmark did not finish", 600)
        num = r"(-?\d+)"
        base = re.search(rf"no filter: kernel {num} ns, wall {num} ns; again after: kernel {num} ns, wall {num} ns", text)
        args = re.search(rf"reads an argument \(49 run per call\): kernel {num} ns \(([+-]\d+)\), wall {num} ns", text)
        cached = re.search(rf"from the cache\): kernel {num} ns \(([+-]\d+)\), wall {num} ns", text)
        stack = re.search(rf"4 stacked 50-instruction filters that read an argument: kernel {num} ns \(([+-]\d+)\), wall {num} ns", text)
        if not (base and args and cached and stack) or "kernel -1 ns" in text:
            g.fail("the benchmark printed no figures")
        results.append(f"getppid on {board}, time in the kernel per call: {base.group(1)} ns with no filter ({base.group(3)} ns again after); a 50-instruction filter that reads an argument {args.group(1)} ns ({args.group(2)}); one decided by the number alone {cached.group(1)} ns ({cached.group(2)}); 4 stacked argument filters {stack.group(1)} ns ({stack.group(2)}). Wall time per call {base.group(2)}, {args.group(3)}, {cached.group(3)} and {stack.group(3)} ns")
        g.finish()
    finally:
        g.close()
    print("\n" + "\n".join(f"  {r}" for r in results))
    print(f"\nPASS ({board}): seccomp filters, actions, stacking, inheritance, TSYNC, SIGSYS and strict mode")
    return 0


if __name__ == "__main__":
    sys.exit(main())
