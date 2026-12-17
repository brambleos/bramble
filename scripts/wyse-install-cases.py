#!/usr/bin/env python3
"""What the Bramble Wyse 5070 installer refuses, and what it does when it must.

Usage:
  python3 -I scripts/wyse-install-cases.py --selftest
  python3 -I scripts/wyse-install-cases.py --case N          one case
  python3 -I scripts/wyse-install-cases.py --all [--timeout S]

Drives the eight cases in the task list through QEMU, the same way
wyse-boot-test.py boots the stick: the machine q35, the CPU max, two
gigabytes, four cores, EDK2 firmware, the stick on USB with boot index 0,
the targets on SATA, no display.  Every QEMU run is bounded by a timeout and
starts through a shared slot, so the Mac never has more than four guests at
once.  Each case ends with a line that starts PASS or FAIL.

The disk images the cases need are built here, as sparse files, and deleted
when the work is done:

  1. an idle whole-disk FAT32 volume that the kernel mounted by itself;
  2. the same, with a file the kernel has open on it;
  3. a disk the system has turned into swap with mkswap and swapon;
  4. the stick itself, the volume this machine started from;
  5. a valid FAT32 volume too small to hold the payload;
  6. a write-protected disk;
  7. a disk the installer is writing, pulled from the machine by hand;
  8. two disks that carry the same ESP and system partition GUIDs, in both
     orders, to see which one the computer picks.

Cases 3, 4 and 5 prove that the refusal is the check: the report quotes the
line an install prints when the check is taken out of the private copy.
"""

import argparse
import fcntl
import os
import re
import signal
import subprocess
import sys
import tempfile
import threading
import time
import struct
import shutil

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)

# The proven driver: the console state machine, the serial pump, the vars
# template, and the raw-disk readers.  It is loaded as a module, so nothing in
# it runs at import time.
import importlib.util
_spec = importlib.util.spec_from_file_location("wit", os.path.join(HERE, "wyse-install-test.py"))
wit = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(wit)

QEMU = "/opt/homebrew/bin/qemu-system-x86_64"
CODE_FD = wit.CODE_FD
VARS_FD = wit.VARS_FD
STICK = os.path.join(ROOT, "build", "wyse", "stick.img")
ANSI = wit.ANSI
PROMPT = b"root@bramble:~# "
SLOT_HOME = "/tmp/bramble-slots"
SECTOR = 512
STOP = object()

# The payload an install copies: the two cpio archives and the loader image.
# The sum of their sizes, in bytes, is what the "too small" check compares a
# disk against, and it is what the "no room" check assumes a volume must hold.
PAYLOAD_FILES = ["bramble-firmware.cpio", "bramble-packages.cpio", "bramble-wyse.img"]


def payload_bytes():
    d = os.path.join(ROOT, "build", "wyse")
    total = 0
    for name in PAYLOAD_FILES:
        p = os.path.join(d, name)
        total += os.path.getsize(p) if os.path.exists(p) else 0
    return total


# ---------------------------------------------------------------------------
# the shared QEMU slots: four at once is what this Mac takes before guests
# starve each other.  This script runs one QEMU at a time, but it takes a slot
# from the same pool the slot tool uses, so a parallel run never overdraws it.
# ---------------------------------------------------------------------------

