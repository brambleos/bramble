#!/usr/bin/env python3
import hashlib
import os
import re
import select
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time

TIMEOUT = 240
BLOCK = 512
NAMES = {" ": "spc", "\n": "ret", "-": "minus", ".": "dot"}


def pattern(offset, length, seed):
    out = bytearray()
    for k in range(length // 8):
        i = ((offset // 8 + k) ^ seed) & (2**64 - 1)
        x = (i * 0x9E3779B97F4A7C15) & (2**64 - 1)
        out += struct.pack("<Q", x ^ (x >> 29))
    return bytes(out)


def sha(data):
    return hashlib.sha512(data).hexdigest()


class Guest:
    def __init__(self, qemu, root):
        self.mon_path = os.path.join(root, "monitor")
        cmd = qemu + ["-monitor", f"unix:{self.mon_path},server,nowait"]
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.deadline = time.time() + TIMEOUT
        self.mon = None
        self.rates = []

    def pump(self, until, seconds, since=0):
        end = min(self.deadline, time.time() + seconds)
        while time.time() < end:
            if until is not None and until.encode() in self.out[since:]:
                return True
            r, _, _ = select.select([self.proc.stdout], [], [], 0.1)
            if r:
                chunk = os.read(self.proc.stdout.fileno(), 4096)
                if not chunk:
                    break
                self.out += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()
        return until is not None and until.encode() in self.out[since:]

    def fail(self, why):
        print(f"\nFAIL: {why}")
        raise SystemExit(1)

    def expect(self, text, why, seconds=20, since=0):
        if not self.pump(text, seconds, since):
            self.fail(why)

    def write(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def run(self, command, expect, why, seconds=30):
        start = len(self.out)
        self.write(command + "\r")
        if not self.pump(expect, seconds, start):
            self.fail(why)
        found = self.out.index(expect.encode(), start) + len(expect)
        if not self.pump("# ", seconds, found):
            self.fail(f"no prompt after: {why}")
        return self.out[start:].decode(errors="replace")

    def login(self):
        self.expect("bramble login: ", "kernel did not reach the login prompt", 60)
        time.sleep(0.3)
        self.write("root\r")
        self.expect("Password: ", "no password prompt", 10)
        self.write("root\r")
        self.expect("root@bramble:~# ", "root could not log in over the serial line", 10)

    def monitor(self, line):
        if self.mon is None:
            self.mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            self.mon.connect(self.mon_path)
        self.mon.sendall(line.encode() + b"\n")
        time.sleep(0.2)

    def typed(self, text, expect, why):
        start = len(self.out)
        for c in text:
            self.monitor(f"sendkey {NAMES.get(c, c)}")
        self.expect(expect, why, 15, start)

    def lsblk(self):
        text = self.run("lsblk -b", "lsblk -b", "lsblk did not run")
        rows = {}
        for line in text.splitlines():
            parts = line.split(None, 4)
            if len(parts) == 5 and parts[0].startswith("usb"):
                rows[parts[0]] = (int(parts[1]), parts[2], parts[3], parts[4].strip())
        return rows

    def check_lsblk(self, name, size, ro, removable):
        rows = self.lsblk()
        want = (size, str(ro), str(removable), "QEMU QEMU HARDDISK")
        if rows.get(name) != want:
            self.fail(f"lsblk shows {rows.get(name)} for {name}, expected {want}")

    def sum(self, name, lba, count, data, why):
        text = self.run(f"blk sum {name} {lba} {count}", " MB/s", why, 60)
        m = re.search(r"sha512 ([0-9a-f]{128}) (\d+) bytes in (\d+) us, ([\d.]+) MB/s", text)
        if not m or m.group(1) != sha(data):
            self.fail(f"{why}: the data read back does not match the image")
        if count * BLOCK >= 1 << 20:
            self.rates.append(f"{name} {count * BLOCK >> 20} MiB read at {m.group(4)} MB/s")

    def fill(self, name, lba, count, seed, why):
        text = self.run(f"blk fill {name} {lba} {count} {seed}", " MB/s", why, 60)
        m = re.search(r"sha512 ([0-9a-f]{128}) .* ([\d.]+) MB/s", text)
        if not m or m.group(1) != sha(pattern(lba * BLOCK, count * BLOCK, seed)):
            self.fail(f"{why}: wrong data written")
        if count * BLOCK >= 1 << 20:
            self.rates.append(f"{name} {count * BLOCK >> 20} MiB written at {m.group(2)} MB/s")

    def plug(self, drive, path, device, attached, extra=""):
        self.monitor(f"drive_add 0 if=none,id={drive},format=raw,file={path}")
        start = len(self.out)
        self.monitor(f"device_add usb-storage,drive={drive},id={drive}{extra}")
        self.expect(attached, f"plugged-in stick {device} was not found", 20, start)

    def unplug_busy(self, name, drive, count):
        start = len(self.out)
        self.write(f"blk sum {name} 0 {count} 1000\r")
        self.expect(" MB/s", f"reading {name} did not start", 30, start)
        unplugged = time.time()
        self.monitor(f"device_del {drive}")
        self.expect(f"blk: {name}: the device was removed", f"unplugging {name} during a read was not reported", 20, start)
        if time.time() - unplugged > 5:
            self.fail(f"unplugging {name} during a read took {time.time() - unplugged:.1f} s to notice")
        self.rates.append(f"{name} unplugged mid-read, noticed in {time.time() - unplugged:.2f} s")
        self.expect(f"{name}: 46f4:0001 disconnected", f"unplugging {name} during a read was not noticed", 20, start)
        self.expect("# ", "no prompt after unplugging during a read", 10, start)
        if name in self.lsblk():
            self.fail(f"{name} is still listed after it was unplugged")

    def finish(self):
        start = len(self.out)
        self.write("poweroff\r")
        self.expect("input test: done", "poweroff did not end the test", 20, start)
        self.proc.wait(timeout=20)
        self.pump(None, 1)
        if self.proc.returncode != 0:
            self.fail(f"kernel exited with {self.proc.returncode}")

    def close(self):
        if self.mon:
            self.mon.close()
        if self.proc.poll() is None:
            self.proc.kill()


def image(path, size, data=b""):
    with open(path, "wb") as f:
        f.write(data)
        f.truncate(size)


def check_file(path, expect, why):
    with open(path, "rb") as f:
        got = f.read(len(expect))
    if got != expect:
        print(f"\nFAIL: {why}")
        raise SystemExit(1)


def drive(name, path, extra=""):
    return ["-drive", f"if=none,id={name},format=raw,file={path}{extra}"]


def virt(qemu, root):
    a, b, c = (os.path.join(root, n) for n in ("a.raw", "b.raw", "c.raw"))
    data_a, data_b = os.urandom(64 << 20), os.urandom(8 << 20)
    image(a, len(data_a), data_a)
    image(b, len(data_b), data_b)
    edge = (1 << 32) * BLOCK
    near = os.urandom(64 << 10)
    big = (1 << 41) + (64 << 20)
    image(c, big)
    with open(c, "r+b") as f:
        f.seek(edge - len(near) // 2)
        f.write(near)
    usb = [
        "-device", "usb-hub,bus=usb-bus.0,port=1",
        "-device", "usb-kbd,bus=usb-bus.0,port=1.1,id=kbd",
        "-device", "usb-mouse,bus=usb-bus.0,port=2",
        *drive("a", a), "-device", "usb-storage,drive=a,id=a,bus=usb-bus.0,port=3,removable=on",
        *drive("b", b, ",readonly=on"), "-device", "usb-storage,drive=b,id=b,bus=usb-bus.0,port=1.2",
    ]
    g = Guest(qemu + usb, root)
    try:
        g.expect("usb0-3: QEMU QEMU HARDDISK, 67.1 MB, removable", "the SuperSpeed stick was not found at boot", 30)
        g.expect("usb0-5.2: QEMU QEMU HARDDISK, 8.4 MB, read-only", "the read-only full-speed stick was not found", 30)
        g.login()
        g.run("lsusb", "46f4:0001  mass storage        SuperSpeed  usb0-3", "lsusb did not show a SuperSpeed stick")
        g.check_lsblk("usb0-3", 64 << 20, 0, 1)
        g.check_lsblk("usb0-5.2", 8 << 20, 1, 0)
        g.run("lsblk", "usb0-3    64M  0         1 QEMU QEMU HARDDISK", "lsblk did not show sizes")
        g.sum("usb0-3", 0, len(data_a) // BLOCK, data_a, "reading all of the SuperSpeed stick")
        g.sum("usb0-3", 7, 3, data_a[7 * BLOCK:10 * BLOCK], "reading three blocks")
        g.sum("usb0-5.2", 0, len(data_b) // BLOCK, data_b, "reading the full-speed stick")
        g.fill("usb0-3", 1000, 32768, 11, "writing 16 MiB to the SuperSpeed stick")
        g.sum("usb0-3", 1000, 32768, pattern(1000 * BLOCK, 32768 * BLOCK, 11), "reading back what was written")
        g.run("blk fill usb0-5.2 0 8 1", "blk: usb0-5.2: the device is write-protected", "a read-only stick took a write")
        g.plug("c", c, "usb0-4", "usb0-4: QEMU QEMU HARDDISK, 2.2 TB", ",bus=usb-bus.0,port=4")
        g.check_lsblk("usb0-4", big, 0, 0)
        first = (edge - len(near) // 2) // BLOCK
        g.sum("usb0-4", first, len(near) // BLOCK, near, "reading across block 2^32 (READ(10) and READ(16))")
        g.fill("usb0-4", (1 << 32) - 4, 12, 5, "writing across block 2^32 (WRITE(10) and WRITE(16))")
        g.unplug_busy("usb0-4", "c", 131072)
        g.typed("echo kbd ok\n", "\r\nkbd ok\r\n", "the keyboard stopped working after a stick was unplugged mid-read")
        start = len(g.out)
        g.monitor("device_del a")
        g.expect("usb0-3: 46f4:0001 disconnected", "unplugging an idle stick was not noticed", 20, start)
        if "usb0-3" in g.lsblk():
            g.fail("usb0-3 is still listed after it was unplugged")
        g.plug("a2", a, "usb0-3", "usb0-3: QEMU QEMU HARDDISK, 67.1 MB, removable", ",bus=usb-bus.0,port=3,removable=on")
        g.sum("usb0-3", 1000, 32768, pattern(1000 * BLOCK, 32768 * BLOCK, 11), "reading the written data after a re-plug")
        g.typed("echo still ok\n", "\r\nstill ok\r\n", "the keyboard stopped working")
        g.finish()
    finally:
        g.close()
    expect_a = bytearray(data_a)
    expect_a[1000 * BLOCK:(1000 + 32768) * BLOCK] = pattern(1000 * BLOCK, 32768 * BLOCK, 11)
    check_file(a, bytes(expect_a), "the data written to the SuperSpeed stick is not in its image")
    check_file(b, data_b, "the read-only stick's image changed")
    with open(c, "rb") as f:
        f.seek(((1 << 32) - 4) * BLOCK)
        if f.read(12 * BLOCK) != pattern(((1 << 32) - 4) * BLOCK, 12 * BLOCK, 5):
            print("\nFAIL: the data written across block 2^32 is not in the image")
            raise SystemExit(1)
    return g.rates


def pi3_root(qemu, root):
    d = os.path.join(root, "d.raw")
    data = os.urandom(32 << 20)
    image(d, len(data), data)
    usb = [*drive("d", d), "-device", "usb-storage,drive=d,id=d,bus=usb-bus.0,port=1"]
    g = Guest(qemu + usb, root)
    try:
        g.expect("usb0-1: QEMU QEMU HARDDISK, 33.6 MB", "the high-speed stick was not found at boot", 30)
        g.login()
        g.run("lsusb", "46f4:0001  mass storage        high speed  usb0-1", "lsusb did not show a high-speed stick")
        g.check_lsblk("usb0-1", 32 << 20, 0, 0)
        g.sum("usb0-1", 0, len(data) // BLOCK, data, "reading all of the high-speed stick")
        g.fill("usb0-1", 333, 8192, 3, "writing 4 MiB to the high-speed stick")
        g.sum("usb0-1", 333, 8192, pattern(333 * BLOCK, 8192 * BLOCK, 3), "reading back what was written")
        g.unplug_busy("usb0-1", "d", 65536)
        g.plug("d2", d, "usb0-1", "usb0-1: QEMU QEMU HARDDISK, 33.6 MB", ",bus=usb-bus.0,port=1")
        g.sum("usb0-1", 333, 8192, pattern(333 * BLOCK, 8192 * BLOCK, 3), "reading the written data after a re-plug")
        g.finish()
    finally:
        g.close()
    expect = bytearray(data)
    expect[333 * BLOCK:(333 + 8192) * BLOCK] = pattern(333 * BLOCK, 8192 * BLOCK, 3)
    check_file(d, bytes(expect), "the data written to the high-speed stick is not in its image")
    return g.rates


def pi3_hub(qemu, root):
    e = os.path.join(root, "e.raw")
    data = os.urandom(8 << 20)
    image(e, len(data), data)
    usb = ["-device", "usb-kbd,id=kbd", "-device", "usb-mouse"]
    g = Guest(qemu + usb, root)
    try:
        g.login()
        g.plug("e", e, "usb0-1.3", "usb0-1.3: QEMU QEMU HARDDISK, 8.4 MB")
        g.sum("usb0-1.3", 0, len(data) // BLOCK, data, "reading all of the full-speed stick")
        g.fill("usb0-1.3", 5, 2048, 9, "writing 1 MiB to the full-speed stick")
        g.unplug_busy("usb0-1.3", "e", 16384)
        g.typed("echo kbd ok\n", "\r\nkbd ok\r\n", "the keyboard stopped working after a stick was unplugged mid-read")
        g.finish()
    finally:
        g.close()
    expect = bytearray(data)
    expect[5 * BLOCK:(5 + 2048) * BLOCK] = pattern(5 * BLOCK, 2048 * BLOCK, 9)
    check_file(e, bytes(expect), "the data written to the full-speed stick is not in its image")
    return g.rates


def main():
    board, qemu = sys.argv[1], sys.argv[2:]
    root = tempfile.mkdtemp(prefix="bramble-storage-")
    try:
        if board == "virt":
            rates = virt(qemu, root)
            what = "SuperSpeed, full speed behind a hub, read-only, 2 TiB+ (READ/WRITE(16))"
        elif board == "pi3":
            rates = pi3_root(qemu, root) + pi3_hub(qemu, root)
            what = "high speed on the root port, full speed behind a hub"
        else:
            print(f"no storage test for {board}")
            return 1
    finally:
        shutil.rmtree(root, ignore_errors=True)
    print()
    for r in rates:
        print(f"  {r}")
    print(f"PASS: USB storage on {board}: {what}; lsblk, reads, writes, hot-plug, unplug while idle and mid-read, keyboard")
    return 0


if __name__ == "__main__":
    sys.exit(main())
