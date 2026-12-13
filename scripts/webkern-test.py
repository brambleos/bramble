#!/usr/bin/env python3
import os
import re
import select
import subprocess
import sys
import time

PROMPT = "root@bramble:~# "
AREAS = [
    ("unix", "AF_UNIX sockets", 150),
    ("shm", "shared memory", 150),
    ("events", "event fds and epoll", 150),
    ("jit", "JIT memory", 150),
    ("vm", "big address space", 270),
    ("suspend", "thread suspension and signals", 210),
    ("spawn", "spawning", 150),
    ("misc", "odds and ends", 270),
]
KERNEL_LINES = re.compile(r"(unknown system call \d+|crashed: [^\n]*|refused[^\n]*|panic[^\n]*)")


def split_lines(name, lines):
    cut = re.compile(rf"^(?:(?:ok|BAD|note) {name}(?!: )|webkern {name}(?!$| |: (?:all ok|\d+ failed)$))")
    return [l for l in lines if cut.match(l)]


class Guest:
    def __init__(self, qemu):
        self.proc = subprocess.Popen(qemu, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""

    def pump(self, until, seconds, since=0):
        end = time.time() + seconds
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

    def login(self):
        if not self.pump("bramble login: ", 120):
            return "the kernel did not reach the login prompt"
        time.sleep(0.3)
        self.write("root\r")
        if not self.pump("Password: ", 10):
            return "no password prompt"
        self.write("root\r")
        if not self.pump(PROMPT, 15):
            return "root could not log in over the serial line"
        return None

    def run_all(self, names, seconds):
        start = len(self.out)
        self.write("webkern " + " ".join(names) + "\r")
        if not self.pump("\nwebkern: ", seconds, start):
            return self.out[start:].decode(errors="replace"), False
        found = self.out.index(b"\nwebkern: ", start)
        self.pump(PROMPT, 20, found)
        return self.out[start:].decode(errors="replace"), True

    def finish(self):
        start = len(self.out)
        self.write("poweroff\r")
        self.pump("input test: done", 20, start)
        try:
            self.proc.wait(timeout=20)
        except subprocess.TimeoutExpired:
            pass

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()


def main():
    board, qemu = sys.argv[1], sys.argv[2:]
    only = os.environ.get("WEBKERN_AREAS", "").split()
    g = Guest(qemu)
    results = []
    try:
        why = g.login()
        if why:
            print(f"\nFAIL ({board}): {why}")
            return 1
        picked = [a for a in AREAS if not only or a[0] in only]
        text, finished = g.run_all([a[0] for a in picked], sum(a[2] for a in picked) + 60)
        lines = text.splitlines()
        start = 0
        for name, title, seconds in picked:
            end = next((k for k, l in enumerate(lines) if k >= start and l.startswith(f"webkern {name}: ")), len(lines))
            chunk = "\n".join(lines[start:end + 1])
            start = end + 1
            mine = [l for l in lines if l.startswith(("ok ", "BAD ", "note ")) and l.split(" ", 2)[1] == name + ":"]
            bad = [l.strip() for l in mine if l.startswith("BAD ")]
            oks = sum(1 for l in mine if l.startswith("ok "))
            notes = [l.strip() for l in mine if l.startswith("note ")]
            done = any(l.startswith(f"webkern {name}: ") for l in lines)
            for l in split_lines(name, lines):
                bad.append(f"BAD {name}: another line was printed inside this one: {l.strip()}")
            if not done and not split_lines(name, lines):
                bad.append(f"BAD {name}: no result; the guest stopped answering before this area finished")
            results.append((name, title, oks, bad, notes, sorted(set(KERNEL_LINES.findall(chunk))) if bad else []))
        g.finish()
    finally:
        g.close()
    failed = 0
    print(f"\n==== webkern on {board} ====")
    for name, title, oks, bad, notes, kernel in results:
        state = "ok" if not bad else f"{len(bad)} failed"
        print(f"{name:8} {title}: {oks} checks passed, {state}")
        for b in bad:
            print(f"    {b}")
        for k in kernel:
            print(f"    kernel said: {k}")
        if os.environ.get("WEBKERN_NOTES"):
            for n in notes:
                print(f"    {n}")
        failed += len(bad)
    if failed:
        print(f"\nFAIL ({board}): {failed} WebKit kernel checks failed")
        return 1
    print(f"\nPASS ({board}): every WebKit kernel check passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
