#!/usr/bin/env python3
import os
import re
import select
import subprocess
import sys
import time

PROMPT = "root@bramble:~# "
KERNEL_LINES = re.compile(r"(unknown system call \d+|crashed: [^\n]*|refused[^\n]*|panic[^\n]*)")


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

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()


def main():
    board, qemu = sys.argv[1], sys.argv[2:]
    seconds = int(os.environ.get("NODE_TEST_SECONDS", "1800"))
    guest = Guest(qemu)
    try:
        why = guest.login()
        if why:
            print(f"\nFAIL ({board}): {why}")
            return 1
        start = len(guest.out)
        guest.write("node /usr/lib/nodetest/run.js\r")
        done = guest.pump("\nnodetest: ", seconds, start)
        if done:
            guest.pump(PROMPT, 30, start)
        text = guest.out[start:].decode(errors="replace")
        lines = text.splitlines()
        oks = sum(1 for l in lines if l.startswith("ok node:"))
        bad = [l for l in lines if l.startswith("BAD node:")]
        print(f"\n==== node on {board} ====")
        print(f"{oks} checks passed, {len(bad)} failed")
        for l in bad:
            print("    " + l)
        if os.environ.get("NODE_NOTES"):
            for l in lines:
                if l.startswith("note node:"):
                    print("    " + l)
        said = sorted(set(KERNEL_LINES.findall(text)))
        for s in said:
            print("    kernel said: " + s)
        if not done:
            print(f"\nFAIL ({board}): node gave no result in {seconds} s")
            return 1
        if bad:
            print(f"\nFAIL ({board}): {len(bad)} Node checks failed")
            return 1
        print(f"\nPASS ({board}): node and npm work")
        return 0
    finally:
        guest.close()


sys.exit(main())