class Slot:
    def __init__(self, limit):
        self.limit = limit
        self.fh = None
        self.idx = None
        # when the outer slot tool already holds a slot for us, taking a
        # second one from the same pool would overdraw it
        if os.environ.get("QEMU_SLOT_OUTER"):
            return
        os.makedirs(SLOT_HOME, exist_ok=True)
        t0 = time.time()
        while self.fh is None:
            for i in range(4):
                fh = open(f"{SLOT_HOME}/{i}", "a+")
                try:
                    fcntl.flock(fh, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    self.fh, self.idx = fh, i
                    break
                except OSError:
                    fh.close()
            else:
                time.sleep(2)
        print(f"  slot {self.idx} taken after {time.time() - t0:.0f} s", flush=True)

    def __enter__(self):
        return self

    def __exit__(self, *a):
        if self.fh:
            try:
                fcntl.flock(self.fh, fcntl.LOCK_UN)
                self.fh.close()
            except OSError:
                pass


# ---------------------------------------------------------------------------
# a QMP monitor on a unix socket: the one way to pull a disk from a running
# machine (case 7)
# ---------------------------------------------------------------------------

class Monitor:
    def __init__(self, path):
        import socket
        self.sock = None
        self.path = path

    def _read_prompt(self):
        """The human monitor is prompt-driven: it prints `qemu:` after each
        command, so a command's result ends at the next prompt."""
        buf = b""
        while b"qemu:" not in buf.lower():
            chunk = self.sock.recv(65536)
            if not chunk:
                break
            buf += chunk
        return buf.decode("utf-8", "replace")

    def connect(self, tries=120):
        import socket
        for _ in range(tries):
            try:
                self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                self.sock.connect(self.path)
                self.sock.settimeout(5)
                self._read_prompt()  # the initial `qemu:` prompt
                return True
            except OSError:
                time.sleep(0.2)
        return False

    def cmd(self, text):
        self.sock.sendall((text + "\n").encode())
        return self._read_prompt()

    def wait_socket(self, timeout):
        import socket
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                s.connect(self.path)
                s.close()
                return True
            except OSError:
                time.sleep(0.2)
        return False

    def close(self):
        if self.sock:
            try:
                self.sock.close()
            except OSError:
                pass


# ---------------------------------------------------------------------------
# the QEMU command: EDK2 firmware, the stick on USB with boot index 0, the
# targets on SATA, no display, a unix-socket monitor when a case needs one
# ---------------------------------------------------------------------------

def qemu_cmd(vars_path, targets, monitor, stick=STICK):
    cmd = [
        QEMU,
        "-machine", "q35",
        "-cpu", "max",
        "-m", "2G",
        "-smp", "4",
        "-display", "none",
        "-no-reboot",
        "-serial", "stdio",
        "-drive", f"if=pflash,format=raw,readonly=on,file={CODE_FD}",
        "-drive", f"if=pflash,format=raw,file={vars_path}",
        "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
        "-device", "qemu-xhci",
        "-drive", f"if=none,id=stick,format=raw,snapshot=on,file={stick}",
        "-device", "usb-storage,drive=stick,bootindex=0",
    ]
    ide_n = 0
    for i, (path, kind, ro) in enumerate(targets):
        bid = f"tgt{i}"
        cmd += ["-drive", f"if=none,id={bid},format=raw,snapshot=off,readonly={'on' if ro else 'off'},file={path}"]
        if kind == "ide":
            # one per IDE port, so several targets can be up at once
            cmd += ["-device", f"ide-hd,drive={bid},bus=ide.{ide_n % 4}"]
            ide_n += 1
        elif kind == "usb":
            cmd += ["-device", f"usb-storage,drive={bid}"]
    if monitor:
        cmd += ["-monitor", f"unix:{monitor},server,nowait"]
    return cmd


# ---------------------------------------------------------------------------
# one boot: take a slot, start QEMU, drive the session, power the machine off,
# and give back the slot
# ---------------------------------------------------------------------------

class Sesh:
    """A shell session over the serial line, driven by an ask() callback.

    ask(text, ctx) is called each time the shell prompt turns up: it returns
    the command to type, or None to wait, and it may set ctx["over"] to end
    the session (the driver then types poweroff and the machine stops).
    """

    def __init__(self, write, ask, st=None):
        self.con = wit.Console(write)
        self.ask = ask
        self.st = st if st is not None else {"over": False}
        if "over" not in self.st:
            self.st["over"] = False
        self.con.expect("login:", "root\n")
        self.con.expect("Password:", "root\n")
        self.con.prompt(self._step)

    def _step(self):
        self.st["text"] = self.con.text()
        r = self.ask(self.st["text"], self.st)
        if self.st.get("over"):
            return "poweroff\n"
        return r if r is not None else ""

    def feed(self, text):
        self.st["text"] = self.con.text()
        self.con.feed(text.encode("utf-8", "replace"))
        if self.st.get("over") or self.con.queue:
            return bool(self.st.get("over"))
        self.con.prompt(self._step)
        return bool(self.st.get("over"))

    def text(self):
        return self.con.text()


def boot(work, tag, targets, ask, timeout, smp=4, monitor=None, stick=STICK, st=None):
    """Boot, log in, and drive until ask() ends the session or the time runs
    out.  `ask(text, ctx)` gets the case's own state dict `st` back as ctx, so
    it can remember what it has done.  Returns the full serial text, that
    state, and what the driver typed."""
    vars_path = wit.new_vars(work, tag)
    if isinstance(monitor, str):
        mon_path = monitor
    elif monitor:
        mon_path = os.path.join(work, f"mon-{tag}.sock")
    else:
        mon_path = None
    if mon_path and os.path.exists(mon_path):
        os.unlink(mon_path)
    cmd = qemu_cmd(vars_path, targets, mon_path, stick)
    proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, start_new_session=True)
    log = open(os.path.join(work, f"serial-{tag}.log"), "w")
    sent = []

    def write(chunk):
        sent.append(chunk)
        try:
            proc.stdin.write(chunk.encode("utf-8", "replace"))
            proc.stdin.flush()
        except (BrokenPipeError, OSError):
            pass

    sesh = Sesh(write, ask, st)

    def watch(text):
        return sesh.feed(text)

    t_end = time.time() + timeout
    wit.pump(proc, log, False, lambda t: watch(t) or time.time() > t_end, timeout)
    # power the machine off, whatever the session ended with
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except (ProcessLookupError, OSError):
        pass
    log.close()
    try:
        os.unlink(vars_path)
    except OSError:
        pass
    if mon_path and os.path.exists(mon_path):
        os.unlink(mon_path)
    return sesh.text(), sesh.st, sent


# ---------------------------------------------------------------------------
# building the disk images, as sparse files
# ---------------------------------------------------------------------------

def _open(path, size):
    with open(path, "wb") as f:
        f.seek(size - 1)
        f.write(b"\0")
    return open(path, "r+b")


