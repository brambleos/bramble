#!/usr/bin/env python3
"""Install Bramble onto a machine's own disk in QEMU, then boot that disk alone.

Usage: python3 -I scripts/wyse-install-test.py STICK.img [--target BYTES] [--bus sata|emmc]
       [--timeout S] [--work DIR] [--keep-log FILE] [--disk ID] [--reuse IMAGE]
       python3 -I scripts/wyse-install-test.py --skip-install --reuse IMAGE
       python3 -I scripts/wyse-install-test.py --selftest

Three runs, in order.

Run A boots the stick with an empty disk on q35's AHCI port, the way
scripts/wyse-sata-test.py attaches one. It logs in as root, asks `install -l`
which disks an install could go on, asks that disk what would be erased, starts
the install with the confirmation that answer carried, watches `install status`
until the kernel says the install ended, and powers off.

The image file is then read on this machine, by this script and not by the
kernel that wrote it: the protective record, both GPT headers and both checksums,
the entry array, the FAT32 boot sector and its backup, the FSInfo, the two FAT
copies against each other, and the directory entries with their long names. Each
payload file on the target is compared byte for byte with the same file read out
of the stick image by the same reader.

Run B starts QEMU again with that disk as the only drive, no stick, and looks
for the lines that say the machine started from its own disk, mounted the volume
it was started from, and came up to a login prompt. It logs in, saves a file and
switches the machine off. Run C starts the disk again and wants that file back.

Exit 0 only when every run passes everything. Every QEMU run here has a timeout and
-display none, and the only disk it offers is a file this script made.

With --bus emmc the target is an eMMC behind an sdhci-pci host, as in the Wyse
5070. QEMU's firmware cannot start from one, so run B has the image on AHCI.
"""

import argparse
import hashlib
import os
import re
import select
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import time

QEMU = "qemu-system-x86_64"
CODE_FD = "/opt/homebrew/share/qemu/edk2-x86_64-code.fd"
VARS_FD = "/opt/homebrew/share/qemu/edk2-i386-vars.fd"
ANSI = re.compile(r"\x1b\[[0-9;?]*[a-zA-Z=]")
SECTOR = 512
DEFAULT_TARGET = 8 << 30
# The EFI system partition type, C12A7328-F81F-11D2-BA4B-00A0C93EC93B, in the
# mixed-endian order GPT stores it. Written out here independently of the kernel.
EFI_TYPE = bytes.fromhex("28732ac11ff8d211ba4b00a0c93ec93b")
PAYLOAD = ["bramble-firmware.cpio", "bramble-packages.cpio", "bramble-wyse.img"]

# What the kernel prints, and what each line proves.
LOGIN_RE = re.compile(r"login:")
PASSWORD_RE = re.compile(r"Password:\s*$")
PROMPT_RE = re.compile(r"[#$] $")
ENTRY_RE = re.compile(r"^bramble: x86_64 entry", re.M)
SMP_RE = re.compile(r"smp: (\d+) of \d+ cores online", re.M)
READY_RE = re.compile(r"^ready in (\d+) us", re.M)
# One row of `install -l`: id, name the driver gave it, kind, size.
DISK_RE = re.compile(r"^\s*(\d+)\s+(sata\d+|mmc\d+|emmc)\s+(\S+)\s+([\d.,]+ [KMGT]?B)")
TOKEN_RE = re.compile(r"^token\t([0-9a-f]{16})$", re.M)
STARTED_RE = re.compile(r"^install: installing onto (\S+) \((\w+)\)", re.M)
STAGE_RE = re.compile(r"^install: (erasing the old system|writing the partition table|building the file system|copying the system|putting the loader in place|flushing the disk)$", re.M)
SUCCESS_RE = re.compile(r"^install: (\S+) now holds Bramble", re.M)
FAILED_RE = re.compile(r"^install: failed: (.*)", re.M)
CANCEL_RE = re.compile(r"^install: cancelled", re.M)
TOOK_RE = re.compile(r"^install: took (\d+) us, (\d+) bytes written, (\d+) passes", re.M)
STALLED_RE = re.compile(r"^install: (\S+) stopped answering", re.M)
FATALS = [
    ("panic", re.compile(r"\bpanic\b", re.I)),
    ("fault", re.compile(r"triple fault|double fault|page fault|general protection", re.I)),
    ("firmware exception", re.compile(r"X64 Exception Type")),
    ("out of memory", re.compile(r"out of memory", re.I)),
]
# The stages, in the order the engine runs them. A run that skipped one or ran
# them out of order left the disk in a state nobody signed. Each stage reads
# back its own bytes before the next one starts, so there is no separate
# checking stage: a commit stage's own read-back is the last thing proved.
STAGE_ORDER = [
    "erasing the old system",
    "writing the partition table",
    "building the file system",
    "copying the system",
    "putting the loader in place",
    "flushing the disk",
]
PROMPT = "root@bramble:~# "  # the shell prompt of the session the test drives
# The three places a long-name record holds its 13 UTF-16 units: bytes 1, 3, 5,
# 7, 9 then 14, 16, 18, 20, 22, 24 then 28, 30. Byte 26 belongs to the short
# entry's cluster and is not part of the name.
LFN_FIELDS = (1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30)
# Every word the kernel announces a run with, stages plus how it ends.
INSTALL_STAGES = STAGE_ORDER + ["done", "failed"]


# ---------------------------------------------------------------------------
# reading a raw disk image: GPT, then FAT32, then the files
# ---------------------------------------------------------------------------


class Bad(Exception):
    "The image is not what the install said it wrote."


POLY = 0xEDB88320
_CRCT = []
for _n in range(256):
    _c = _n
    for _ in range(8):
        _c = (_c >> 1) ^ POLY if _c & 1 else _c >> 1
    _CRCT.append(_c & 0xFFFFFFFF)


def crc32(data):
    "ECMA-182 CRC-32, the one GPT uses, as a table."
    crc = 0xFFFFFFFF
    for b in data:
        crc = _CRCT[(crc ^ b) & 0xFF] ^ (crc >> 8)
    return crc ^ 0xFFFFFFFF


class Image:
    "A raw disk image, read a sector at a time."

    def __init__(self, path):
        self.f = open(path, "rb")
        self.size = os.path.getsize(path)
        self.blocks = self.size // SECTOR

    def sector(self, lba, n=1):
        self.f.seek(lba * SECTOR)
        b = self.f.read(n * SECTOR)
        if len(b) != n * SECTOR:
            raise Bad(f"the image ends before sector {lba + n}")
        return b

    def close(self):
        self.f.close()


