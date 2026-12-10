#!/usr/bin/env python3
import os
import re
import select
import subprocess
import sys
import tempfile
import time

START = 2048
SECTORS = 522240
TIMEOUT = 600
PROMPT = b"root@bramble:~# "

APPS = [
    ("rfiles.app", ["created the folder", "read back 23 bytes", "listed 1 entries", "renamed the file", "metadata length 23", "removed everything", "missing file gives NotFound"], 7),
    ("cfiles.app", ["created the folder", "read 2 lines", "listed 1 entries", "renamed the file", "metadata length 23", "removed everything", "missing file gives ENOENT"], 8),
    ("df /Packages", ["mmc0", "/Packages"], 0),
    ("pkg installed", ["No packages are installed."], 0),
    ("cp /Applications/rhello.app /Packages/rhello.app && rhello.app", ["was not installed by pkg, so it will not run"], 126),
    ("rm /Packages/rhello.app && pkg verify", ["0 checked, 0 damaged."], 0),
]


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def card(tmp):
    part = os.path.join(tmp, "part.img")
    with open(part, "wb") as f:
        f.truncate(SECTORS * 512)
    subprocess.run(["newfs_msdos", "-F", "32", "-v", "BOOTFS", "-S", "512", "-s", str(SECTORS), part], check=True, capture_output=True)
    path = os.path.join(tmp, "sd.img")
    mbr = bytearray(512)
    mbr[446:462] = bytes([0, 0, 0, 0, 0x0C, 0, 0, 0]) + __import__("struct").pack("<II", START, SECTORS)
    mbr[510:512] = b"\x55\xaa"
    with open(path, "wb") as f:
        f.write(mbr)
        f.write(bytes((START - 1) * 512))
        f.write(open(part, "rb").read())
        f.truncate(256 << 20)
    os.remove(part)
    return path


def inspect(tmp, path):
    part = os.path.join(tmp, "check.img")
    with open(path, "rb") as f:
        f.seek(START * 512)
        open(part, "wb").write(f.read(SECTORS * 512))
    fsck = subprocess.run(["fsck_msdos", "-n", part], capture_output=True, text=True)
    os.remove(part)
    if fsck.returncode != 0:
        fail("fsck_msdos found problems:\n" + fsck.stdout + fsck.stderr)


class Guest:
    def __init__(self, qemu, tmp, sd):
        self.sock = os.path.join(tmp, "monitor")
        cmd = qemu + ["-drive", f"if=sd,format=raw,file={sd}", "-monitor", f"unix:{self.sock},server,nowait"]
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.deadline = time.time() + TIMEOUT

    def read(self, seconds):
        r, _, _ = select.select([self.proc.stdout], [], [], seconds)
        if not r:
            return True
        chunk = os.read(self.proc.stdout.fileno(), 65536)
        if not chunk:
            return False
        self.out += chunk
        sys.stdout.write(chunk.decode(errors="replace"))
        sys.stdout.flush()
        return True

    def wait(self, pattern, seconds, since):
        end = min(self.deadline, time.time() + seconds)
        while True:
            m = re.compile(pattern).search(self.out, since)
            if m or time.time() >= end or not self.read(0.05):
                return m

    def send(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def run(self, command, expect, status, seconds=120):
        start = len(self.out)
        self.send(command + "; echo end $?\r")
        m = self.wait(rb"end (\d+)\r\n", seconds, start)
        if not m:
            fail(f"'{command}' did not finish within {seconds} s")
        if not self.wait(re.escape(PROMPT), 10, m.end()):
            fail(f"no prompt after '{command}'")
        text = self.out[start:].decode(errors="replace")
        for e in expect:
            if e not in text:
                fail(f"'{command}' did not print {e!r}")
        if int(m.group(1)) != status:
            fail(f"'{command}' ended with {m.group(1).decode()}, expected {status}")

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()


def login(g):
    if not g.wait(rb"bramble login: ", 120, 0):
        fail("no login prompt")
    if not re.search(rb"SD card", g.out):
        fail("the card was not found")
    g.send("root\r")
    time.sleep(0.3)
    g.send("root\r")
    if not g.wait(re.escape(PROMPT), 20, 0):
        fail("root could not log in over serial")


def poweroff(g):
    start = len(g.out)
    g.send("poweroff\r")
    if not g.wait(rb"Shutting down", 20, start):
        fail("poweroff did not start")
    time.sleep(1.0)


def main():
    qemu = sys.argv[1:]
    tmp = tempfile.mkdtemp(prefix="bramble-apps-sd-")
    sd = card(tmp)
    g = Guest(qemu, tmp, sd)
    try:
        login(g)
        g.run("pwd", ["/root"], 0)
        for command, expect, status in APPS:
            g.run(command, expect, status)
        g.run("sshd enable", ["sshd will start at boot on port 22", "sshd started on port 22"], 0)
        poweroff(g)
    finally:
        g.close()
    inspect(tmp, sd)
    g = Guest(qemu, tmp, sd)
    try:
        login(g)
        g.run("sshd status", ["sshd is running (port 22"], 0)
        g.run("sshd disable; sshd stop", ["sshd will not start at boot"], 0)
        poweroff(g)
    finally:
        g.close()
    inspect(tmp, sd)
    print(f"\nPASS: {len(APPS)} commands: file programs ran from /root on the SD card, /Packages lives on the card and refuses apps pkg did not install, sshd enable started the SSH server again at the next boot, and fsck_msdos found the card clean")


if __name__ == "__main__":
    main()
