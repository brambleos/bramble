#!/usr/bin/env python3
import importlib.util
import os
import re
import select
import socket
import subprocess
import sys
import tempfile
import time

TIMEOUT = 300
PROMPT = b"root@bramble:~# "
LINE = b"testfix-ab"
KERNEL = re.compile(rb"^usb\d+(?:-[\d.]+)?: ")
here = os.path.dirname(os.path.abspath(__file__))


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def checker():
    spec = importlib.util.spec_from_file_location("webkern_test", os.path.join(here, "webkern-test.py"))
    wk = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(wk)
    whole = ["webkern unix shm events", "webkern unix", "ok unix: socketpair SOCK_STREAM", "usb0-3: keyboard attached", "webkern unix: all ok", "webkern shm: 2 failed"]
    if wk.split_lines("unix", whole) or wk.split_lines("shm", whole):
        fail("the webkern checker called a whole line split")
    split = {"unix": "webkern unixusb0-3: keyboard attached", "shm": "webkern shm: all okusb: x", "pty": "note ptyusb: y"}
    for name, line in split.items():
        if not wk.split_lines(name, ["ok first", line]):
            fail(f"the webkern checker missed a split line: {line!r}")


class Guest:
    def __init__(self, qemu):
        self.sock = os.path.join(tempfile.mkdtemp(prefix="bramble-"), "monitor")
        self.proc = subprocess.Popen(qemu + ["-monitor", f"unix:{self.sock},server,nowait"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.quiet = False
        self.deadline = time.time() + TIMEOUT
        self.mon = None

    def read(self, seconds):
        r, _, _ = select.select([self.proc.stdout], [], [], seconds)
        if not r:
            return True
        chunk = os.read(self.proc.stdout.fileno(), 65536)
        if not chunk:
            return False
        self.out += chunk
        if not self.quiet:
            sys.stdout.write(chunk.decode(errors="replace"))
            sys.stdout.flush()
        return True

    def wait(self, pattern, seconds, since):
        end = min(self.deadline, time.time() + seconds)
        while True:
            m = re.compile(pattern).search(self.out, since)
            if m or time.time() >= end or not self.read(0.05):
                return m

    def pause(self, seconds):
        end = time.time() + seconds
        while time.time() < end and self.read(0.02):
            pass

    def send(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def monitor(self, line):
        if self.mon is None:
            self.mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            self.mon.connect(self.sock)
        self.mon.sendall(line.encode() + b"\n")


def lines_of(data):
    return data.replace(b"\r\n", b"\n").split(b"\n")


def main():
    checker()
    g = Guest(sys.argv[1:])
    results = ["the webkern checker flags a split line and ignores a whole kernel line"]
    try:
        if not g.wait(rb"bramble login: ", 90, 0):
            fail("no login prompt")
        g.pause(0.3)
        g.send("root\r")
        if not g.wait(rb"Password: ", 10, 0):
            fail("no password prompt")
        g.send("root\r")
        if not g.wait(re.escape(PROMPT), 10, 0):
            fail("root could not log in")
        g.pause(1.0)

        mark = len(g.out)
        g.send("printf 'testfix: one'; sleep 2; printf ' two\\n'\r")
        m = g.wait(rb"\ntestfix: one", 10, mark)
        if not m:
            fail("printf did not print the first half")
        g.monitor("device_add usb-kbd,bus=usb-bus.0,port=3,id=tf1")
        end = g.wait(re.escape(PROMPT), 20, m.end())
        if not end:
            fail("no prompt after the printf and sleep")
        got = lines_of(g.out[m.start() + 1:end.start()])
        if got[0] != b"testfix: one" or not any(KERNEL.match(l) for l in got[1:-2]) or got[-2] != b" two":
            fail(f"the USB line was not printed on its own line between the halves: {got!r}")
        results.append("a kernel line during a long-open program line went on a fresh line of its own")

        mark = len(g.out)
        g.send("yes testfix-ab\r")
        if not g.wait(re.escape(LINE + b"\r\n" + LINE), 10, mark):
            fail("yes did not start")
        g.quiet = True
        plugs = ["device_del tf1", "device_add usb-kbd,bus=usb-bus.0,port=3,id=tf2", "device_del tf2", "device_add usb-kbd,bus=usb-bus.0,port=3,id=tf3", "device_del tf3"]
        for line in plugs:
            g.monitor(line)
            g.pause(0.8)
        g.send("\x03")
        end = g.wait(re.escape(PROMPT), 20, mark)
        g.quiet = False
        if not end:
            fail("yes did not stop at Ctrl-C")
        got = lines_of(g.out[mark:end.start()])[1:-1]
        kernel = [l for l in got if KERNEL.match(l)]
        stopped = lambda i, l: i >= len(got) - 2 and LINE.startswith(l.removesuffix(b"^C"))
        bad = [l for i, l in enumerate(got) if l != LINE and not KERNEL.match(l) and not stopped(i, l)]
        print(f"\nyes printed {got.count(LINE)} lines with {len(kernel)} USB lines among them")
        if bad:
            fail(f"{len(bad)} lines were split by kernel text, first {bad[:3]!r}")
        if len(kernel) < len(plugs):
            fail(f"only {len(kernel)} USB lines came out during yes, expected {len(plugs)}: {kernel!r}")
        results.append(f"{len(kernel)} USB lines printed while yes streamed {got.count(LINE)} lines all came out whole, none inside a program line")

        g.send("poweroff\r")
        g.wait(rb"input test: done", 20, len(g.out))
        g.proc.wait(timeout=20)
    finally:
        if g.proc.poll() is None:
            g.proc.kill()
    print("\ntestfix: " + "; ".join(results))


if __name__ == "__main__":
    main()