def read_gpt(img):
    """The one partition of a GPT disk, with both ends of the table checked."""
    mbr = img.sector(0)
    if mbr[510:512] != b"\x55\xAA":
        raise Bad("sector 0 has no boot signature")
    if mbr[450] != 0xEE:
        raise Bad("the protective record does not say type 0xEE")
    hdr = img.sector(1)
    if hdr[:8] != b"EFI PART":
        raise Bad("LBA 1 is not a GPT header")
    if hdr[8:12] != b"\x00\x00\x01\x00":
        raise Bad(f"GPT revision {hdr[8:12]!r}")
    if crc32(hdr[:16] + b"\x00\x00\x00\x00" + hdr[20:92]) != struct.unpack("<I", hdr[16:20])[0]:
        raise Bad("the primary header's checksum does not match the header")
    my, alt, first, last = struct.unpack("<QQQQ", hdr[24:56])
    if my != 1:
        raise Bad(f"the primary header claims to be at LBA {my}")
    entries_lba, count, size = struct.unpack("<QII", hdr[72:88])
    if (count, size) != (128, 128):
        raise Bad(f"the header promises {count} entries of {size} bytes")
    array = img.sector(entries_lba, count * size // SECTOR)
    if crc32(array) != struct.unpack("<I", hdr[88:92])[0]:
        raise Bad("the entry array's checksum does not match the header's")
    back = img.sector(alt)
    if back[:8] != b"EFI PART":
        raise Bad(f"there is no backup header at LBA {alt}")
    if crc32(back[:16] + b"\x00\x00\x00\x00" + back[20:92]) != struct.unpack("<I", back[16:20])[0]:
        raise Bad("the backup header's checksum does not match")
    if struct.unpack("<QQ", back[40:56]) != (first, last):
        raise Bad("the two headers disagree about the usable range")
    if struct.unpack("<Q", back[24:32])[0] != alt or struct.unpack("<Q", back[32:40])[0] != 1:
        raise Bad("the backup header does not name itself and the primary")
    if img.sector(struct.unpack("<Q", back[72:80])[0], count * size // SECTOR) != array:
        raise Bad("the backup entry array differs from the primary")
    used = [array[i * size : (i + 1) * size] for i in range(count) if array[i * size : i * size + 16] != b"\x00" * 16]
    if len(used) != 1:
        raise Bad(f"{len(used)} partition entries are in use, and an install writes one")
    e = used[0]
    start, end = struct.unpack("<QQ", e[32:48])
    return {
        "first": first,
        "last": last,
        "start": start,
        "end": end,
        "name": e[56 : 56 + 72].decode("utf-16-le").rstrip("\x00"),
        "type": e[:16],
        "guid": e[16:32],
        "disk_guid": hdr[56:72],
    }


class Fat32:
    """The FAT32 volume in one partition: the geometry, the tables, and the
    entries of a directory."""

    def __init__(self, img, part):
        self.img = img
        self.base = part["start"]
        b = img.sector(self.base)
        if b[510:512] != b"\x55\xAA":
            raise Bad("the partition's boot sector carries no signature")
        if b[82:90] != b"FAT32   ":
            raise Bad(f"the volume is not FAT32 (the boot sector says {b[82:90]!r})")
        self.spc = b[13]
        self.reserved = struct.unpack("<H", b[14:16])[0]
        self.fats = b[16]
        self.sectors = struct.unpack("<I", b[32:36])[0]
        self.fat_sectors = struct.unpack("<I", b[36:40])[0]
        self.root = struct.unpack("<I", b[44:48])[0]
        self.label = b[71:82].decode("latin1").rstrip()
        self.fsinfo = struct.unpack("<H", b[48:50])[0]
        self.backup = struct.unpack("<H", b[50:52])[0]
        if self.sectors != part["end"] - part["start"] + 1:
            raise Bad("the boot sector and the partition entry disagree about its size")
        if self.fats != 2 or not self.spc or self.spc & (self.spc - 1):
            raise Bad(f"{self.fats} FAT copies and {self.spc} sectors per cluster")
        if self.reserved < 32:
            raise Bad(f"only {self.reserved} reserved sectors")
        self.clusters = (self.sectors - self.reserved - self.fats * self.fat_sectors) // self.spc + 2
        if not 65525 < self.clusters < 0xFFFFFFF6:
            raise Bad(f"{self.clusters} clusters is not a FAT32 volume")
        info = img.sector(self.base + self.fsinfo)
        if struct.unpack("<I", info[0:4])[0] != 0x41615252 or struct.unpack("<I", info[484:488])[0] != 0x61417272:
            raise Bad("the FSInfo sector carries no signature")
        self.free, self.next_free = struct.unpack("<II", info[488:496])
        if self.free > self.clusters - 2:
            raise Bad(f"FSInfo claims {self.free} free of {self.clusters} clusters")
        boot = img.sector(self.base + self.backup)
        if boot[:92] != b[:92] or boot[510:512] != b"\x55\xAA":
            raise Bad("the backup boot sector is not a copy of the boot sector")
        for n in range(self.fats):
            head = img.sector(self.base + self.reserved + n * self.fat_sectors)[:8]
            if head[:4] != head[4:8] or struct.unpack("<I", head[:4])[0] & 0x0FFFFFF8 != 0x0FFFFFF8:
                raise Bad(f"FAT copy {n} does not begin with the medium descriptor")

    def entry(self, cluster):
        """One FAT32 entry: four bytes at 4*cluster into the copy."""
        b = self.img.sector(self.base + self.reserved + cluster // 128)
        at = (cluster % 128) * 4
        return struct.unpack("<I", b[at : at + 4])[0] & 0x0FFFFFFF

    def chain(self, first, want):
        out = []
        c = first
        while c < 0x0FFFFFF8 and len(out) < want:
            out.append(c)
            c = self.entry(c)
        if len(out) != want:
            raise Bad(f"the chain from cluster {first} ended after {len(out)} of {want} clusters")
        return out

    def data(self, first, size):
        if size == 0:
            return b""
        per = self.spc * SECTOR
        out = bytearray()
        for c in self.chain(first, -(-size // per)):
            out += self.img.sector(self.base + self.reserved + self.fats * self.fat_sectors + (c - 2) * self.spc, self.spc)
        return bytes(out[:size])

    def directory(self, cluster=None, limit=32):
        """The entries of a directory, long names joined to their short ones:
        name -> {dir, cluster, size}, without the label and the two dots. The
        root's cluster comes from the boot sector; a subdirectory's from its
        entry. The walk follows the chain, because a folder with many files has
        one, and stops at the first empty slot."""
        out = {}
        parts = []
        c = self.root if cluster is None else cluster
        seen = 0
        while c < 0x0FFFFFF8 and seen < limit:
            region = self.img.sector(self.base + self.reserved + self.fats * self.fat_sectors + (c - 2) * self.spc, self.spc)
            i = 0
            while i + 32 <= len(region):
                e = region[i : i + 32]
                i += 32
                if e[0] == 0x00:
                    return out
                if e[0] == 0xE5:
                    continue
                if e[11] == 0x0F:
                    parts.append(e)
                    continue
                if e[11] & 0x08:  # the volume label, not a file
                    parts = []
                    continue
                name = short_name(e[0:11])
                if parts:
                    # The records of one long name, in order: the sequence runs
                    # down the file and up the name, so the last record of the
                    # name (the one with 0x40 set) is the last in the sorted
                    # list. A record whose checksum is not the short entry's is
                    # left of another name's tail, and is not used.
                    parts.sort(key=lambda q: q[0] & 0x1F)
                    units = []
                    for q in parts:
                        for j in LFN_FIELDS:
                            units += list(q[j : j + 2])
                    text = bytes(units).decode("utf-16-le", "ignore").split("\x00")[0].replace("\uffff", "")
                    if (parts[-1][0] & 0x40 and text and (parts[0][0] & 0x1F) == 1
                            and all(q[13] == lfn_sum(e) for q in parts)):
                        name = text
                parts = []
                if e[11] == 0x08 or name in (".", ".."):
                    continue
                out[name] = {
                    "dir": bool(e[11] & 0x10),
                    # The cluster is split: the high half at 20, the low at 26.
                    "cluster": (struct.unpack_from("<H", e, 20)[0] << 16) | struct.unpack_from("<H", e, 26)[0],
                    "size": struct.unpack_from("<I", e, 28)[0],
                }
            c = self.entry(c)
            seen += 1
        return out

    def agree(self):
        """Both FAT copies must hold the same table."""
        total = self.fat_sectors * SECTOR
        at = 0
        while at < total:
            take = min(64 << 10, total - at)
            n = -(-take // SECTOR)
            a = self.img.sector(self.base + self.reserved + at // SECTOR, n)[:take]
            b = self.img.sector(self.base + self.reserved + self.fat_sectors + at // SECTOR, n)[:take]
            if a != b:
                return f"the two FAT copies differ at byte {at}"
            at += take
        return None


def pad(name, ext=""):
    "An 8.3 field, padded with spaces to its eleven bytes."
    return (name.ljust(8) + ext.ljust(3)).encode("latin1")


def lfn_sum(short):
    """The checksum a long-name record carries for an 8.3 name: the bytes of
    the name folded through a rotate-add."""
    total = 0
    for b in short[:11]:
        total = ((total >> 1) + ((total & 1) << 7) + b) & 0xFF
    return total


def short_name(raw):
    """The 8.3 name of an entry: eight bytes, then three, spaces at the end."""
    base = raw[:8].decode("latin1").rstrip(" ")
    ext = raw[8:11].decode("latin1").rstrip(" ")
    if raw[0] == 0x05:
        base = "\xE5" + base[1:]
    return f"{base}.{ext}" if ext else base


# ---------------------------------------------------------------------------
# the console: log in, ask, and read the answers
# ---------------------------------------------------------------------------


class Console:
    """One session over the serial line, in the style of
    scripts/wyse-boot-test.py's Talk: the kernel's prompts are not newline
    terminated, so a trigger is searched in the raw stream after the mark of the
    last one, and a reply is typed when it turns up. The install runs in the
    kernel's background, so the test asks for status whenever the shell is ready
    rather than sleeping for a guess at how long a stage takes."""

    PROMPT = b"root@bramble:~# "

    def __init__(self, write):
        self.write = write
        self.buf = b""
        self.mark = 0
        self.queue = []
        self.sent = []
        self.fired = 0

    def feed(self, chunk):
        self.buf += chunk
        if len(self.buf) > 400000:
            self.buf = self.buf[-200000:]
            self.mark = min(self.mark, len(self.buf))
        while self.queue:
            trigger, reply = self.queue[0]
            pos = self.buf.find(trigger, self.mark)
            if pos < 0:
                return
            text = reply() if callable(reply) else reply
            if not text:
                # Asked to wait: the trigger stays queued, so the next chunk is
                # looked at from the same prompt. A prompt is printed once per
                # command, and waiting for another one would wait for ever.
                return
            self.mark = pos + len(trigger)
            self.queue.pop(0)
            self.sent.append(text)
            self.fired += 1
            self.write(text)

    def expect(self, trigger, reply):
        self.queue.append((trigger.encode() if isinstance(trigger, str) else trigger, reply))

    def prompt(self, reply):
        self.expect(self.PROMPT, reply)

    def text(self):
        return ANSI.sub("", self.buf.decode("utf-8", "replace"))

    def tail(self):
        return self.text()[-4000:]


def parse_session(text, st):
    """Fold the output of an install session into `st`: the disk to use, the
    confirm token, the stages the run went through, and how it ended. The live
    test and the self-test share this, so the self-test proves what a run sees.

    What the kernel prints, and what is read here:
      `install: installing onto NAME (KIND): ...`   a run was accepted
      `install: STAGE`                              the run moved to that stage
      `install: failed: WHY` / `install: cancelled; ...` /
      `install: NAME now holds Bramble. ...`        the run ended
      `phase\tSTAGE`, `step\tN`, `done\tN`, `total\tN`, `done_msg\t...`,
      `ended\t...`                                  one `install status`"""
    st.setdefault("stages", [])
    # Only the lines not read on an earlier call: `feed` grows the text, and a
    # stage line read twice would look like a stage that ran twice.
    end = text.rfind("\n") + 1
    status = {}
    for line in text[st.get("_pos", 0):end].splitlines():
        if line.startswith("install: installing onto"):
            st["began"] = True
        for word in INSTALL_STAGES:
            # A stage line can arrive glued to whatever else the kernel was
            # writing on the same console, so it is looked for inside the line
            # rather than as the whole of it.
            if "install: " + word in line:
                if not st["stages"] or st["stages"][-1] != word:
                    st["stages"].append(word)
                break
        if line.startswith("token\t"):
            tok = line[6:].strip()
            if tok and "token" not in st:
                st["token"] = tok
        if "\t" in line:
            key, _, val = line.partition("\t")
            status[key] = val.strip()
        if line.startswith("install: "):
            st["last_line"] = line
    if "id" not in st:
        for line in text[:end].splitlines():
            # A row of `install -l`: padded columns, id first, the offer last.
            if line.rstrip().endswith("go here"):
                w = line.split()
                if len(w) >= 4 and w[0].isdigit():
                    st["id"] = int(w[0])
                    st["name"] = w[1]
                    break
    if "phase" in status:
        st["phase"] = status["phase"]
        st["last"] = "{} {}/{}".format(status["phase"], status.get("step", "?"), status.get("total", "?"))
    if "err" in status:
        st["fail"] = status["err"]
    if status.get("done_msg"):
        st["done"] = True
        st["end"] = status["done_msg"]
    elif status.get("ended"):
        st["end"] = status["ended"]
        st["fail"] = st.get("fail") or status["ended"]
    st["_pos"] = end
    return st


def last_lines(text, n=20):
    """The last n complete lines, oldest first. Incomplete trailing output is
    not a line yet and is not looked at."""
    return text.splitlines()[-n:]


def last_line(text):
    at = text.rfind("\n")
    return text[at + 1 :] if at >= 0 else text.split("\r")[-1]


def new_vars(work, tag):
    fd, path = tempfile.mkstemp(suffix=".fd", prefix=f"wyse-install-{tag}-")
    os.close(fd)
    shutil.copyfile(VARS_FD, path)
    return path


def qemu(stick, target, vars_path, only_target, bus="sata"):
    cmd = [
        QEMU,
        "-machine",
        "q35",
        "-cpu",
        "max",
        "-m",
        "2G",
        "-smp",
        "4",
        "-display",
        "none",
        "-no-reboot",
        "-serial",
        "stdio",
        "-drive",
        f"if=pflash,format=raw,readonly=on,file={CODE_FD}",
        "-drive",
        f"if=pflash,format=raw,file={vars_path}",
        "-device",
        "isa-debug-exit,iobase=0xf4,iosize=0x04",
    ]
    if not only_target:
        cmd += [
            "-device",
            "qemu-xhci",
            "-drive",
            f"if=none,id=stick,format=raw,snapshot=on,file={stick}",
            "-device",
            "usb-storage,drive=stick,bootindex=0",
        ]
    cmd += ["-drive", f"if=none,id=target,format=raw,file={target}"]
    if bus == "emmc":
        # More than 2 GiB: below that QEMU's card takes byte addresses.
        cmd += ["-device", "sdhci-pci,sd-spec-version=3", "-device", f"emmc,drive=target" + (",bootindex=0" if only_target else "")]
    else:
        cmd += ["-device", f"ide-hd,drive=target,bus=ide.0" + (",bootindex=0" if only_target else "")]
    return subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)


def terminate(proc):
    if proc.poll() is not None:
        return
    try:
        proc.send_signal(signal.SIGTERM)
        proc.wait(timeout=10)
    except Exception:
        proc.kill()
        proc.wait(timeout=10)


def pump(proc, log, echo, watch, timeout):
    """Read the serial until `watch()` says stop or the time runs out."""
    end = time.time() + timeout
    lines = []
    while time.time() < end:
        r, _, _ = select.select([proc.stdout], [], [], 0.2)
        if not r:
            if proc.poll() is not None:
                break
            # An idle tick still goes to the watcher: a session can be waiting
            # to ask something, and a machine with nothing new to say is not a
            # reason to stop asking.
            if watch("") and lines:
                break
            continue
        chunk = os.read(proc.stdout.fileno(), 65536)
        if not chunk:
            break
        text = chunk.decode("utf-8", "replace")
        log.write(text)
        log.flush()
        if echo:
            sys.stdout.write(text)
            sys.stdout.flush()
        for line in text.split("\n"):
            if line:
                lines.append(ANSI.sub("", line).rstrip("\r"))
        if watch(text):
            break
    return lines


# ---------------------------------------------------------------------------
# run A
# ---------------------------------------------------------------------------


class Session:
    """Drives an install session over a console stream: logs in, asks what an
    install can do, asks for the plan, confirms it, follows the run, and powers
    off. `feed` takes the bytes the machine sent and returns True when the
    session is over. The self-test runs this class against a fake console, so
    the driver is checked without a machine."""

    PROMPTS = 40  # asks `install -l` this many times before giving up
    STATUS_EVERY = 2.0  # seconds between looks at the progress

    def __init__(self, write, want_id=None, clock=time.monotonic):
        self.con = Console(write)
        self.st = {"name": "", "last": "none", "began": False, "end": None,
                   "done": False, "fail": "", "tries": 0, "asked": 0}
        self.want_id = want_id
        self.over = False
        self.text = ""
        self.seen = float("-inf")
        # A clock, so the self-test can run the session faster than real time.
        self.clock = clock
        # The console starts at the login prompt.
        self.con.expect("login:", "root\n")
        self.con.expect("Password:", "root\n")
        self.con.prompt(self.ask)

    def ask(self):
        """The next command, given what the session has found so far."""
        st = self.st
        if st.get("end"):
            return "poweroff\n"
        if st.get("began"):
            # Two seconds between looks: each one is console output, and the
            # copy is long. An empty answer is not nothing asked, it is not
            # yet, and the console leaves the prompt queued for the next chunk.
            now = self.clock()
            if now - self.seen < self.STATUS_EVERY:
                return ""
            self.seen = now
            st["asked"] += 1
            return "install status\n"
        if "token" in st:
            return f"install -r {st.get('id', self.want_id)} -y {st['token']}\n"
        if "id" in st:
            return f"install {st.get('id', self.want_id)}\n"
        # The stick is a USB device and USB comes up after the login prompt, so
        # the first asks may find nothing to copy. Asking again is the whole
        # remedy, and after PROMPTS asks the test has a stuck machine.
        st["tries"] += 1
        if st["tries"] > self.PROMPTS:
            raise SystemExit("wyse-install-test: `install -l` never offered a disk an install could use")
        return "install -l\n"

    def feed(self, text):
        """Take what the machine sent since the last call. The parse looks at
        the whole session, not the piece, because a serial chunk ends wherever
        it likes."""
        self.text += text
        parse_session(self.text, self.st)
        # Parsed first: a chunk can carry an answer and the prompt after it, and
        # the reply the console types must be the one for the answer just read.
        self.con.feed(text.encode("utf-8", "replace"))
        if self.over or self.con.queue:
            return self.over
        if self.st.get("end"):
            # One poweroff, typed once the run has reported its end.
            if self.con.sent and self.con.sent[-1] == "poweroff\n":
                self.over = True
            else:
                self.con.prompt("poweroff\n")
            return self.over
        self.con.prompt(self.ask)
        return False


def run_install(stick, target, work, timeout, echo, want_id, bus="sata"):
    """Run A: boot, log in, ask what an install can do, do it, and power off."""
    vars_path = new_vars(work, "a")
    log = open(os.path.join(work, "install-serial.log"), "w")
    proc = qemu(stick, target, vars_path, False, bus)
    sent = []

    def write(chunk):
        sent.append(chunk)
        proc.stdin.write(chunk.encode())
        proc.stdin.flush()

    ss = Session(write, want_id)
    began = time.time()

    def stop_at_done(text):
        return ss.feed(text)

    lines = pump(proc, log, echo, stop_at_done, timeout)
    st = ss.st
    st["status"] = proc.poll()
    st["secs"] = time.time() - began
    st["typed"] = list(sent)
    st["lines"] = lines
    st["text"] = ss.text
    print(f"wyse-install-test: run A ended after {st['secs']:.0f} s, QEMU status {st['status']}, {len(sent)} commands typed")
    log.close()
    if st.get("end"):
        pump(proc, open(os.devnull, "w"), False, lambda text: proc.poll() is not None, 90)
    terminate(proc)
    os.unlink(vars_path)
    return st


# ---------------------------------------------------------------------------
# the checks
# ---------------------------------------------------------------------------


def check_written(target, stick):
    fails = []
    img = Image(target)
    try:
        part = read_gpt(img)
    except Bad as e:
        img.close()
        return [str(e)]
    if part["name"] != "BRAMBLE":
        fails.append(f"the partition is named {part['name']!r}")
    if part["type"] != EFI_TYPE:
        fails.append("the one partition is not an EFI system partition")
    if part["start"] != 2048 or part["end"] != img.blocks - 34:
        fails.append(f"the partition is {part['start']}..{part['end']} on a {img.blocks}-sector disk, and an install fills it")
    if part["start"] < part["first"] or part["end"] > part["last"]:
        fails.append("the partition runs outside the range its own header allows")
    try:
        fat = Fat32(img, part)
    except Bad as e:
        img.close()
        return fails + [str(e)]
    print(f"  volume {fat.label!r}: {fat.spc} sectors per cluster, {fat.clusters} clusters, {fat.fat_sectors} sectors per FAT, {fat.free} clusters free")
    if fat.label != "BRAMBLE":
        fails.append(f"the volume is labelled {fat.label!r}")
    d = fat.agree()
    if d:
        fails.append(d)
    root = fat.directory()
    names = sorted(root)
    print("  root names: " + ", ".join(names))
    # The payload lies in the root, the loader does not, and the saved folder is
    # there so the machine has somewhere to put files.
    for want in PAYLOAD + ["bramble", "EFI"]:
        if want not in names:
            fails.append(f"the root directory does not name {want}")
    if "BOOTX64.EFI" in names:
        fails.append("the loader sits in the root directory, and belongs in EFI/BOOT")
    efi = root.get("EFI")
    if efi and efi["dir"]:
        boot = fat.directory(fat.directory(efi["cluster"])["BOOT"]["cluster"])
        print("  EFI/BOOT names: " + ", ".join(sorted(boot)))
        if "BOOTX64.EFI" not in boot:
            fails.append("EFI/BOOT holds no BOOTX64.EFI")
        else:
            fails += compare("BOOTX64.EFI", fat, boot["BOOTX64.EFI"], stick_file(stick, ["EFI", "BOOT"], "BOOTX64.EFI"))
    saved = root.get("bramble")
    if saved and not saved["dir"]:
        fails.append("bramble is a file, and the install is supposed to make it a folder")
    for name in PAYLOAD:
        if name not in names:
            continue
        fails += compare(name, fat, root[name], stick_file(stick, [], name))
    img.close()
    return fails


def compare(name, fat, entry, want):
    got = fat.data(entry["cluster"], entry["size"])
    if want is None:
        return [f"{name}: the stick image could not be read, so nothing to compare with"]
    if got != want:
        return [
            f"{name} differs between the stick and the installed disk: {len(got)} bytes against {len(want)}, {hashlib.sha256(got).hexdigest()[:12]} against {hashlib.sha256(want).hexdigest()[:12]}"
        ]
    print(f"  {name}: {len(got)} bytes, {hashlib.sha256(got).hexdigest()[:12]}, same as the stick")
    return []


def stick_file(stick, dir_path, name):
    """One file out of the stick image, read with the same reader. `dir_path`
    is the folders from the root down, as names."""
    try:
        img = Image(stick)
        part = read_gpt(img)
        fat = Fat32(img, part)
        entry = fat.directory()
        for level in dir_path:
            e = entry[level]
            entry = fat.directory(e["cluster"])
        data = fat.data(entry[name]["cluster"], entry[name]["size"])
        img.close()
        return data
    except Exception:
        return None


def run_boot(target, work, timeout, echo, run, command):
    """One start of the installed disk alone, with no stick in the machine: log
    in, give one command, switch off. Returns the serial lines, the whole text,
    and whether the machine went off by itself."""
    vars_path = new_vars(work, run.lower())
    log = open(os.path.join(work, f"boot-{run.lower()}-serial.log"), "w")
    proc = qemu("", target, vars_path, True)
    got = {"t": ""}
    talk = Console(lambda t: (proc.stdin.write(t), proc.stdin.flush()))
    talk.expect("login: ", b"root\n")
    talk.expect("Password: ", b"root\n")
    talk.prompt(command.encode() + b"\n")
    talk.prompt(b"poweroff\n")

    def watch(text):
        got["t"] += text
        talk.feed(text.encode())
        return False  # the end is the machine switching itself off

    try:
        lines = pump(proc, log, echo, watch, timeout)
        off = proc.poll() is not None
        if not off:
            try:
                proc.wait(timeout=5)
                off = True
            except subprocess.TimeoutExpired:
                pass
    finally:
        terminate(proc)
        log.close()
        os.unlink(vars_path)
    # The whole serial text, not the lines pump kept: the kernel output can
    # share a line with the OVMF banner or be split across chunks, and this run
    # is judged on what the machine printed, not on how it was framed.
    return lines, ANSI.sub("", got["t"]) + "\n" + "\n".join(lines), off


def check_boot(lines, text, off, run):
    fails = []
    if not off:
        fails.append(f"run {run}: the machine did not switch itself off after `poweroff`")
    if not ENTRY_RE.search(text):
        fails.append(f"run {run}: the kernel never started from the installed disk")
    if not SMP_RE.search(text):
        fails.append(f"run {run}: the second core never came on")
    if not READY_RE.search(text):
        fails.append(f"run {run}: the kernel never reported ready")
    if not LOGIN_RE.search(text):
        fails.append(f"run {run}: there was no login prompt, so the desktop never came up")
    for name, rx in FATALS:
        if rx.search(text):
            fails.append(f"run {run}: a {name} line: " + [l for l in lines if rx.search(l)][0])
    m = READY_RE.search(text)
    if m:
        print(f"  run {run}: ready in " + m.group(1) + " us")
    for l in lines:
        if re.match(r"^(mount|saved|usb|sata|bramble): ", l) or "BRAMBLE" in l:
            print(f"  run {run}: " + l)
    return fails


# ---------------------------------------------------------------------------
# the offline self-test: the reader, against an image this script wrote
# ---------------------------------------------------------------------------


def selftest():
    fails = []
    work = tempfile.mkdtemp(prefix="wyse-self-")
    path = os.path.join(work, "disk.img")
    write_self_image(path)
    img = Image(path)
    try:
        part = read_gpt(img)
        fat = Fat32(img, part)
    except Bad as e:
        print(f"selftest: FAIL: the image written here does not read back: {e}")
        return 1
    if part["name"] != "BRAMBLE":
        fails.append(f"the partition reads back as {part['name']!r}")
    root = fat.directory()
    if "SELFTEST.TXT" not in root or "EFI" not in root:
        fails.append(f"the root directory reads back as {sorted(root)}")
    if "SELFTEST.TXT" in root:
        got = fat.data(root["SELFTEST.TXT"]["cluster"], root["SELFTEST.TXT"]["size"])
        if got != b"bramble install self test\n":
            fails.append(f"the file reads back as {got!r}")
    d = fat.agree()
    if d:
        fails.append(d)
    img.close()
    # And the damage: a header with its checksum broken must be refused.
    with open(path, "r+b") as f:
        f.seek(SECTOR + 16)  # the checksum field of the header at LBA 1
        f.write(b"\x00\x01\x02\x03")
    try:
        read_gpt(Image(path))
        fails.append("a broken GPT header was accepted")
    except Bad:
        pass
    for line, want in [
        ("1    sata0   SATA   8192 MB  QEMU HARDDISK      nothing on it     go here", True),
        ("0    sd0     USB      30 GB  BRAMBLE STICK      fat \"BRAMBLE\"     this is the volume the computer started from", False),
        ("1    emmc    eMMC     4.3 GB  QEMU!      nothing on it     go here", True),
    ]:
        if bool(DISK_RE.match(line)) != want:
            fails.append(f"the row {line!r} matched {not want}")
    if not STAGE_RE.match("install: copying the system"):
        fails.append("a stage line does not match")
    if not SUCCESS_RE.match("install: sata0 now holds Bramble. Take out the stick and restart to use it."):
        fails.append("the success line does not match")
    if not FAILED_RE.match("install: failed: sata0 came back wrong"):
        fails.append("the failure line does not match")
    if not TOKEN_RE.search("disk\t1\nname\tsata0\ntoken\t0123abcd4567ef89\n"):
        fails.append("the token line does not match")
    if TOKEN_RE.search("install status\nphase\tcopying the system\ndone\t1\n"):
        fails.append("the token pattern matched something that is not a token")
    # And the session parser, against output in the shapes the kernel writes.
    st = parse_session(session_transcript(), {})
    if st.get("stages") != STAGE_ORDER + ["done"]:
        fails.append(f"the session transcript parsed to stages {st.get('stages')}")
    if st.get("id") != 1 or st.get("token") != SESSION_TOKEN:
        fails.append(f"the transcript gave id {st.get('id')} and token {st.get('token')!r}")
    if not st.get("began") or not st.get("done") or st.get("fail"):
        fails.append("the transcript did not read as a run that started and finished ok")
    bad = parse_session(session_transcript(fail=True), {})
    if not bad.get("fail") or bad.get("done") or bad.get("stages") != STAGE_ORDER[:4] + ["failed"]:
        fails.append(f"a failed run did not parse as one: {bad}")
    fails += test_session()
    print("selftest: " + ("PASS" if not fails else f"FAIL, {len(fails)} problems"))
    for f in fails:
        print("  " + f)
    return 0 if not fails else 1


def write_self_image(path):
    """A small GPT disk with one FAT32 volume, one file and one folder, built by
    hand so the reader has something known to read."""
    blocks = 1 << 18
    with open(path, "wb") as f:
        f.truncate(blocks * SECTOR)
    with open(path, "r+b") as f:
        mbr = bytearray(SECTOR)
        mbr[450] = 0xEE
        struct.pack_into("<II", mbr, 454, 1, blocks - 1)
        mbr[510:512] = b"\x55\xAA"
        f.write(mbr)
        start, last = 2048, blocks - 34
        fat_sectors = 1024
        array = bytearray(128 * 128)
        struct.pack_into("<16s16sQQQ", array, 0, EFI_TYPE, bytes(range(16)), start, last, 0)
        label = "BRAMBLE".encode("utf-16-le")
        array[56 : 56 + len(label)] = label
        hdr = bytearray(SECTOR)
        hdr[0:8] = b"EFI PART"
        struct.pack_into("<II", hdr, 8, 0x00010000, 92)
        struct.pack_into("<QQQQ", hdr, 24, 1, blocks - 1, 2, last)
        hdr[56:72] = bytes(range(16, 32))
        struct.pack_into("<QII", hdr, 72, 2, 128, 128)
        struct.pack_into("<I", hdr, 88, crc32(bytes(array)))
        struct.pack_into("<I", hdr, 16, crc32(bytes(hdr[:16] + b"\0\0\0\0" + hdr[20:92])))
        f.seek(SECTOR)
        f.write(hdr)
        f.seek(2 * SECTOR)
        f.write(array)
        b = bytearray(SECTOR)
        b[0:3] = b"\xeb\x58\x90"
        b[3:11] = b"MSDOS5.0"
        struct.pack_into("<HBHBB", b, 11, SECTOR, 1, 32, 2, 0)
        b[21] = 0xF8
        struct.pack_into("<III", b, 28, start, last - start + 1, fat_sectors)
        struct.pack_into("<I", b, 44, 2)
        struct.pack_into("<HH", b, 48, 1, 6)
        b[66] = 0x29
        b[71:82] = b"BRAMBLE    "
        b[82:90] = b"FAT32   "
        b[510:512] = b"\x55\xAA"
        info = bytearray(SECTOR)
        struct.pack_into("<I", info, 0, 0x41615252)
        struct.pack_into("<I", info, 484, 0x61417272)
        struct.pack_into("<II", info, 488, 1, 6)  # one free cluster claimed, next at 6
        info[510:512] = b"\x55\xAA"
        fat = bytearray(fat_sectors * SECTOR)
        struct.pack_into("<IIII", fat, 0, 0x0FFFFFF8, 0x0FFFFFF8, 0x0FFFFFF8, 0x0FFFFFF8)
        data = b"bramble install self test\n"
        root = bytearray(SECTOR)
        root[0:11] = pad("BRAMBLE")
        root[11] = 0x08
        e = bytearray(32)
        e[0:11] = pad("SELFTEST", "TXT")
        e[11] = 0x20
        struct.pack_into("<H", e, 20, 0)
        struct.pack_into("<H", e, 26, 3)  # the cluster split as FAT32 does
        struct.pack_into("<I", e, 28, len(data))
        root[32:64] = e
        e = bytearray(32)
        e[0:11] = pad("EFI")
        e[11] = 0x10
        struct.pack_into("<H", e, 20, 0)
        struct.pack_into("<H", e, 26, 4)
        root[64:96] = e
        body = start + 32 + 2 * fat_sectors
        f.seek(start * SECTOR)
        f.write(b)
        f.write(info)
        f.seek((start + 6) * SECTOR)
        f.write(b)
        f.write(info)
        for n in range(2):
            f.seek((start + 32 + n * fat_sectors) * SECTOR)
            f.write(fat)
        f.seek(body * SECTOR)
        f.write(root)
        f.write(data + bytes(SECTOR - len(data)))
        f.write(bytes(SECTOR))
        # The backup pair at the end of the disk, as an install writes it.
        back = bytearray(SECTOR)
        back[0:8] = b"EFI PART"
        struct.pack_into("<II", back, 8, 0x00010000, 92)
        struct.pack_into("<QQQQ", back, 24, blocks - 1, 1, 2, last)
        back[56:72] = hdr[56:72]
        struct.pack_into("<QII", back, 72, blocks - 33, 128, 128)
        struct.pack_into("<I", back, 88, crc32(bytes(array)))
        struct.pack_into("<I", back, 16, crc32(bytes(back[:16] + b"\0\0\0\0" + back[20:92])))
        f.seek((blocks - 33) * SECTOR)
        f.write(array)
        f.seek((blocks - 1) * SECTOR)
        f.write(back)




SESSION_TOKEN = "ac35830abc06fbaf"


def session_transcript(fail=False):
    """A whole session as the kernel writes it: the list, the plan, the run, the
    stages, and the status line that shows how it ended. `fail=True` breaks the
    copy stage instead."""
    out = [
        "install -l",
        "ID   NAME    KIND       SIZE  MODEL                ON IT NOW                  AN INSTALL CAN",
        "1    sata0   SATA       8.6 GB  QEMU HARDDISK        nothing on it              go here",
        "2    usb0-1  USB      536.9 MB  QEMU QEMU HARDDISK   nothing on it              this is the volume the computer started from",
        "install 1",
        "disk\t1",
        "name\tsata0",
        "erase\tEverything on this disk will be deleted and cannot be recovered.",
        f"token\t{SESSION_TOKEN}",
        f"install -r 1 -y {SESSION_TOKEN}",
        "install: installing onto sata0 (SATA): 46.0 MB of system onto a 8.6 GB disk",
    ]
    for n, phase in enumerate(STAGE_ORDER, 1):
        out.append(f"install: {phase}")
        if fail and phase == "copying the system":
            out.append("install: failed")
            out.append("install: failed: the disk refused a write: I/O error")
            out.append("install: phase	failed")
            out.append("step	1408")
            out.append("done	104857600")
            out.append("total	9017753600")
            out.append("ended	sata0: the disk refused a write: I/O error")
            break
        out.append("install: status")
        out.append(f"phase\t{phase}")
        out.append(f"step\t{n * 1024}")
        out.append(f"done\t{n * 1048576}")
        out.append("total\t9017753600")
        out.append("eta\t30")
        out.append("stable\t1")
        out.append("cancel\t1")
        out.append("target\t1")
    if not fail:
        out.append("install: done")
        out.append("install: status")
        out.append("phase\tdone")
        out.append("step\t0")
        out.append("done\t9017753600")
        out.append("total\t9017753600")
        out.append("eta\t0")
        out.append("stable\t1")
        out.append("cancel\t0")
        out.append("target\t1")
        out.append("done_msg\tthe installation was successful")
        out.append("install: sata0 now holds Bramble. Take out the stick and restart to use it.")
    return "\n".join(out) + "\n"



def fake_pieces(exchange, banner="bramble: x86_64 entry\nready in 2100000 us\n"):
    """The same recording, cut where the machine stops: one piece per answer,
    each ending with the prompt the shell printed for it."""
    pieces = [banner + "bramble login: ", "\r\nPassword: ", "\r\nWelcome to Bramble.\n" + PROMPT]
    for cmd, text in exchange:
        pieces.append(cmd + "\r\n" + text + ("" if not text or text.endswith("\n") else "\n") + PROMPT)
    pieces.append("bramble: powering off\n")
    return pieces


def fake_console(exchange, banner="bramble: x86_64 entry\nready in 2100000 us\n"):
    """A console recording, as the machine writes it: the banner, then a login,
    then each (command, output) pair at the shell prompt. `Session.feed` is fed
    this in small chunks, so the driver is tested as it runs."""
    out = [banner, "bramble login: ", "\r\n", "Password: ", "\r\n",
           "Welcome to Bramble.\n", PROMPT]
    for cmd, text in exchange:
        out.append(cmd + "\r\n" + text + ("" if text.endswith("\n") or not text else "\n") + PROMPT)
    out.append("bramble: powering off\n")
    return "".join(out)


def test_session():
    """The session driver, against a fake console. Covers the retry before the
    stick is mounted, the plan, the confirmation, the follow, and the poweroff
    that ends run A."""
    fails = []
    listing_busy = "\n".join([
        "ID   NAME    KIND       SIZE  MODEL                ON IT NOW                  AN INSTALL CAN",
        "1    sata0   SATA       8.6 GB  QEMU HARDDISK        nothing on it              the startup disk is busy; ask again",
    ]) + "\n"
    listing = "\n".join([
        "ID   NAME    KIND       SIZE  MODEL                ON IT NOW                  AN INSTALL CAN",
        "1    sata0   SATA       8.6 GB  QEMU HARDDISK        nothing on it              go here",
        "2    usb0-1  USB      536.9 MB  QEMU QEMU HARDDISK   fat \"BRAMBLE\"            this is the volume the computer started from",
    ]) + "\n"
    plan = f"disk\t1\nname\tsata0\nmodel\tQEMU HARDDISK\nwrite\tyes\nerase\tEverything on this disk will be deleted and cannot be recovered.\nwas\tnothing on it\nwrites\t8.6 GB\ntoken\t{SESSION_TOKEN}\n"
    started = "install: installing onto sata0 (SATA): 46.0 MB of system onto a 8.6 GB disk\ninstall: erasing the old system\n"
    running = "phase\tcopying the system\nstep\t1408\ndone\t104857600\ntotal\t9017753600\neta\t30\nstable\t1\ncancel\t1\ntarget\t1\n"
    finished = "phase\tdone\nstep\t0\ndone\t9017753600\ntotal\t9017753600\neta\t0\nstable\t1\ncancel\t0\ntarget\t1\ndone_msg\tthe installation was successful\n"
    stages = "".join(f"install: {p}\n" for p in STAGE_ORDER[1:]) + "install: done\ninstall: sata0 now holds Bramble. Take out the stick and restart to use it.\ninstall: took 41234567 us, 9017753600 bytes written, 620 passes\n"
    exchange = [
        ("install -l\n", listing_busy),
        ("install -l\n", listing),
        ("install 1\n", plan),
        (f"install -r 1 -y {SESSION_TOKEN}\n", started),
        ("install status\n", running),
        ("install status\n", running),
        ("install status\n", stages + finished),
        ("poweroff\n", ""),
    ]
    got = []
    # A clock that moves a second per call, so the rate limit sees the session
    # take time the way a real console does, one chunk at a time.
    ticks = [0.0]

    def clock():
        # A quarter of a second a chunk, so the rate limit is asked to wait.
        ticks[0] += 0.25
        return ticks[0]

    ss = Session(got.append, clock=clock)
    stream = fake_console(exchange)
    for i in range(0, len(stream), 37):
        if ss.feed(stream[i:i + 37]):
            break
    if got != ["root\n", "root\n"] + [c for c, _ in exchange]:  # the logins first, then the session
        fails.append(f"the driver typed {got!r}, and the session wanted {[c for c, _ in exchange]!r}")
    if not ss.st.get("done"):
        fails.append("the driver did not record a finished install")
    if ss.st.get("stages") != STAGE_ORDER + ["done"]:
        fails.append(f"the driver recorded stages {ss.st.get('stages')}")
    if ss.st.get("secs") or not ss.over:
        fails.append("the driver did not stop after the poweroff")
    # A run that fails must end the session the same way, with the reason kept.
    bad = [
        ("install -l\n", listing),
        ("install 1\n", plan),
        (f"install -r 1 -y {SESSION_TOKEN}\n", started),
        ("install status\n", "phase\tfailed\nstep\t1408\ndone\t104857600\ntotal\t9017753600\neta\t0\nstable\t0\ncancel\t0\ntarget\t1\nended\tsata0: the disk refused a write: I/O error\n"),
        ("poweroff\n", ""),
    ]
    got = []
    ticks = iter(range(0, 10_000_000, 3))
    ss = Session(got.append, clock=lambda: float(next(ticks)))
    stream = fake_console(bad)
    for i in range(0, len(stream), 37):
        if ss.feed(stream[i:i + 37]):
            break
    if not ss.st.get("fail") or ss.st.get("done"):
        fails.append(f"a failed session did not read as one: {ss.st}")
    if got[-1] != "poweroff\n":
        fails.append(f"a failed session did not power off: {got[-1]!r}")
    # The case the live run found: the machine has answered, the session is
    # waiting for two seconds to pass before looking again, and nothing more
    # arrives on its own. An idle tick has to be enough to start the next ask.
    got = []
    clock = [0.0]
    ss = Session(got.append, clock=lambda: clock[0])
    pieces = fake_pieces(exchange)
    for piece in pieces[:5]:  # up to and including the second progress answer
        ss.feed(piece)
        clock[0] += 0.25
    for _ in range(10):  # bounded: a driver that cannot recover is the failure
        clock[0] += 2.0
        if ss.feed(""):
            break
    for piece in pieces[5:]:
        ss.feed(piece)
        clock[0] += 2.0
        if ss.over:
            break
    if got != ["root\n", "root\n"] + [c for c, _ in exchange]:
        fails.append(f"the driver waited on output that was not coming and typed {got!r}")
    if not ss.over:
        fails.append("the session did not finish after idle ticks")
    return fails


def preflight():
    if not shutil.which(QEMU):
        sys.exit(f"wyse-install-test: {QEMU} is not installed")
    for path in (CODE_FD, VARS_FD):
        if not os.path.exists(path):
            sys.exit(f"wyse-install-test: no firmware at {path}")


def report(fails, work):
    for f in fails:
        print(f"FAIL: {f}")
    print(f"wyse-install-test: logs in {work}")
    sys.exit(1)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("stick", nargs="?")
    ap.add_argument("--bus", choices=["sata", "emmc"], default="sata",
                    help="where the target disk sits: q35's AHCI port (default) or an sdhci-pci host with an eMMC behind it, as on the Wyse 5070")
    ap.add_argument("--target", type=int, default=None, help="bytes of the empty target disk, sparse (default 8 GiB on SATA, 4 GiB on eMMC; the eMMC must be above 2 GiB or QEMU models it byte-addressed)")
    ap.add_argument("--timeout", type=float, default=480.0)
    ap.add_argument("--work", default=None, help="where the target image and the logs go (default: a temporary directory)")
    ap.add_argument("--keep-log", default=None, help="also copy run A's serial here")
    ap.add_argument("--disk", type=int, default=None, help="the disk id to install onto (default: the first one `install -l` offers)")
    ap.add_argument("--reuse", default=None, help="use this image file as the target instead of making one")
    ap.add_argument("--skip-install", action="store_true", help="runs B and C alone, on an installed --reuse image")
    ap.add_argument("--quiet", action="store_true", help="do not echo the serial stream")
    ap.add_argument("--selftest", action="store_true")
    a = ap.parse_args()
    if a.selftest:
        sys.exit(selftest())
    preflight()
    if not a.skip_install and not a.stick:
        sys.exit("wyse-install-test: run A needs a stick image")
    work = a.work or tempfile.mkdtemp(prefix="wyse-install-")
    os.makedirs(work, exist_ok=True)
    target = a.reuse or os.path.join(work, "target.img")
    default = (4 << 30) if a.bus == "emmc" else DEFAULT_TARGET
    if a.target is None:
        a.target = default
    if not os.path.exists(target):
        with open(target, "wb") as f:
            f.truncate(a.target)
        print(f"wyse-install-test: made an empty target at {target} ({a.target >> 20} MiB of zeros)")
    fails = []
    if not a.skip_install:
        st = run_install(a.stick, target, work, a.timeout, not a.quiet, a.disk, a.bus)
        # The whole session text, not the lines: the kernel writes its stage
        # lines between one chunk and the next, and a prompt can share a line.
        text = st["text"]
        if a.keep_log:
            shutil.copyfile(os.path.join(work, "install-serial.log"), a.keep_log)
        if not st.get("began"):
            fails.append("the install never started: no `install: installing onto` line, so the confirmation was refused, no disk was offered, or the copy never began")
        if st.get("end") is None:
            fails.append(f"the install never reported an end; the last line was {st.get('last', st.get('last_line', 'nothing'))!r}")
        if st.get("fail"):
            fails.append("the install ended with: " + st["fail"])
        # Every stage, in the order, and nothing else.
        if st.get("stages") != STAGE_ORDER + ["done"]:
            fails.append(f"the stages ran as {st.get('stages')}, and an install runs them as {STAGE_ORDER + ['done']}")
        if not st.get("done"):
            fails.append("the run never reported that it was done")
        if "now holds Bramble" not in text:
            fails.append("the kernel never said the disk holds Bramble")
        m = TOOK_RE.search(text)
        if m:
            print(f"  run A: {int(m.group(2)) / 1048576:.0f} MiB written in {int(m.group(1))} us over {m.group(3)} passes of the run loop")
        for name, rx in FATALS:
            if rx.search(text):
                fails.append(f"run A: a {name} line: " + [l for l in text.splitlines() if rx.search(l)][0])
        if fails:
            report(fails, work)
        print("wyse-install-test: reading the disk this machine wrote, without the kernel")
        fails += check_written(target, a.stick)
        if fails:
            report(fails, work)
    # A machine that keeps nothing is not installed: one start saves a file, the
    # next one must still have it. The word is never typed in the second run.
    word = f"kept-{os.getpid()}-{int(time.time())}"
    for run, command in (("B", f"echo {word} > /root/kept.txt"), ("C", "cat /root/kept.txt")):
        print(f"wyse-install-test: run {run}, the installed disk as the only drive: {command}")
        lines, text, off = run_boot(target, work, min(a.timeout, 240), not a.quiet, run, command)
        fails += check_boot(lines, text, off, run)
        if run == "C" and word not in text:
            fails.append("run C: the file saved in run B was gone")
        if fails:
            report(fails, work)
    print(f"PASS: installed onto an empty {a.bus} disk, the image holds one ESP with a FAT32 volume whose files match the stick byte for byte, and the machine started twice from that disk with no stick in it, switched itself off, and kept a file between the two")
    print(f"wyse-install-test: the serial logs are in {work}")


if __name__ == "__main__":
    main()