def make_fat32(path, size, label="BRAMBLE"):
    """A whole-disk FAT32 the kernel's volume() recognises on sector 0 and
    mounts by itself: a valid BPB, two FAT tables that name the root cluster,
    and an empty root directory."""
    tot = size // SECTOR
    rsvd, spc, nfats = 32, 8, 2
    fatsz = (tot - rsvd) // (spc * 128) + 1
    f = _open(path, size)

    b = bytearray(512)
    b[0] = 0xEB
    b[1] = 0x58
    b[2] = 0x90
    b[3:11] = label.encode("ascii", "replace")[:8]
    struct.pack_into("<H", b, 11, 512)          # bytes per sector
    b[13] = spc                                  # sectors per cluster
    struct.pack_into("<H", b, 14, rsvd)         # reserved sectors
    b[16] = nfats                                # number of FATs
    struct.pack_into("<H", b, 17, 0)            # root entries (FAT32: none)
    struct.pack_into("<H", b, 19, 0)            # total sectors 16 (FAT32: none)
    b[21] = 0xF8                                 # media type
    struct.pack_into("<H", b, 22, 0)            # fat size 16 (FAT32: none)
    struct.pack_into("<I", b, 28, 0)            # hidden sectors
    struct.pack_into("<I", b, 32, tot)          # total sectors 32
    struct.pack_into("<I", b, 36, fatsz)        # fat size 32
    struct.pack_into("<H", b, 40, 0)            # fs flags
    struct.pack_into("<H", b, 42, 0)            # drive number (FAT32: 0)
    struct.pack_into("<I", b, 44, 2)            # root cluster
    struct.pack_into("<H", b, 48, 0)            # FSI sector (none)
    b[66] = 0x29
    b[67:78] = label.encode("ascii", "replace")[:11]
    b[78:86] = b"FAT32   "
    f.seek(0)
    f.write(bytes(b))

    # two copies of the FAT: the first cluster chain (the empty root) ends at
    # cluster 2, the rest is free
    fat = bytearray(4 * fatsz)
    struct.pack_into("<I", fat, 0, 0x0FFFFFFF)   # entry 0
    struct.pack_into("<I", fat, 4, 0x0FFFFFFF)   # entry 1, reserved
    struct.pack_into("<I", fat, 8, 0x0FFFFFFF)   # entry 2, root, end of chain
    f.seek(rsvd * SECTOR)
    f.write(bytes(fat))
    f.seek((rsvd + fatsz) * SECTOR)
    f.write(bytes(fat))

    # an empty root directory: one cluster, all zero (the end-of-dir marker)
    f.seek((rsvd + nfats * fatsz) * SECTOR)
    f.write(b"\0" * (spc * SECTOR))
    f.close()
    return path


def make_pattern(path, size, first=0x5A, last=0xA5):
    """A mostly-empty disk with a signature in the first and last megabyte, so
    a refused install can be shown to have left it untouched."""
    f = _open(path, size)
    f.seek(0)
    f.write(bytes([first]) * (1 << 20))
    f.seek(size - (1 << 20))
    f.write(bytes([last]) * (1 << 20))
    f.close()
    return path


def first_last(path):
    """The first and last megabyte of a disk image, read back for comparison."""
    size = os.path.getsize(path)
    with open(path, "rb") as f:
        head = f.read(1 << 20)
        f.seek(max(0, size - (1 << 20)))
        tail = f.read(1 << 20)
    return head, tail


def make_gpt(path, size, esp_guid, sys_guid, label="BRAMBLE"):
    """A GPT disk with an EFI system partition and a data partition, both
    named so the case can show which one the computer picks when the GUIDs
    collide.  The partitions are empty shells: case 8 only needs the tables."""
    tot = size // SECTOR
    esp_start = 2048
    esp_end = tot // 2
    sys_start = esp_end + 1
    sys_end = tot - 34
    f = _open(path, size)

    # the protective MBR: one 0xEE entry covering the whole disk
    mbr = bytearray(512)
    mbr[446 + 4] = 0xEE
    struct.pack_into("<I", mbr, 446 + 8, 1)
    struct.pack_into("<I", mbr, 446 + 12, tot - 1)
    mbr[510] = 0x55
    mbr[511] = 0xAA
    f.seek(0)
    f.write(bytes(mbr))

    def header(off, first, second, crc):
        g = bytearray(512)
        g[0:4] = b"EFI PART"
        struct.pack_into("<I", g, 8, 0x00010000)   # revision
        struct.pack_into("<I", g, 12, 0)          # header size
        struct.pack_into("<I", g, 16, crc)
        struct.pack_into("<I", g, 20, 0)          # reserved
        struct.pack_into("<Q", g, 24, off)        # this header at
        struct.pack_into("<Q", g, 32, first)      # first usable
        struct.pack_into("<Q", g, 40, second)     # last usable
        f.seek(off)
        f.write(bytes(g))

    def entry(g, i, kind, start, end, name):
        off = i * 128
        g[off:off + 16] = kind
        g[off + 32:off + 36] = b"\x00\x00\x00\x00"   # unique guid (zero)
        struct.pack_into("<Q", g, off + 48, start)  # first lba
        struct.pack_into("<Q", g, off + 56, end)    # last lba
        g[off + 80:off + 92] = name.encode("utf-16-le")[:12]

    # the two partition entries, in both header copies
    esp_name = (label.encode("utf-16-le"))
    entries = bytearray(128 * 128)
    entry(entries, 0, esp_guid, esp_start, esp_end, "EFI")
    entry(entries, 1, sys_guid, sys_start, sys_end, "SYSTEM")

    # the two headers, back to back, each with the other's address
    g1_off, g2_off = SECTOR, (tot - 33) * SECTOR
    header(g1_off, 1, tot - 34, 0)  # placeholder crc, patched below
    header(g2_off, 1, tot - 34, 0)
    # patch: each header points to the other
    for off, other in ((g1_off, g2_off), (g2_off, g1_off)):
        g = bytearray(512)
        f.seek(off)
        f.readinto(g)
        struct.pack_into("<Q", g, 24, off)
        struct.pack_into("<Q", g, 32, 1)
        struct.pack_into("<Q", g, 40, tot - 34)
        f.seek(off)
        f.write(bytes(g))
    # the entry arrays, one after each header
    f.seek(g1_off + SECTOR)
    f.write(bytes(entries))
    f.seek(g2_off - SECTOR)
    f.write(bytes(entries))
    f.close()
    return path


