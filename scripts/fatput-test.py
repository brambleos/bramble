#!/usr/bin/env python3
"""Test scripts/fatput.py: build a card image, put three files on it, then
verify with fsck_msdos, an independent FAT32 reader, and refusal cases."""
import hashlib
import os
import re
import struct
import subprocess
import sys
import tempfile

START = 2048
SECTORS = 522240
HERE = os.path.dirname(os.path.abspath(__file__))
FATPUT = os.path.join(HERE, "fatput.py")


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
    mbr[446:462] = bytes([0, 0, 0, 0, 0x0C, 0, 0, 0]) + struct.pack("<II", START, SECTORS)
    mbr[510:512] = b"\x55\xaa"
    with open(path, "wb") as f:
        f.write(mbr)
        f.write(bytes((START - 1) * 512))
        f.write(open(part, "rb").read())
        f.truncate(256 << 20)
    os.remove(part)
    return path


def fatput(sd, source, name):
    return subprocess.run([sys.executable, "-I", FATPUT, sd, str(START), source, name],
                          capture_output=True, text=True)


# --- a small independent FAT32 reader --------------------------------------

class Reader:
    def __init__(self, path):
        self.f = open(path, "rb")
        boot = self.f.read(512)
        if boot[82:87] != b"FAT32":
            fail("extracted partition is not FAT32")
        self.spc = boot[13]
        self.reserved = struct.unpack_from("<H", boot, 14)[0]
        self.nfats = boot[16]
        self.fat_size = struct.unpack_from("<I", boot, 36)[0]
        self.root = struct.unpack_from("<I", boot, 44)[0]
        total = struct.unpack_from("<I", boot, 32)[0]
        self.clusters = (total - self.reserved - self.nfats * self.fat_size) // self.spc
        self.first_data = self.reserved + self.nfats * self.fat_size
        self.f.seek(self.reserved * 512)  # boot sector already consumed by read(512)
        self.fat = self.f.read(self.fat_size * 512)

    def fat_get(self, c):
        return struct.unpack_from("<I", self.fat, c * 4)[0] & 0x0FFFFFFF

    def cluster_at(self, c, n=1):
        self.f.seek((self.first_data + (c - 2) * self.spc) * 512)
        return self.f.read(n * self.spc * 512)

    def chain(self, first):
        out = []
        c = first
        while 2 <= c <= self.clusters + 1:
            out.append(c)
            c = self.fat_get(c)
            if c >= self.clusters + 2:
                break
        return out

    def root_entries(self):
        ents = []
        for c in self.chain(self.root):
            data = self.cluster_at(c)
            for i in range(0, len(data), 32):
                ents.append(data[i:i + 32])
        return ents

    def find(self, name):
        """Return (first_cluster, size) for the file whose long name matches."""
        lfn = {}
        for e in self.root_entries():
            if e[0] == 0xE5:  # deleted entry (or filler), never live LFN
                lfn = {}
                continue
            if e[0] == 0x00:
                lfn = {}
                continue
            if e[11] == 0x0F:
                ordn = e[0] & 0x3F
                lfn[ordn] = e[1:11] + e[14:26] + e[28:32]
                continue
            if e[11] & 0x08:
                lfn = {}
                continue
            long = None
            if lfn:
                raw = b"".join(lfn[k] for k in sorted(lfn))
                long = raw.decode("utf-16-le", "ignore").split("\x00")[0]
                lfn = {}
            if long and long.lower() == name.lower():
                hi = struct.unpack_from("<H", e, 20)[0]
                lo = struct.unpack_from("<H", e, 26)[0]
                first = (hi << 16) | lo
                size = struct.unpack_from("<I", e, 28)[0]
                return first, size
        return None

    def read_file(self, name):
        hit = self.find(name)
        if hit is None:
            fail("reader could not find %s in the root folder" % name)
        first, size = hit
        out = b""
        for c in self.chain(first):
            out += self.cluster_at(c)
            if len(out) >= size:
                break
        return out[:size]


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def main():
    tmp = tempfile.mkdtemp(prefix="fatput-test-")
    sd = card(tmp)

    big = os.urandom(10 << 20)
    big_path = os.path.join(tmp, "big.bin")
    with open(big_path, "wb") as f:
        f.write(big)
    hello_path = os.path.join(tmp, "hello-src.txt")
    with open(hello_path, "wb") as f:
        f.write(b"hello")
    second = os.urandom(3 << 20)
    second_path = os.path.join(tmp, "second.bin")
    with open(second_path, "wb") as f:
        f.write(second)

    r = fatput(sd, big_path, "bramble-devtools.cpio")
    if r.returncode != 0:
        fail("fatput failed for the 10 MB file: " + r.stdout + r.stderr)
    r = fatput(sd, hello_path, "hello.txt")
    if r.returncode != 0:
        fail("fatput failed for hello.txt: " + r.stdout + r.stderr)
    r = fatput(sd, second_path, "second-long-name.bin")
    if r.returncode != 0:
        fail("fatput failed for the 3 MB file: " + r.stdout + r.stderr)

    # fsck_msdos on the extracted partition (absolute path).
    part = os.path.join(tmp, "check.img")
    with open(sd, "rb") as f:
        f.seek(START * 512)
        with open(part, "wb") as g:
            g.write(f.read(SECTORS * 512))
    fs = subprocess.run(["fsck_msdos", "-n", os.path.abspath(part)], capture_output=True, text=True)
    # fsck always prints a "Warning: N files, ... free" summary line; anything
    # else that looks like a warning or error is a real problem.
    bad = [ln for ln in fs.stdout.splitlines()
           if ("Warning" in ln or "error" in ln.lower())
           and not re.match(r"^Warning: \d+ files?, .*free \(\d+ clusters\)$", ln.strip())]
    if fs.returncode != 0 or bad:
        fail("fsck_msdos found problems (rc=%d):\n%s%s" % (fs.returncode, fs.stdout, fs.stderr))

    # Read the files back and compare bytes.
    rd = Reader(part)
    for name, want in (("bramble-devtools.cpio", big), ("hello.txt", b"hello"),
                       ("second-long-name.bin", second)):
        got = rd.read_file(name)
        if got != want:
            fail("content mismatch for %s (%d vs %d bytes)" % (name, len(got), len(want)))

    # Refusal: hello.txt again, image must be byte-identical afterwards.
    before = sha256(sd)
    r = fatput(sd, hello_path, "hello.txt")
    if r.returncode == 0:
        fail("re-adding hello.txt was not refused")
    if sha256(sd) != before:
        fail("image changed after the refusal")

    # Refusal: a file too big for the free space.
    huge_path = os.path.join(tmp, "huge.bin")
    with open(huge_path, "wb") as f:
        f.truncate(300 << 20)
    r = fatput(sd, huge_path, "huge.bin")
    if r.returncode == 0:
        fail("an oversized file was not refused")
    if sha256(sd) != before:
        fail("image changed after the oversized refusal")

    # Refusal: wrong argument count.
    r = subprocess.run([sys.executable, "-I", FATPUT, sd, str(START)], capture_output=True, text=True)
    if r.returncode == 0:
        fail("wrong argument count was not refused")

    print("PASS")


if __name__ == "__main__":
    main()
