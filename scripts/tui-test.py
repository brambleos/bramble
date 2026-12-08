#!/usr/bin/env python3
"""Drives the SDK apps in QEMU: types through the USB keyboard so the apps see
real key presses, and checks what reaches the screen.

    BOARD=pi3 python3 scripts/tui-test.py build/try/apps.cpio build/pi3/kernel8-qemu.img

The apps come from the initrd (read-only /Applications), so the editor and the
viewer are given files there; the editor saves into /root, the app's home folder.
"""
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

MACHINES = {
    "pi3": ["-M", "raspi3b", "-device", "usb-kbd,id=kbd", "-device", "usb-mouse"],
    "virt": ["-M", "virt,gic-version=2,highmem=off", "-cpu", "cortex-a72", "-m", "512M", "-device", "qemu-xhci",
             "-netdev", "user,id=n0", "-device", "virtio-net-device,netdev=n0",
             "-device", "usb-hub,bus=usb-bus.0,port=1", "-device", "usb-kbd,bus=usb-bus.0,port=1.1,id=kbd",
             "-device", "usb-mouse,bus=usb-bus.0,port=2"],
}
INITRD = {"pi3": "0x20000000", "virt": "0x58000000"}

NAMES = {
    " ": "spc", "\n": "ret", "\t": "tab", "-": "minus", ".": "dot", "/": "slash", "_": "shift-minus",
    ":": "shift-semicolon", "~": "shift-grave", "'": "apostrophe", "?": "shift-slash", "*": "shift-8",
    "=": "equal", "+": "shift-equal", ",": "comma", ";": "semicolon", "(": "shift-9", ")": "shift-0",
}


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