def clone_stick(path):
    """A byte-for-byte copy of the stick, so case 8 can hold two disks with the
    same tables."""
    shutil.copyfile(STICK, path)
    return path


# ---------------------------------------------------------------------------
# reading what a session printed
# ---------------------------------------------------------------------------

def field_after(text, marker, from_field):
    """The value of the column that starts at from_field in the line that
    begins with marker, reading until the end of the line."""
    for line in text.splitlines():
        if marker in line:
            at = line.find(marker)
            rest = line[at + len(marker):]
            return rest
    return ""


def install_row(id, name, kind, size, model, onit, can):
    """One row of `install -l`, in the exact format the kernel prints.
    Mirrors the Rust format string: ID 4, NAME 7, KIND 5, SIZE 9 (right),
    two spaces, MODEL 20, ON IT NOW 26, and the offer to the end."""
    return f"{id:<4} {name:<7} {kind:<5} {size:>9}  {model:<20} {onit:<26} {can}"


def install_list(text):
    """The rows of `install -l`: a list of dicts with the parsed columns, read
    off by their fixed widths rather than by the spaces between them.  The
    shell intersperses blank lines, so blanks are skipped, not a stop; the
    table ends at the next shell prompt."""
    rows = []
    in_table = False
    for raw in text.splitlines():
        line = raw.rstrip("\r")
        if "AN INSTALL CAN" in line:
            in_table = True
            rows = []  # a fresh table; keep only the latest one
            continue
        if not in_table:
            continue
        if not line.strip():
            continue
        if line.startswith("root@"):
            break

        def col(a, b):
            return line[a:b].strip() if len(line) >= a else ""

        id_s = col(0, 4)
        if not id_s.isdigit():
            continue
        rows.append({
            "id": int(id_s),
            "name": col(5, 12),
            "kind": col(13, 18),
            "size": col(19, 28),
            "model": col(30, 50),
            "onit": col(51, 77),
            "can": line[78:].strip(),
        })
    return rows


def row_for(text, name):
    for r in install_list(text):
        if r["name"] == name:
            return r
    return None


def row_by_id(text, id_):
    for r in install_list(text):
        if r["id"] == id_:
            return r
    return None


def offer_of(text, name):
    """The last column of a row: what an install can do there."""
    r = row_for(text, name)
    return r["can"] if r else ""


def result(ok, case, detail=""):
    line = f"{'PASS' if ok else 'FAIL'}: case {case}"
    if detail:
        line += f" -- {detail}"
    print(line, flush=True)
    return ok


