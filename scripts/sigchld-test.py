#!/usr/bin/env python3
import os
import random
import re
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import time

PROMPT = "root@bramble:~# "
ZSH_PROMPT = "root@bramble ~ # "
SCALE = float(os.environ.get("SIGCHLD_SCALE", "1"))
ROUNDS = {
    "virt": {"kernel": 30, "c": 3000, "zsh": 2000, "detached": 1000},
    "pi3": {"kernel": 30, "c": 2000, "zsh": 1500, "detached": 800},
    "terminal": {"typed": 10, "loop": 1000, "c": 1000, "zsh": 1000},
}
WIDTH, HEIGHT = 1280, 720
NAMES = {
    " ": "spc", "\n": "ret", "/": "slash", ".": "dot", "-": "minus", "=": "equal", ";": "semicolon", "'": "apostrophe",
    "$": "shift-4", "|": "shift-backslash", "(": "shift-9", ")": "shift-0", "&": "shift-7", "\"": "shift-apostrophe",
    "{": "shift-bracket_left", "}": "shift-bracket_right", ">": "shift-dot", "<": "shift-comma", "[": "bracket_left", "]": "bracket_right",
}


def rounds(board, what):
    return max(1, int(ROUNDS[board][what] * SCALE))


class Guest:
    def __init__(self, qemu, monitor=None):
        cmd = qemu
        if monitor:
            cmd = qemu + ["-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-monitor", f"unix:{monitor},server,nowait"]
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.monitor = monitor
        self.mon = None
        self.out = b""

    def pump(self, until, seconds, since=0):
        end = time.time() + seconds
        while time.time() < end:
            if until is not None and re.search(until.encode(), self.out[since:]):
                return True
            r, _, _ = select.select([self.proc.stdout], [], [], 0.05)
            if r:
                chunk = os.read(self.proc.stdout.fileno(), 65536)
                if not chunk:
                    break
                self.out += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()
        return until is not None and re.search(until.encode(), self.out[since:]) is not None

    def watch(self, until, seconds, since, stall=240):
        end = time.time() + seconds
        while time.time() < end:
            n = len(self.out)
            if self.pump(until, min(stall, end - time.time()), since):
                return True
            if len(self.out) == n:
                return False
        return False

    def fail(self, why):
        print(f"\nFAIL: {why}")
        raise SystemExit(1)

    def write(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def jittered(self, text):
        at = 0
        while at < len(text):
            n = random.randint(1, 12) if random.random() < 0.3 else len(text) - at
            self.write(text[at : at + n])
            at += n
            if at < len(text):
                time.sleep(random.random() * 0.01)

    def send(self, line, wait):
        if self.mon is None:
            for _ in range(50):
                try:
                    self.mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                    self.mon.connect(self.monitor)
                    break
                except OSError:
                    time.sleep(0.1)
        self.mon.sendall(line.encode() + b"\n")
        self.pump(None, wait)

    def type(self, text):
        for c in text:
            self.send(f"sendkey {NAMES.get(c, f'shift-{c.lower()}' if c.isupper() else c)}", random.choice((0.02, 0.03, 0.05)))

    def login(self):
        if not self.pump("bramble login: ", 120):
            self.fail("kernel did not reach the login prompt")
        time.sleep(0.3)
        self.write("root\r")
        if not self.pump("Password: ", 10):
            self.fail("no password prompt")
        self.write("root\r")
        if not self.pump(PROMPT, 10):
            self.fail("root could not log in over the serial line")

    def csigchld(self, command, seconds, prompt=PROMPT, typed=False):
        start = len(self.out)
        if typed:
            self.type(command + "\n")
        else:
            self.write(command + "\r")
        if not self.watch(r"csigchld (ok|FAILED)", seconds, start):
            self.fail(f"'{command}' hung: no output for 4 minutes or no end in {seconds} s")
        text = self.out[start:].decode(errors="replace")
        bad = [l.strip() for l in text.splitlines() if l.startswith(("LOST", "HANG", "  zsh went on"))]
        if "csigchld FAILED" in text or bad:
            self.fail(f"'{command}': " + "; ".join(bad or [text[-600:]]))
        if not self.pump(re.escape(prompt), 30, start + text.index("csigchld ok")):
            self.fail(f"no prompt after '{command}'")
        return text

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()
        self.proc.wait()


def patterns(text):
    return [f"{m.group(1)} {m.group(2)}" for m in re.finditer(r"^(\w+): ok (\d+) rounds", text, re.M)]


def kernel_line(k):
    parts = []
    for _ in range(8):
        code = random.randint(0, 3)
        parts.append(random.choice((f"csigchld.app exit {code}", f"csigchld.app exit {code} | csigchld.app exit 0", f"csigchld.app exit {code} && csigchld.app exit 0 || csigchld.app exit 1")))
    return "; ".join(parts) + f"; echo K\"\"S{k}", sum(1 + ("|" in p) for p in parts)


def serial(board, qemu):
    g = Guest(qemu)
    results = []
    try:
        g.login()
        k = rounds(board, "kernel")
        children = 0
        for i in range(k):
            start = len(g.out)
            line, apps = kernel_line(i)
            children += apps
            g.jittered(line + "\r")
            if not g.pump(rf"KS{i}\r?\n", 30, start) or not g.pump(re.escape(PROMPT), 20, start + 10):
                g.fail(f"the serial shell hung on line {i}")
        results.append(f"serial kernel shell: {k} lines of 8 apps each (pipes, && and ||), {children} children, all reaped")
        c, z, d = rounds(board, "c"), rounds(board, "zsh"), rounds(board, "detached")
        command = f"csigchld.app all {c} {z} {d}"
        start = len(g.out)
        g.write(command + "\r")
        if not g.pump(re.escape(command), 10, start):
            g.fail("the serial shell did not take the command")
        g.pump(None, 2)
        g.write("poweroff\r")
        if not g.watch(r"csigchld (ok|FAILED)", (c * 12 + z + d) * 2, start):
            g.fail(f"'{command}' hung: no output for 4 minutes")
        text = g.out[start:].decode(errors="replace")
        bad = [l.strip() for l in text.splitlines() if l.startswith(("LOST", "HANG", "detached LOST", "detached HANG")) or "went on after kill -CHLD" in l]
        if "csigchld FAILED" in text or bad:
            g.fail(f"'{command}': " + "; ".join(bad or [text[-600:]]))
        found = patterns(text)
        results.append("C programs beside 4 busy processes: " + ", ".join(found[:6]) + " rounds with no lost SIGCHLD")
        results.append("C programs alone: " + ", ".join(found[6:]) + " rounds")
        results.append(f"login zsh on a pty beside 4 busy processes: {z} jittered lines (mv errors, $(...), pipelines, & and wait), none missed SIGCHLD")
        results.append(f"zsh in its own session with no terminal: {d} jittered lines, none missed SIGCHLD")
        if not g.pump("input test: done", 30, start):
            g.fail("poweroff did not end the test")
        g.proc.wait(timeout=20)
        g.pump(None, 1)
        if g.proc.returncode != 0:
            g.fail(f"kernel exited with {g.proc.returncode}")
    finally:
        g.close()
    print("\n" + "\n".join(f"  {r}" for r in results))
    print(f"\nPASS: no lost SIGCHLD on {board}")


def terminal(qemu):
    tmp = tempfile.mkdtemp(prefix="bramble-sigchld-")
    g = Guest(qemu, os.path.join(tmp, "monitor"))
    results = []
    try:
        if not g.pump("desktop: ", 120):
            g.fail("the desktop did not start")
        g.pump(None, 1.5)
        g.type("root\n")
        if not g.pump("terminal: tab 1 opened", 60) or not g.pump(re.escape(ZSH_PROMPT), 30):
            g.fail("the Terminal did not start zsh")
        g.pump(None, 0.5)
        t = rounds("terminal", "typed")
        for r in range(t):
            start = len(g.out)
            g.type("mv /System/Applications/terminal.app Documents/; echo O\"\"K\n")
            if not g.pump("Permission denied", 30, start):
                g.fail(f"mv in the Terminal did not report Permission denied (round {r})")
            if not g.pump(r"\nOK\r?\n", 30, start) or not g.pump(re.escape(ZSH_PROMPT), 30, start + 10):
                g.fail(f"zsh in the Terminal hung after mv exited (round {r})")
        results.append(f"Terminal: {t} typed 'mv /System/Applications/terminal.app Documents/' lines, zsh went on after each")
        n = rounds("terminal", "loop")
        start = len(g.out)
        g.type(f"for i in {{1..{n}}}; do mv /System/Applications/terminal.app Documents/ 2>/dev/null; x=$(/bin/echo $i); /bin/true | /bin/cat; done; echo L\"\"OOP\n")
        if not g.pump(r"\nLOOP\r?\n", n * 2, start):
            g.fail(f"zsh in the Terminal hung in a loop of {n} rounds")
        results.append(f"Terminal: a zsh loop of {n} rounds of mv, $(...) and a pipeline ({n * 4} children)")
        c = rounds("terminal", "c")
        text = g.csigchld(f"csigchld.app c {c}", c * 3, ZSH_PROMPT, True)
        results.append("Terminal: C programs " + ", ".join(patterns(text)) + " rounds")
        z = rounds("terminal", "zsh")
        g.csigchld(f"csigchld.app zsh {z}", z * 3, ZSH_PROMPT, True)
        results.append(f"Terminal: a login zsh on a pty inside the Terminal's zsh, {z} lines")
    finally:
        g.close()
        shutil.rmtree(tmp, ignore_errors=True)
    print("\n" + "\n".join(f"  {r}" for r in results))
    print("\nPASS: zsh in the Terminal never missed SIGCHLD")


def main():
    random.seed(os.environ.get("SIGCHLD_SEED"))
    mode, qemu = sys.argv[1], sys.argv[2:]
    if mode == "terminal":
        terminal(qemu)
    else:
        serial(mode, qemu)
    return 0


if __name__ == "__main__":
    sys.exit(main())