class Guest:
    def __init__(self, cmd):
        self.sock = os.path.join(tempfile.mkdtemp(prefix="bramble-"), "monitor")
        self.proc = subprocess.Popen(cmd + ["-monitor", f"unix:{self.sock},server,nowait"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.mon = None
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

    def wait(self, pattern, seconds, since=0):
        end = min(self.deadline, time.time() + seconds)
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
        if self.mon:
            return self.mon
        for _ in range(50):
            try:
                self.mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                self.mon.connect(self.sock)
                return self.mon
            except OSError:
                time.sleep(0.1)
        fail("could not connect to the QEMU monitor")

    def key(self, name, delay=0.06):
        self.monitor().sendall(f"sendkey {name}\n".encode())
        time.sleep(delay)

    def type(self, text, delay=0.06):
        for c in text:
            name = NAMES.get(c)
            if name is None:
                if c.isupper():
                    name = "shift-" + c.lower()
                elif c.isdigit():
                    name = c
                else:
                    name = c
            self.key(name, delay)

    def run(self, command, seconds=60):
        """Types a shell command over the serial console and waits for the prompt."""
        start = len(self.out)
        self.send(command + "; echo end $?\r")
        if not self.wait(rb"end (\d+)\r\n", seconds, start):
            fail(f"'{command}' did not finish")
        if not self.wait(re.escape(PROMPT), 10):
            fail(f"no prompt after '{command}'")
        return self.out[start:].decode(errors="replace")

    def close(self):
        if self.mon:
            self.mon.close()
        if self.proc.poll() is None:
            self.proc.kill()


def main():
    machine = os.environ.get("BOARD", "pi3")
    cpio, image = sys.argv[1], sys.argv[2]
    qemu = ["qemu-system-aarch64"] + MACHINES[machine] + ["-display", "none", "-serial", "stdio"]
    cmd = qemu + ["-kernel", image, "-device", f"loader,file={cpio},addr={INITRD[machine]},force-raw=on"]
    g = Guest(cmd)
    try:
        if not g.wait(rb"bramble login: ", 120):
            fail("no login prompt")
        g.send("root\r")
        time.sleep(0.3)
        g.send("root\r")
        if not g.wait(re.escape(PROMPT), 30):
            fail("could not log in")
        g.check = lambda *a, **k: None

        # --- the editor ---------------------------------------------------
        text = g.run("cp /Applications/notes.txt /root/notes.txt && ls /root")
        if "notes.txt" not in text:
            fail("could not copy notes.txt into /root")
        start = len(g.out)
        g.send("bedit.app /root/notes.txt\r")
        if not g.wait(rb"first line", 30, start):
            fail("bedit did not show the file")
        if not g.wait(rb"third line", 10, start):
            fail("bedit did not show the last line")
        if not g.wait(rb"Ctrl-S save", 10, start):
            fail("bedit did not draw its status bar")
        # Go to the end of line 1 and type some text, then save and quit.
        g.key("end")
        g.type(" and more")
        g.key("ret")
        g.type("inserted line")
        g.key("ctrl-s")
        time.sleep(0.5)
        if not g.wait(rb"saved /root/notes.txt", 20):
            fail("bedit did not report a save")
        g.key("ctrl-q")
        if not g.wait(re.escape(PROMPT), 20, len(g.out) - 400):
            fail("bedit did not quit")
        text = g.run("cat /root/notes.txt")
        for want in ["first line and more", "inserted line", "third line"]:
            if want not in text:
                fail(f"the saved file is missing {want!r}")
        # Undo: reopen, change, undo, save, and the change should be gone.
        g.send("bedit.app /root/notes.txt\r")
        if not g.wait(rb"first line and more", 30):
            fail("bedit did not reopen the saved file")
        g.key("ctrl-e")
        g.type("XXXX")
        g.key("ctrl-z")
        time.sleep(0.3)
        g.key("ctrl-s")
        time.sleep(0.5)
        g.key("ctrl-q")
        if not g.wait(re.escape(PROMPT), 20, len(g.out) - 400):
            fail("bedit did not quit after undo")
        text = g.run("grep -c XXXX /root/notes.txt; cat /root/notes.txt")
        if "XXXX" in text:
            fail("undo did not take the text back out")
        print("\nbedit: opened, edited, saved, quit, undone")

        # --- the viewer ---------------------------------------------------
        start = len(g.out)
        g.send("bview.app /Applications/bars.png\r")
        if not g.wait(rb"bars\.png", 30, start):
            fail("bview did not show the picture")
        if not g.wait(rb"96x64 PNG", 10, start):
            fail("bview did not report the picture size")
        blocks = len(re.findall("\u2588|\u2580|\u2584|\u2591|\u2592|\u2593".encode(), g.out[start:]))
        if blocks < 100:
            fail(f"bview drew only {blocks} block characters")
        g.key("plus")
        time.sleep(0.3)
        if not g.wait(rb"zoom 2", 10, start):
            fail("bview did not zoom in")
        g.key("minus")
        time.sleep(0.3)
        g.key("f")
        time.sleep(0.3)
        g.key("q")
        if not g.wait(re.escape(PROMPT), 20, len(g.out) - 400):
            fail("bview did not quit")
        print("\nbview: decoded, drew, zoomed, fitted, quit")

        # --- the terminal -------------------------------------------------
        start = len(g.out)
        g.send("bterm.app\r")
        if not g.wait(rb"Bramble Terminal", 30, start):
            fail("bterm did not draw its banner")
        g.type("ls /Applications")
        g.key("ret")
        if not g.wait(rb"notes\.txt", 30):
            fail("bterm did not run a command")
        g.type("seq 1 5")
        g.key("ret")
        if not g.wait(rb"5", 20):
            fail("bterm did not run seq")
        g.key("up")
        time.sleep(0.3)
        g.key("ctrl-u")
        g.type("echo hello")
        g.key("ret")
        if not g.wait(rb"hello", 20):
            fail("bterm did not run the recalled line")
        g.key("ctrl-d")
        if not g.wait(re.escape(PROMPT), 20, len(g.out) - 400):
            fail("bterm did not quit")
        print("\nbterm: banner, ran commands, recalled history, quit")

        g.send("poweroff\r")
        g.wait(rb"safe to switch off", 20, len(g.out) - 300)
        try:
            g.proc.wait(timeout=20)
        except subprocess.TimeoutExpired:
            pass
        print("\nPASS: bedit, bview and bterm all ran in QEMU")
        return 0
    finally:
        g.close()


if __name__ == "__main__":
    sys.exit(main())
