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

TIMEOUT = 300
BLOCK = 512
MIB = 1 << 20
GIB = 1 << 30
MHZ = 50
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


def size_text(n):
    for unit, name in ((10**12, "TB"), (10**9, "GB"), (10**6, "MB"), (10**3, "kB")):
        if n >= unit:
            tenths = (n * 10 + unit // 2) // unit
            return f"{tenths // 10}.{tenths % 10} {name}"
    return f"{n} bytes"


class Image:
    def __init__(self, path, size, regions):
        self.path, self.size, self.blocks = path, size, size // BLOCK
        self.regions = []
        self.writes = []
        with open(path, "wb") as f:
            f.truncate(size)
            for offset, length in regions:
                data = bytearray(os.urandom(length))
                if offset == 0:
                    data[510:512] = b"\0\0"
                f.seek(offset)
                f.write(data)
                self.regions.append((offset, bytes(data)))

    def expect(self, offset, length):
        out = bytearray(length)
        for start, data in self.regions:
            lo, hi = max(offset, start), min(offset + length, start + len(data))
            if lo < hi:
                out[lo - offset:hi - offset] = data[lo - start:hi - start]
        for lba, count, seed in self.writes:
            start, end = lba * BLOCK, (lba + count) * BLOCK
            lo, hi = max(offset, start), min(offset + length, end)
            if lo < hi:
                out[lo - offset:hi - offset] = pattern(lo, hi - lo, seed)
        return bytes(out)

    def spans(self):
        guard = 64 << 10
        spans = [(o, len(d)) for o, d in self.regions]
        spans += [(lba * BLOCK, count * BLOCK) for lba, count, _ in self.writes]
        out = []
        for offset, length in spans:
            lo, hi = max(0, offset - guard), min(self.size, offset + length + guard)
            out.append((lo, hi - lo))
        if self.size <= 2 * GIB:
            out = [(0, self.size)]
        return out

    def verify(self):
        with open(self.path, "rb") as f:
            for offset, length in self.spans():
                for at in range(offset, offset + length, 64 * MIB):
                    n = min(64 * MIB, offset + length - at)
                    f.seek(at)
                    if f.read(n) != self.expect(at, n):
                        return f"the image differs from what was written near byte {at}"
        return None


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

    def run(self, command, expect, why, seconds=60):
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

    def input_works(self, why):
        self.typed("echo kbd ok\n", "\r\nkbd ok\r\n", f"the keyboard stopped working {why}")
        start = len(self.out)
        self.monitor("mouse_move 30 20")
        self.expect("mouse 30 20", f"the mouse stopped working {why}", 10, start)

    def lsblk(self):
        text = self.run("lsblk -b", "lsblk -b", "lsblk did not run")
        rows = {}
        for line in text.splitlines():
            parts = line.split(None, 4)
            if len(parts) == 5 and parts[0] == "mmc0":
                rows[parts[0]] = (int(parts[1]), parts[2], parts[3], parts[4].strip())
        return rows

    def sum(self, lba, count, data, why, rate=False):
        text = self.run(f"blk sum mmc0 {lba} {count}", " MB/s", why, 120)
        m = re.search(r"sha512 ([0-9a-f]{128}) (\d+) bytes in (\d+) us, ([\d.]+) MB/s", text)
        if not m or m.group(1) != sha(data):
            self.fail(f"{why}: the data read back does not match the image")
        if rate:
            self.rates.append(f"{count * BLOCK >> 20} MiB read at {m.group(4)} MB/s")

    def fill(self, img, lba, count, seed, why, rate=False):
        text = self.run(f"blk fill mmc0 {lba} {count} {seed}", " MB/s", why, 120)
        m = re.search(r"sha512 ([0-9a-f]{128}) .* ([\d.]+) MB/s", text)
        if not m or m.group(1) != sha(pattern(lba * BLOCK, count * BLOCK, seed)):
            self.fail(f"{why}: wrong data written")
        img.writes.append((lba, count, seed))
        if rate:
            self.rates.append(f"{count * BLOCK >> 20} MiB written at {m.group(2)} MB/s")

    def refused(self, command, why):
        self.run(command, "blk: mmc0: block outside the device", why)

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


def controller_args(board):
    return ["-device", "sdhci-pci,sd-spec-version=3"] if board == "virt" else []


def card_args(board, path):
    if board == "pi3":
        return ["-drive", f"if=sd,format=raw,file={path}"]
    bus = "" if board == "virt" else ",bus=/generic-sdhci/sd-bus"
    return controller_args(board) + ["-drive", f"if=none,id=card,format=raw,file={path}", "-device", f"sd-card,drive=card{bus}"]


def usb_args(board):
    return ["-device", "usb-kbd,id=kbd", "-device", "usb-mouse"] if board == "pi3" else []


def attach_line(kind, size):
    return f'mmc0: SD card {kind} "QEMU!", {size_text(size)}, 4-bit {MHZ} MHz'


def no_card(board, qemu, root):
    g = Guest(qemu + controller_args(board) + usb_args(board), root)
    try:
        g.expect("mmc0: no SD card", "a boot without an SD card did not say so", 30)
        if board != "pi3":
            g.expect("ready in", "a boot without an SD card did not finish", 30)
            g.proc.wait(timeout=20)
            g.pump(None, 1)
            if g.proc.returncode != 0:
                g.fail(f"a boot without an SD card exited with {g.proc.returncode}")
            if b"mount: mmc0" in g.out:
                g.fail("a missing SD card was mounted")
            return
        g.login()
        if g.lsblk():
            g.fail("lsblk lists mmc0 without an SD card")
        g.input_works("without an SD card")
        g.finish()
    finally:
        g.close()


def full(board, qemu, root, name, size, kind):
    path = os.path.join(root, name)
    last = size - MIB
    img = Image(path, size, [(0, 16 * MIB), (size // 2, MIB), (last, MIB)])
    blocks = img.blocks
    g = Guest(qemu + card_args(board, path) + usb_args(board), root)
    try:
        g.expect(attach_line(kind, size), f"the {kind} card was not attached", 30)
        g.login()
        rows = g.lsblk()
        if rows.get("mmc0") != (size, "0", "0", "QEMU!"):
            g.fail(f"lsblk shows {rows.get('mmc0')} for mmc0")
        g.sum(0, 1, img.expect(0, BLOCK), "reading one block")
        g.sum(7, 3, img.expect(7 * BLOCK, 3 * BLOCK), "reading three blocks")
        g.sum(0, 32768, img.expect(0, 16 * MIB), "reading 16 MiB", rate=True)
        g.sum(blocks // 2 - 5, 300, img.expect((blocks // 2 - 5) * BLOCK, 300 * BLOCK), "reading across the middle")
        g.sum(blocks - 1, 1, img.expect(size - BLOCK, BLOCK), "reading the last block")
        g.sum(blocks - 2048, 2048, img.expect(last, MIB), "reading the last MiB")
        g.refused(f"blk sum mmc0 {blocks} 1", "a read past the end was not refused")
        g.refused(f"blk sum mmc0 {blocks - 1} 2", "a read running past the end was not refused")
        g.fill(img, 5, 1, 3, "writing one block")
        g.fill(img, 1000, 32768, 11, "writing 16 MiB", rate=True)
        g.fill(img, 123457, 3001, 7, "writing an unaligned range")
        g.fill(img, blocks // 2 + 17, 513, 9, "writing across the middle")
        g.fill(img, blocks - 1, 1, 21, "writing the last block")
        g.fill(img, blocks - 300, 299, 23, "writing up to the block before the last")
        g.refused(f"blk fill mmc0 {blocks} 1 1", "a write past the end was not refused")
        g.refused(f"blk fill mmc0 {blocks - 2} 3 1", "a write running past the end was not refused")
        g.sum(0, 1, img.expect(0, BLOCK), "reading block 0 after writes")
        g.sum(5, 1, img.expect(5 * BLOCK, BLOCK), "reading back one block")
        g.sum(1000, 32768, img.expect(1000 * BLOCK, 16 * MIB), "reading back 16 MiB")
        g.sum(123456, 3003, img.expect(123456 * BLOCK, 3003 * BLOCK), "reading back the unaligned range")
        g.sum(blocks - 2048, 2048, img.expect(last, MIB), "reading back the last MiB")
        if board == "pi3":
            g.input_works("after SD card reads and writes")
        g.finish()
    finally:
        g.close()
    why = img.verify()
    if why:
        print(f"\nFAIL: {kind} card: {why}")
        raise SystemExit(1)
    return [f"{kind} {size >> 30} GiB: {r}" for r in g.rates]


def edges(board, qemu, root, name, size, kind):
    path = os.path.join(root, name)
    img = Image(path, size, [(0, MIB), (size - MIB, MIB)])
    blocks = img.blocks
    g = Guest(qemu + card_args(board, path) + usb_args(board), root)
    try:
        g.expect(attach_line(kind, size), f"the {kind} card was not attached", 30)
        g.login()
        rows = g.lsblk()
        if rows.get("mmc0") != (size, "0", "0", "QEMU!"):
            g.fail(f"lsblk shows {rows.get('mmc0')} for mmc0")
        g.sum(0, 2048, img.expect(0, MIB), "reading the first MiB")
        g.sum(blocks - 2048, 2048, img.expect(size - MIB, MIB), "reading the last MiB")
        g.fill(img, blocks - 1, 1, 31, "writing the last block")
        g.fill(img, blocks - 1000, 999, 33, "writing up to the last block")
        g.fill(img, 77, 700, 35, "writing near the start")
        g.refused(f"blk sum mmc0 {blocks} 1", "a read past the end was not refused")
        g.sum(blocks - 2048, 2048, img.expect(size - MIB, MIB), "reading back the last MiB")
        g.sum(0, 2048, img.expect(0, MIB), "reading back the first MiB")
        g.finish()
    finally:
        g.close()
    why = img.verify()
    if why:
        print(f"\nFAIL: {kind} card: {why}")
        raise SystemExit(1)


def removal(board, qemu, root):
    path = os.path.join(root, "r.raw")
    size = GIB
    img = Image(path, size, [(0, 4 * MIB)])
    g = Guest(qemu + card_args(board, path) + usb_args(board), root)
    drive = "sd0" if board == "pi3" else "card"
    try:
        g.expect(attach_line("SDSC", size), "the card for the removal test was not attached", 30)
        g.login()
        g.sum(0, 8192, img.expect(0, 4 * MIB), "reading before the card is removed")
        start = len(g.out)
        g.write("blk sum mmc0 0 8192 1000\r")
        g.expect(" MB/s", "a long read did not start", 30, start)
        pulled = time.time()
        g.monitor(f"eject -f {drive}")
        g.expect("blk: mmc0: input/output error", "pulling the card mid-read was not reported", 30, start)
        took = time.time() - pulled
        g.expect("# ", "no prompt after the card was pulled", 10, start)
        g.rates.append(f"card pulled mid-read, error returned in {took:.2f} s")
        if board == "pi3":
            g.input_works("after the card was pulled")
        g.run("blk sum mmc0 0 8", "blk: mmc0: input/output error", "a read with no card did not fail")
        g.monitor(f"change {drive} {path} raw")
        time.sleep(11)
        start = len(g.out)
        g.sum(0, 8192, img.expect(0, 4 * MIB), "reading after the card was put back")
        if b"mmc0: reinitialised the SD card" not in g.out[start:]:
            g.fail("the card was not reinitialised after it was put back")
        g.fill(img, 100, 64, 41, "writing after the card was put back")
        g.finish()
    finally:
        g.close()
    why = img.verify()
    if why:
        print(f"\nFAIL: removal test: {why}")
        raise SystemExit(1)
    return g.rates


def main():
    global MHZ
    board, qemu = sys.argv[1], sys.argv[2:]
    MHZ = 26 if board == "virt" else 50
    if board not in ("pi3", "pi4", "virt"):
        print(f"no SD card test for {board}")
        return 1
    root = tempfile.mkdtemp(prefix="bramble-sd-")
    try:
        no_card(board, qemu, root)
        rates = full(board, qemu, root, "a.raw", GIB, "SDSC")
        rates += full(board, qemu, root, "b.raw", 4 * GIB, "SDHC")
        edges(board, qemu, root, "c.raw", 2 * GIB, "SDSC")
        edges(board, qemu, root, "d.raw", 64 * GIB, "SDXC")
        rates += removal(board, qemu, root)
    finally:
        shutil.rmtree(root, ignore_errors=True)
    print()
    for r in rates:
        print(f"  {r}")
    controller = {"pi3": "SDHOST", "pi4": "EMMC2", "virt": "sdhci-pci"}[board]
    print(
        f"PASS: SD card on {board} ({controller}): no card, SDSC 1 and 2 GiB, SDHC 4 GiB, SDXC 64 GiB; "
        "single, multi-block, unaligned and last-block reads and writes checked in the images, "
        "ranges past the end refused, card pulled mid-read and put back"
        + (", keyboard and mouse" if board == "pi3" else "")
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