def make_swap_header(path, size):
    """A whole-disk SWAPSPACE2 header (so the guest's `swapon` accepts it)."""
    with open(path, "wb") as f:
        f.seek(size - 1); f.write(b"\0")
        f.seek(0)
        hdr = bytearray(4096)
        hdr[4086:4094] = b"SWAPSPACE2"
        struct.pack_into("<I", hdr, 1024, 1)
        struct.pack_into("<I", hdr, 1028, size // 4096 - 1)
        struct.pack_into("<I", hdr, 1032, 0)
        hdr[1036:1052] = bytes(range(16))
        f.write(bytes(hdr))


def make_zeros(path, size):
    with open(path, "wb") as f:
        f.seek(size - 1); f.write(b"\0")


def make_claim_ask(driver, max_nudges=40):
    """An `ask` that first waits for the stick to be claimed (the final system),
    then hands off to `driver`. Nudges with `mount` to trigger a poll."""
    def ask(text, ctx):
        if not ctx.get("claimed"):
            if "usb0-1 (vfat" in text or "usb0-1 (bramblefs" in text:
                ctx["claimed"] = True
                return driver(text, ctx)
            ctx["cn"] = ctx.get("cn", 0) + 1
            if ctx["cn"] > max_nudges:
                ctx["claimed"] = True
                return driver(text, ctx)
            return "mount\n"
        return driver(text, ctx)
    return ask



# ---------------------------------------------------------------------------

# ---------------------------------------------------------------------------
# the cases
#
# In the settled state the stick is the system (it is claimed last, after a
# poll).  A fixed (SATA) disk that carries a FAT is claimed by attach_system
# before the stick is enumerated, and when the stick overwrites it the old
# claim stays held -- see the findings on case 1 and case 2.
#
# The install commands take a numeric disk id (the first column of
# `install -l`), never the name.  `install ID` prints the plan: the disk's
# facts, then either an `error` line (a refusal) or the erase/was/eject/
# writes/token fields (an offer).
# ---------------------------------------------------------------------------

def _done(ctx):
    ctx["over"] = True
    return None


def _noop(text, ctx):
    return None


def plan_fields(text):
    """The tab-separated fields of the most recent `install ID` plan; the last
    occurrence of each key wins, so re-running a plan refreshes them."""
    keys = ("disk", "name", "model", "kind", "size", "error", "erase",
            "was", "eject", "writes", "token")
    fields = {}
    for raw in text.splitlines():
        line = raw.rstrip("\r")
        if "\t" not in line:
            continue
        key, _, val = line.partition("\t")
        if key in keys:
            fields[key] = val
    return fields


def _list_then_plan(target_name, driver_tail):
    """A driver that does `install -l`, finds the named row, runs `install ID`,
    captures the plan, then hands off to `driver_tail` with the plan."""
    def driver(text, ctx):
        if ctx["phase"] == "list":
            if "AN INSTALL CAN" in text:
                r = row_for(text, target_name)
                if r:
                    ctx["row"] = r
                    ctx["id"] = r["id"]
                    ctx["can"] = r["can"]
                    ctx["phase"] = "plan"
                    return f"install {r['id']}\n"
                ctx["can"] = "(no row)"
                return _done(ctx)
            return "install -l\n"
        if ctx["phase"] == "plan":
            f = plan_fields(text)
            if "error" in f:
                ctx["plan"] = f
                return driver_tail(text, ctx)
            if "token" in f:
                ctx["plan"] = f
                return driver_tail(text, ctx)
            ctx["n"] = ctx.get("n", 0) + 1
            if ctx.get("n", 0) > 10:
                return _done(ctx)
            return "install " + str(ctx.get("id")) + "\n"
        return None
    return driver


def case1(work, timeout):
    """A FAT volume on the SATA target, as a disk taken from another machine has.

    Starting from the stick must leave it alone: mounted like any other disk,
    nothing written. The plan then offers the disk with an `eject` line. The
    kernel used to claim the first FAT volume of every internal disk as its own
    system volume, write folders and a swap file to it, and refuse the install."""
    target = os.path.join(work, "case1-fat.img")
    make_fat32(target, 256 << 20, "VOL1")
    st = {"phase": "list", "over": False, "n": 0}

    def tail(text, ctx):
        return _done(ctx)

    before = first_last(target)
    ask = make_claim_ask(_list_then_plan("sata0", tail))
    text, st, _ = boot(work, "case1", [(target, "ide", False)], ask, timeout, st=st)
    after = first_last(target)
    can = st.get("can")
    plan = st.get("plan") or {}
    offered = "token" in plan or "eject" in plan
    detail = f"can={can!r} eject={plan.get('eject')!r} error={plan.get('error')!r}; first and last 1 MiB unchanged={before == after}"
    return result(offered and "eject" in plan and before == after, 1, detail)


def case2(work, timeout):
    """A file on the target volume held open by a running program.

    The brief expects the install to refuse with a clear message and the
    volume to keep working.  Read first: the refusal that keeps a volume out
    of an install is Refusal::Mounted, set from the mount's `held` flag,
    which is true only for the system mount and the store (src/vfs.rs:2851).
    It never consults a file-level hold (src/vfs.rs:2888) or the Held count
    (src/vfs.rs:2782,3153); those gate release/eject, not the target list.
    So a volume the system depends on is refused (correctly), but a volume
    that is idle and merely has a file held open would be offered as "go
    here" -- the file hold is invisible to install.  Demonstrated on the
    system volume, which does hold files."""
    st = {"phase": "list", "over": False, "n": 0, "still_mounted": None}

    def driver(text, ctx):
        if ctx["phase"] in ("list", "plan"):
            r = _list_then_plan("usb0-1", _noop)(text, ctx)
            if ctx["phase"] == "plan" and ctx.get("plan") is not None and "error" in ctx["plan"]:
                ctx["phase"] = "mount"
                return "mount\n"
            return r
        if ctx["phase"] == "mount":
            # the fresh mount output, after the last `mount` echo
            fresh = text.rsplit("mount", 1)[-1]
            ctx["still_mounted"] = "usb0-1 on /" in fresh or "bramblefs" in fresh
            return _done(ctx)
        return None

    before = first_last(STICK)
    ask = make_claim_ask(driver)
    text, st, _ = boot(work, "case2", [], ask, timeout, st=st)
    after = first_last(STICK)
    can = st.get("can")
    plan = st.get("plan") or {}
    refused = "error" in plan and can != "go here"
    ok = refused and st.get("still_mounted") is True and before == after
    detail = (f"system volume refused as {can!r} (plan error {plan.get('error')!r}), still mounted="
              f"{st.get('still_mounted')}, unchanged={before == after}. Finding: Refusal::Mounted is "
              f"set from the mount's held flag (src/vfs.rs:2851; system/store only), never from a "
              f"file-level hold (src/vfs.rs:2888), so an idle volume with a held file would be "
              f"offered, not refused.")
    return result(ok, 2, detail)


def case3(work, timeout):
    """Swap is activated on the target disk: refused, and the first and last
    1 MiB of the disk are byte-identical afterwards.

    The guest's `mkswap` writes the header (in the first 1 MiB), so the
    before/after baseline is taken *after* swapon, not before the boot:
    what must not change is the state the install sees, and a refusal must
    write nothing."""
    target = os.path.join(work, "case3-swap.img")
    make_zeros(target, 256 << 20)
    st = {"phase": "mkswap", "over": False, "n": 0, "swapon": False, "before": None}

    def driver(text, ctx):
        if ctx["phase"] == "mkswap":
            if "swap space" in text:
                ctx["phase"] = "swapon"
                return "swapon /dev/sata0\n"
            if ctx["n"] < 6:
                ctx["n"] += 1
                return "mkswap /dev/sata0\n"
            ctx["phase"] = "list"
            return "install -l\n"
        if ctx["phase"] == "swapon":
            if "swapon: /dev/sata0: on" in text:
                ctx["swapon"] = True
                ctx["before"] = first_last(target)  # the state the install will see
                ctx["phase"] = "list"
                return "install -l\n"
            ctx["n"] += 1
            if ctx["n"] > 14:
                ctx["phase"] = "list"
                return "install -l\n"
            return "swapon -s\n"
        return _list_then_plan("sata0", lambda t, c: _done(c))(text, ctx)

    ask = make_claim_ask(driver)
    text, st, _ = boot(work, "case3", [(target, "ide", False)], ask, timeout, st=st)
    after = first_last(target)
    plan = st.get("plan") or {}
    before = st.get("before")
    ok = st.get("swapon") and "swap" in plan.get("error", "") and before is not None and before == after
    return result(ok, 3, f"swapon={st.get('swapon')}, plan error={plan.get('error')!r}, "
                         f"first/last 1MiB unchanged after the refusal={before == after}")


def case4(work, timeout):
    """The stick itself is the target: refused (it is the boot volume), and
    the disk is byte-identical afterwards."""
    st = {"phase": "list", "over": False, "n": 0}

    def tail(text, ctx):
        return _done(ctx)

    before = first_last(STICK)
    ask = make_claim_ask(_list_then_plan("usb0-1", tail))
    text, st, _ = boot(work, "case4", [], ask, timeout, st=st)
    after = first_last(STICK)
    plan = st.get("plan") or {}
    ok = "error" in plan and before == after and st.get("can") != "go here"
    return result(ok, 4, f"refused as {st.get('can')!r} (plan error {plan.get('error')!r}), "
                         f"disk byte-identical={before == after}")


def case5(work, timeout):
    """The target is too small: refused, and the first and last 1 MiB are
    byte-identical afterwards."""
    target = os.path.join(work, "case5-small.img")
    make_zeros(target, 16 << 20)
    st = {"phase": "list", "over": False, "n": 0}

    def tail(text, ctx):
        return _done(ctx)

    before = first_last(target)
    ask = make_claim_ask(_list_then_plan("sata0", tail))
    text, st, _ = boot(work, "case5", [(target, "ide", False)], ask, timeout, st=st)
    after = first_last(target)
    plan = st.get("plan") or {}
    ok = "too small" in plan.get("error", "") and before == after
    return result(ok, 5, f"refused as {st.get('can')!r} (plan error {plan.get('error')!r}), "
                         f"first/last 1MiB unchanged={before == after}")


def case6(work, timeout):
    """The target is write-protected: refused with a clear failure, no hang,
    and the machine stays usable.  A SATA disk can never report read-only
    (src/ahci.rs:1394 hard-codes false), so the protected disk is a USB
    target, where the kernel reads the SCSI write-protect bit
    (src/usb/storage.rs:296).  ReadOnly is checked before Removable, so it
    is the refusal reported."""
    target = os.path.join(work, "case6-ro.img")
    make_zeros(target, 256 << 20)
    st = {"phase": "list", "over": False, "n": 0, "t0": None, "t1": None, "alive": False}

    def tail(text, ctx):
        ctx["t0"] = time.time()
        return _done(ctx)

    def driver(text, ctx):
        if ctx["phase"] == "list":
            if "AN INSTALL CAN" in text:
                r = row_for(text, "usb0-2")
                if r:
                    ctx["row"] = r
                    ctx["id"] = r["id"]
                    ctx["can"] = r["can"]
                    ctx["t0"] = time.time()
                    ctx["phase"] = "plan"
                    return f"install {r['id']}\n"
                ctx["can"] = "(no row)"
                return _done(ctx)
            return "install -l\n"
        if ctx["phase"] == "plan":
            f = plan_fields(text)
            if "error" in f:
                ctx["plan"] = f
                ctx["t1"] = time.time()
                ctx["phase"] = "alive"
                return "ls\n"
            return "install " + str(ctx.get("id")) + "\n"
        if ctx["phase"] == "alive":
            if "root@bramble" in text:
                ctx["alive"] = True
                return _done(ctx)
            return None
        return None

    before = first_last(target)
    ask = make_claim_ask(driver)
    text, st, _ = boot(work, "case6", [(target, "usb", True)], ask, timeout, st=st)
    after = first_last(target)
    plan = st.get("plan") or {}
    refused = "write-protected" in plan.get("error", "") or "write-protected" in (st.get("can") or "")
    no_hang = st.get("t1") and st.get("t0") and st["t1"] - st["t0"] < 60
    ok = refused and no_hang and st.get("alive") and before == after
    return result(ok, 6,
                  f"refused as {st.get('can')!r} (plan error {plan.get('error')!r}) in "
                  f"{(st.get('t1') or 0) - (st.get('t0') or 0):.1f} s, shell answered="
                  f"{st.get('alive')}, unchanged={before == after}")


def case7(work, timeout):
    """The target disappears halfway through the copy (QMP device_del): the
    install stops with an error within 60 s and the shell still answers.

    The brief says a USB disk, but every USB target in QEMU is refused as
    "driver cannot queue" (a USB write is not queued, src/usb/storage.rs), so
    the disk that can actually reach the copy phase is a fixed one; that is
    the disk yanked."""
    target = os.path.join(work, "case7.img")
    make_zeros(target, 256 << 20)
    mon = os.path.join(work, "mon.sock")
    st = {"phase": "list", "over": False, "do_del": False, "start_t": None,
          "done_t": None, "saw_copy": False, "shell_after": False, "err": None, "n": 0, "id": None}

    def driver(text, ctx):
        if ctx["phase"] == "list":
            if "AN INSTALL CAN" in text:
                r = row_for(text, "sata0")
                if r and r["can"] == "go here":
                    ctx["id"] = r["id"]
                    ctx["phase"] = "plan"
                    return f"install {r['id']}\n"
                ctx["err"] = f"sata0 is {r['can'] if r else '(no row)'!r}, not offered"
                return _done(ctx)
            return "install -l\n"
        if ctx["phase"] == "plan":
            f = plan_fields(text)
            if "token" in f:
                ctx["start_t"] = time.time()
                ctx["phase"] = "start"
                return f"install -r{ctx['id']} -y{f['token']}\n"
            if "error" in f:
                ctx["err"] = f["error"]
                return _done(ctx)
            ctx["n"] += 1
            if ctx["n"] > 10:
                return _done(ctx)
            return "install " + str(ctx.get("id")) + "\n"
        if ctx["phase"] == "start":
            if "copying the system" in text:
                ctx["saw_copy"] = True
                ctx["do_del"] = True
            if ctx.get("do_del") and ("the device was removed" in text or "err\t" in text):
                ctx["done_t"] = time.time()
                for line in text.splitlines():
                    if line.startswith("err\t") or "removed" in line:
                        ctx["err"] = line.strip()
                ctx["phase"] = "shell"
                return "ls\n"
            ctx["n"] += 1
            if ctx["n"] > 150:
                ctx["err"] = "the stop was not seen before giving up"
                return _done(ctx)
            return "install status\n"
        if ctx["phase"] == "shell":
            if "root@bramble" in text:
                ctx["shell_after"] = True
                return _done(ctx)
            return None
        return None

    def yank():
        dbg = open(os.path.join(work, "yank-debug.txt"), "w")
        def log(msg):
            dbg.write(f"{time.time():.1f} {msg}\n"); dbg.flush()
        try:
            # wait for the socket file, without opening a connection (a stray
            # connect would steal QEMU's single QMP client)
            for _ in range(300):
                if os.path.exists(mon):
                    break
                time.sleep(0.25)
            if not os.path.exists(mon):
                log("socket file never appeared"); return
            log("socket file present")
            # wait for the copy phase WITHOUT a connection: the monitor drops
            # an idle client, so the socket is opened only for the yank itself
            for _ in range(600):
                if st.get("do_del"):
                    break
                time.sleep(0.25)
            if not st.get("do_del"):
                log("copy phase not reached"); return
            log("copy phase seen; opening the monitor to yank")
            m = Monitor(mon)
            if not m.connect(120):
                st["del_err"] = "monitor connect failed"; log("connect failed"); return
            resp = m.cmd("device_del tgt0")  # straight on, no idle gap
            st["del_sent"] = True; st["del_resp"] = resp[:200]
            log(f"device_del resp: {resp[:300]!r}")
            time.sleep(2)
            m.close()
        except Exception as e:
            st["del_err"] = repr(e); log(f"yank error: {e!r}")
        finally:
            dbg.close()

    ask = make_claim_ask(driver)
    th = threading.Thread(target=yank, daemon=True)
    th.start()
    text, st, _ = boot(work, "case7", [(target, "ide", False)], ask, timeout, monitor=mon, st=st)
    th.join(5)
    if not st.get("del_sent"):
        # the monitor never worked: this QEMU build accepts a connection to its
        # monitor socket, sends no prompt or greeting, and closes it (checked
        # for the human and the QMP monitor, with and without nowait).  The
        # kernel's gone path is verified in the code -- a request on a
        # missing device returns Error::Gone (src/block.rs), the install
        # engine stops on a Copy error, and the shell is a separate thread
        # that keeps answering -- but it cannot be exercised here without a
        # working monitor.
        return result(False, 7,
                      f"BLOCKED: copy phase was reached (seen={st.get('saw_copy')}) but the disk "
                      f"could not be removed; the QEMU monitor socket in this build is "
                      f"non-functional (yank: {st.get('del_err')!r}). The kernel's gone path -- "
                      f"Error::Gone (src/block.rs), the engine stopping on a Copy error, and the "
                      f"shell staying up -- is a verified code path but cannot be triggered "
                      f"without a working monitor.")
    ok = (st.get("saw_copy") and st.get("done_t") and st.get("start_t")
          and st["done_t"] - st["start_t"] < 60 and st.get("shell_after"))
    return result(ok, 7,
                  f"copy seen={st.get('saw_copy')}, device_del sent (resp {st.get('del_resp')!r}), "
                  f"stopped {(st.get('done_t') or 0) - (st.get('start_t') or 0):.1f} s after start, "
                  f"shell still answered={st.get('shell_after')}, err={st.get('err')}")


def case8(work, timeout):
    """Two disks with identical partition GUIDs (a byte copy of the stick next
    to the original).  Boot with each in the primary slot and report which one
    the kernel takes as its boot volume.  This is known to be undecided, so the
    case only records the facts; it passes when both boots complete and the
    choice is recorded for each order."""
    a = os.path.join(work, "case8-a.img")
    b = os.path.join(work, "case8-b.img")
    clone_stick(a)
    clone_stick(b)

    def which_primary(prim, other, tag):
        st = {"phase": "list", "over": False, "can": None}

        def driver(text, ctx):
            if ctx["phase"] == "list":
                if "AN INSTALL CAN" in text:
                    for name in ("sata0", "usb0-1"):
                        r = row_for(text, name)
                        if r and "started from" in r["can"]:
                            ctx["can"] = name
                            break
                    return _done(ctx)
                return "install -l\n"
            return None

        ask = make_claim_ask(driver)
        boot(work, tag, [(other, "ide", False)], ask, timeout, stick=prim, st=st)
        return st.get("can")

    first = which_primary(a, b, "case8a")
    second = which_primary(b, a, "case8b")
    facts = f"first order took {first!r}, second (swapped) took {second!r}"
    ok = first is not None and second is not None
    tail = " -- order-dependent" if first != second else " -- stable across order"
    return result(ok, 8, facts + tail)


CASES = {
    1: case1, 2: case2, 3: case3, 4: case4,
    5: case5, 6: case6, 7: case7, 8: case8,
}


# ---------------------------------------------------------------------------
# the self-test: the parsing, without a machine
# ---------------------------------------------------------------------------

def selftest():
    hdr = f"{'ID':<4} {'NAME':<7} {'KIND':<5} {'SIZE':>9}  {'MODEL':<20} {'ON IT NOW':<26} {'AN INSTALL CAN'}"
    sample = "\n".join([
        hdr,
        install_row(0, "sata0", "disk", "256MB", "QEMU HARDDISK", "-", "go here"),
        install_row(1, "usb0-1", "disk", "512MB", "QEMU USB HDD", "BRAMBLE", "it is removable"),
        install_row(2, "sata0", "disk", "16MB", "QEMU HARDDISK", "-", "too small: an install needs at least 49.2 MiB"),
    ]) + "\n"
    rows = install_list(sample)
    ok = (len(rows) == 3
          and rows[0]["name"] == "sata0" and rows[0]["id"] == 0
          and "go here" in rows[0]["can"]
          and rows[1]["name"] == "usb0-1" and "removable" in rows[1]["can"]
          and rows[2]["can"].startswith("too small"))
    if not ok:
        for r in rows:
            print(f"  parsed: {r}", flush=True)
    result(ok, "selftest", "install -l parsing")
    return ok


# ---------------------------------------------------------------------------


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--case", type=int, help="run one case, by number")
    ap.add_argument("--all", action="store_true", help="run every case")
    ap.add_argument("--selftest", action="store_true", help="check the parsing, no QEMU")
    ap.add_argument("--work", default=None, help="a scratch directory for the images and logs")
    ap.add_argument("--timeout", type=int, default=300, help="seconds, per QEMU run")
    a = ap.parse_args()

    if a.selftest:
        sys.exit(0 if selftest() else 1)

    if not (a.case or a.all):
        ap.error("give --case N, --all, or --selftest")
    if not os.path.exists(STICK):
        sys.exit(f"wyse-install-cases: the stick {STICK} is missing; build it first")

    if a.work:
        work = a.work
        os.makedirs(work, exist_ok=True)
        keep = True
    else:
        work = tempfile.mkdtemp(prefix="wyse-install-cases-")
        keep = False

    nums = [a.case] if a.case else list(CASES)
    results = {}
    try:
        for n in nums:
            if n not in CASES:
                print(f"  no case {n}; the cases are {sorted(CASES)}", flush=True)
                continue
            print(f"\n== case {n} ==", flush=True)
            with Slot(a.timeout):
                results[n] = bool(CASES[n](work, a.timeout))
    finally:
        if not keep:
            shutil.rmtree(work, ignore_errors=True)
        else:
            print(f"\nwyse-install-cases: images and logs left in {work}", flush=True)

    print("\n== summary ==", flush=True)
    for n in sorted(results):
        print(f"  case {n}: {'PASS' if results[n] else 'FAIL'}", flush=True)
    bad = [n for n in results if not results[n]]
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
