#!/usr/bin/env python3
"""Boots Bramble in QEMU, logs in, and runs the commands given on the command
line, printing everything the console showed. Used to try the SDK apps by hand.

    BOARD=pi3 python3 scripts/try-app.py build/apps.cpio build/pi3/kernel8-qemu.img "bterm.app"

Pass "-" as the cpio to boot without an initrd (apps then have to come from
the SD card or a USB stick). Each argument is typed at the shell in turn. The session ends when the kernel
is powered off, or after TIMEOUT seconds.
"""
import os
import re
import select
import socket
import subprocess
import sys
import tempfile
import time

TIMEOUT = 120
PROMPT = b"root@bramble:~# "

# pi3 is the default because the virt machine has no working console output on
# this QEMU build. Both take the same initrd loader argument.
MACHINES = {
    "pi3": ["-M", "raspi3b", "-device", "usb-kbd,id=kbd", "-device", "usb-mouse"],
    "virt": ["-M", "virt,gic-version=2,highmem=off", "-cpu", "cortex-a72", "-m", "512M", "-device", "qemu-xhci",
             "-netdev", "user,id=n0", "-device", "virtio-net-device,netdev=n0",
             "-device", "usb-hub,bus=usb-bus.0,port=1", "-device", "usb-kbd,bus=usb-bus.0,port=1.1,id=kbd",
             "-device", "usb-mouse,bus=usb-bus.0,port=2"],
}
INITRD = {"pi3": "0x20000000", "virt": "0x58000000"}


class Guest:
    def __init__(self, cmd):
        self.sock = os.path.join(tempfile.mkdtemp(prefix="bramble-"), "monitor")
        self.proc = subprocess.Popen(cmd + ["-monitor", f"unix:{self.sock},server,nowait"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.mon = None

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

    def wait(self, pattern, seconds, since=0):
        end = time.time() + seconds
        while time.time() < end:
            if re.search(pattern, self.out[since:]):
                return True
            if not self.read(0.05):
                return False
        return False

    def send(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def monitor(self):
        for _ in range(50):
            try:
                self.mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                self.mon.connect(self.sock)
                return self.mon
            except OSError:
                time.sleep(0.1)
        return None

    def key(self, name, delay=0.12):
        self.monitor()
        self.mon.sendall(f"sendkey {name}\n".encode())
        time.sleep(delay)

    def close(self):
        if self.mon:
            self.mon.close()
        if self.proc.poll() is None:
            self.proc.kill()


def main():
    machine = os.environ.get("BOARD", "pi3")
    cpio, image = sys.argv[1], sys.argv[2]
    commands = sys.argv[3:]
    qemu = ["qemu-system-aarch64"] + MACHINES[machine] + ["-display", "none", "-serial", "stdio"]
    loader = [] if cpio == "-" else ["-device", f"loader,file={cpio},addr={INITRD[machine]},force-raw=on"]
    cmd = qemu + ["-kernel", image] + loader
    g = Guest(cmd)
    try:
        if not g.wait(rb"bramble login: ", 120):
            print("\nFAIL: no login prompt")
            return 1
        g.send("root\r")
        time.sleep(0.3)
        g.send("root\r")
        if not g.wait(re.escape(PROMPT), 30):
            print("\nFAIL: could not log in")
            return 1
        for command in commands:
            start = len(g.out)
            g.send(command + "\r")
            if not g.wait(re.escape(PROMPT), 90, start):
                print(f"\nFAIL: '{command}' did not return to the prompt")
                return 1
            time.sleep(0.2)
        g.send("poweroff\r")
        g.wait(rb"input test: done", 20, len(g.out) - 200)
        try:
            g.proc.wait(timeout=20)
        except subprocess.TimeoutExpired:
            pass
        print("\nPASS")
        return 0
    finally:
        g.close()


if __name__ == "__main__":
    sys.exit(main())
