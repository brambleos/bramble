#!/usr/bin/env python3
import os
import re
import select
import shutil
import struct
import subprocess
import sys
import tempfile
import time

TIMEOUT = 480 if os.environ.get("SMPSTRESS_CARD", "") == "1" else 240
PROMPT = "root@bramble:~# "
SECONDS = int(os.environ.get("SMPSTRESS_SECONDS", "30"))
MODE = os.environ.get("SMPSTRESS_MODE", "")
CARD = os.environ.get("SMPSTRESS_CARD", "") == "1"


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


def card():
    start, sectors = 2048, (1 << 30) // 512 - 2048
    folder = tempfile.mkdtemp(prefix="bramble-smpstress-")
    sd, part = os.path.join(folder, "sd.img"), os.path.join(folder, "sd.part")
    with open(part, "wb") as f:
        f.truncate(sectors * 512)
    subprocess.run(["newfs_msdos", "-F", "32", "-v", "BOOTFS", "-S", "512", "-s", str(sectors), part], check=True, capture_output=True)
    mbr = bytearray(512)
    mbr[446:462] = bytes([0, 0, 0, 0, 0x0C, 0, 0, 0]) + struct.pack("<II", start, sectors)
    mbr[510:512] = b"\x55\xaa"
    with open(sd, "wb") as f, open(part, "rb") as p:
        f.write(mbr)
        f.write(bytes((start - 1) * 512))
        shutil.copyfileobj(p, f, 1 << 20)
    os.remove(part)
    return ["-drive", f"if=sd,format=raw,file={sd}"]


def main():
    g = Guest(sys.argv[1:] + (card() if CARD else []))
    try:
        if CARD and not g.pump("making bramble/system.bfs", 200):
            g.fail("the card did not get a store")
        g.login()
        if CARD:
            g.run("df /root", "mmc0", "the home folder is not on the card")
        text = g.run(f"smpstress.app {SECONDS} {MODE}".strip(), "smpstress: all ok", "smpstress did not finish cleanly", SECONDS + 90)
        bad = [l for l in text.splitlines() if l.startswith("BAD")]
        if bad:
            g.fail(f"smpstress: {bad}")
        if CARD and "smpstress: file at /tmp" in text:
            g.fail("the stress file was not on the card")
        speed = g.run("cat /proc/bramble/speed | grep calls_on_cores", "calls_on_cores", "no speed counters")
        found = re.search(r"file_reads_on_cores (\d+) file_writes_on_cores (\d+)", speed)
        if CARD and not (found and int(found.group(1)) > 0):
            g.fail("no file reads were answered on cores 1-3")
        epoll = g.run("cat /proc/bramble/speed | grep on_cores_ready", "on_cores_ready", "no epoll counters")
        print(epoll.strip().splitlines()[-1] if epoll.strip() else "")
        ready = re.search(r"on_cores_ready (\d+)", epoll)
        if not (ready and int(ready.group(1)) > 0):
            g.fail("no epoll waits were answered on cores 1-3")
        paths = g.run("cat /proc/bramble/speed | grep 'paths on_cores'", "on_cores stat", "no path counters")
        print(paths.strip().splitlines()[-1] if paths.strip() else "")
        stats = re.search(r"on_cores stat (\d+) access (\d+)", paths)
        if not (stats and int(stats.group(1)) > 0 and int(stats.group(2)) > 0):
            g.fail("no stat or access calls were answered on cores 1-3")
        reads = g.run("cat /proc/bramble/speed | grep tcp_reads_on_cores", "tcp_reads_on_cores", "no tcp counters")
        found = re.search(r"tcp_reads_on_cores (\d+)", reads)
        if not (found and int(found.group(1)) > 0):
            g.fail("no TCP reads were answered on cores 1-3")
        for kind in ("udp_polls", "packet_polls", "inotify_polls"):
            found = re.search(kind + r" (\d+)", reads)
            if not (found and int(found.group(1)) > 0):
                g.fail(f"no {kind.split('_')[0]} polls were answered on cores 1-3")
        g.finish()
    finally:
        g.close()
    print("\nPASS: futexes, condition variables, pipes, eventfds, epoll, path lookups, TCP reads and seqpacket, UDP and inotify waits stay correct across cores")
    return 0


if __name__ == "__main__":
    sys.exit(main())
