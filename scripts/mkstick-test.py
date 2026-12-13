#!/usr/bin/env python3
"""Independent checks for scripts/mkstick.py.

Builds a test image (a file over 10 MiB, nested folders, names needing long
file names, an empty file), parses it back - GPT headers and CRCs, BPB, FAT
chains, LFN reassembly - and compares every file byte for byte. On macOS it
then verifies the image with the platform's own tools: hdiutil attach,
fsck_msdos on the partition, diskutil mount readOnly, compare, unmount,
detach. Prints PASS or FAIL.

Usage: python3 -I mkstick-test.py
Standard library only. Writes only inside a temporary directory (kept, with
its path printed, when a check fails).
"""
import datetime
import importlib.util
import os
import plistlib
import shutil
import struct
import subprocess
import sys
import tempfile
import zlib

SECTOR = 512
SIZE_MIB = 64
EPOCH = "1590966896"              # fixed SOURCE_DATE_EPOCH for the test builds
EFI_TYPE = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B"
VOL_LABEL = "BRAMBLE"
HERE = os.path.dirname(os.path.abspath(__file__))
MKSTICK = os.path.join(HERE, "mkstick.py")

TOTAL = SIZE_MIB * 2048           # sectors of the whole image
PART_START = 2048                 # 1 MiB aligned
PART_LAST = TOTAL - 34            # backup GPT: 32 entry sectors plus header
PART_SECTORS = PART_LAST - PART_START + 1
ENTRY_SECTORS = (128 * 128 + SECTOR - 1) // SECTOR      # 32
FIRST_USABLE = 2 + ENTRY_SECTORS                        # 34
BACKUP_ENTRIES = TOTAL - 1 - ENTRY_SECTORS              # total - 33

failures = []


def fail(why):
    failures.append(why)
    print("FAIL: %s" % why)


def check(cond, why):
    if not cond:
        fail(why)
    return bool(cond)


def guid_bytes(text):
    """Encode '8-4-4-4-12' GUID text into the mixed-endian on-disk bytes."""
    raw = bytes.fromhex("".join(text.split("-")))
    return raw[0:4][::-1] + raw[4:6][::-1] + raw[6:8][::-1] + raw[8:]


def lfn_checksum(name11):
    s = 0
    for b in name11:
        s = (((s & 1) << 7) + (s >> 1) + b) & 0xFF
    return s


def dos_to_epoch(ftime, fdate):
    dt = datetime.datetime(1980 + (fdate >> 9), (fdate >> 5) & 0x0F, fdate & 0x1F,
                           ftime >> 11, (ftime >> 5) & 0x3F, (ftime & 0x1F) * 2)
    return int((dt - datetime.datetime(1970, 1, 1)).total_seconds())


def entry_times(ent):
    return (struct.unpack_from("<H", ent, 22)[0], struct.unpack_from("<H", ent, 24)[0])


def entry_first(ent):
    return struct.unpack_from("<H", ent, 20)[0] << 16 | struct.unpack_from("<H", ent, 26)[0]


def entry_size(ent):
    return struct.unpack_from("<I", ent, 28)[0]


# --- test sources ------------------------------------------------------------

def make_sources(tmp):
    """Write the test sources; return [(name, path), ...] for NAME=SOURCE."""
    root = os.path.join(tmp, "src")
    os.makedirs(os.path.join(root, "EFI", "BOOT"))
    items = [
        ("big.bin", os.urandom(11 << 20)),                    # over 10 MiB
        ("bramble-firmware.cpio", os.urandom(200000)),        # needs an LFN
        ("bramble-wyse.img", os.urandom(1234)),               # needs an LFN
        ("empty.cfg", b""),                                   # empty file
        ("hello.txt", b"hello world data\n"),                 # short, lower case: LFN
        ("EFI/BOOT/BOOTX64.EFI", os.urandom(4096)),           # plain 8.3, nested
        ("EFI/BOOT/UEFI-Application-With-A-Very-Long-Name.efi",
         os.urandom(3000)),                                   # three LFN fragments
    ]
    out = []
    for name, data in items:
        path = os.path.join(root, *name.split("/"))
        with open(path, "wb") as fh:
            fh.write(data)
        out.append((name, path))
    return out


def build(tmp, sources, out_name):
    out = os.path.join(tmp, out_name)
    args = [sys.executable, "-I", MKSTICK, out, "--size-mib", str(SIZE_MIB)]
    args += ["%s=%s" % (name, path) for name, path in sources]
    env = dict(os.environ, SOURCE_DATE_EPOCH=EPOCH)
    return out, subprocess.run(args, capture_output=True, text=True, env=env)


# --- GPT ---------------------------------------------------------------------

def load_mkstick():
    spec = importlib.util.spec_from_file_location("mkstick", MKSTICK)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def check_protective_mbr():
    mk = load_mkstick()
    # A disk too large for 32-bit sector counts: the UEFI spec says the
    # protective MBR size field takes 0xFFFFFFFF. No image is built.
    mbr = mk.protective_mbr(2**32 + 1000)
    check(mbr[450] == 0xEE, "capped protective entry lost its 0xEE type")
    check(struct.unpack_from("<I", mbr, 454)[0] == 1, "capped protective entry must start at LBA 1")
    check(struct.unpack_from("<I", mbr, 458)[0] == 0xFFFFFFFF, "protective MBR size must cap at 0xFFFFFFFF")
    check(mbr[510:512] == b"\x55\xAA", "capped protective MBR lost its signature")
    # A normal disk keeps its exact size.
    mbr = mk.protective_mbr(131072)
    check(struct.unpack_from("<I", mbr, 458)[0] == 131071, "protective MBR size wrong for a small disk")


def check_gpt(path):
    with open(path, "rb") as fh:
        fh.seek(0)
        mbr = fh.read(SECTOR)
        check(mbr[510:512] == b"\x55\xaa", "MBR has no 0x55AA signature")
        check(mbr[450] == 0xEE, "MBR has no 0xEE protective entry")
        check(struct.unpack_from("<I", mbr, 454)[0] == 1
              and struct.unpack_from("<I", mbr, 458)[0] == TOTAL - 1,
              "protective MBR entry must start at LBA 1 and cover the disk")

        fh.seek(SECTOR)
        hdr = fh.read(SECTOR)
        check(hdr[0:8] == b"EFI PART", "GPT signature missing at LBA 1")
        rev, hsize = struct.unpack_from("<II", hdr, 8)
        check(rev == 0x00010000 and hsize == 92, "GPT revision or header size wrong")
        hcrc = struct.unpack_from("<I", hdr, 16)[0]
        calc = zlib.crc32(hdr[:16] + b"\x00\x00\x00\x00" + hdr[20:92]) & 0xFFFFFFFF
        check(hcrc == calc, "GPT header CRC32 wrong (must cover the 92 header bytes)")
        my, alt, fu, lu = struct.unpack_from("<QQQQ", hdr, 24)
        elba, nent, esz, ecrc = struct.unpack_from("<QIII", hdr, 72)
        disk_guid = hdr[56:72]
        check((my, alt) == (1, TOTAL - 1), "GPT header LBA fields wrong")
        check((fu, lu) == (FIRST_USABLE, PART_LAST), "GPT usable LBA range wrong")
        check(disk_guid not in (b"\x00" * 16, b"\xff" * 16), "disk GUID is null")
        check((elba, nent, esz) == (2, 128, 128),
              "partition entry array is not 128 entries of 128 bytes at LBA 2")
        fh.seek(elba * SECTOR)
        entries = fh.read(nent * esz)
        check(zlib.crc32(entries) & 0xFFFFFFFF == ecrc, "partition entry CRC32 wrong")
        ent0 = entries[:128]
        check(ent0[0:16] == guid_bytes(EFI_TYPE), "partition is not an EFI System Partition")
        check(ent0[16:32] not in (b"\x00" * 16, b"\xff" * 16), "partition GUID is null")
        check(struct.unpack_from("<QQ", ent0, 32) == (PART_START, PART_LAST),
              "partition does not start 1 MiB aligned and fill the disk")
        check(ent0[56:70].decode("utf-16-le", "replace") == VOL_LABEL
              and ent0[70:72] == b"\x00\x00", "partition name is not BRAMBLE")
        check(entries[128:] == b"\x00" * (len(entries) - 128),
              "unused partition entries are not zero")

        fh.seek((TOTAL - 1) * SECTOR)
        bh = fh.read(SECTOR)
        check(bh[0:8] == b"EFI PART", "backup GPT header missing at the end of the disk")
        bcrc = struct.unpack_from("<I", bh, 16)[0]
        bcalc = zlib.crc32(bh[:16] + b"\x00\x00\x00\x00" + bh[20:92]) & 0xFFFFFFFF
        check(bcrc == bcalc, "backup GPT header CRC32 wrong")
        bmy, balt = struct.unpack_from("<QQ", bh, 24)
        belba = struct.unpack_from("<Q", bh, 72)[0]
        check((bmy, balt, belba) == (TOTAL - 1, 1, BACKUP_ENTRIES),
              "backup GPT LBA fields wrong")
        check(bh[56:72] == disk_guid, "backup disk GUID differs from the primary")
        fh.seek(belba * SECTOR)
        bentries = fh.read(nent * esz)
        check(zlib.crc32(bentries) & 0xFFFFFFFF == ecrc, "backup entry CRC32 wrong")
        check(bentries[:128] == ent0, "backup partition entry differs from the primary")
        check(bentries[128:] == b"\x00" * (len(bentries) - 128),
              "unused backup entries are not zero")


# --- FAT32 -------------------------------------------------------------------

class Fat:
    """Read-only FAT32 view of the partition inside the image."""

    EOF = 0x0FFFFFF8

    def __init__(self, fh, start):
        self.fh = fh
        self.start = start
        fh.seek(start * SECTOR)
        boot = fh.read(SECTOR)
        self.boot = boot
        check(boot[510:512] == b"\x55\xaa", "boot sector has no 0x55AA signature")
        self.bps = struct.unpack_from("<H", boot, 11)[0]
        self.spc = boot[13]
        self.reserved = struct.unpack_from("<H", boot, 14)[0]
        self.nfats = boot[16]
        self.media = boot[21]
        self.hidden = struct.unpack_from("<I", boot, 28)[0]
        self.total32 = struct.unpack_from("<I", boot, 32)[0]
        self.fat_size = struct.unpack_from("<I", boot, 36)[0]
        self.root = struct.unpack_from("<I", boot, 44)[0]
        self.fsinfo = struct.unpack_from("<H", boot, 48)[0]
        self.backup = struct.unpack_from("<H", boot, 50)[0]
        check(self.bps == 512, "sector size is not 512")
        check(self.spc in (1, 2, 4, 8, 16, 32, 64, 128),
              "sectors per cluster is not a power of two")
        check(self.reserved == 32, "reserved sector count is not 32")
        check(self.nfats == 2, "FAT count is not 2")
        check(self.media == 0xF8, "media byte is not 0xF8")
        check(self.hidden == start, "hidden sectors does not match the partition start")
        check(self.total32 == PART_SECTORS, "BPB total sector count wrong")
        check(self.root == 2, "root directory is not at cluster 2")
        check(self.fsinfo == 1, "FSInfo sector is not 1")
        check(self.backup == 6, "backup boot sector is not 6")
        check(boot[82:90] == b"FAT32   ", "FAT32 type string missing")
        check(boot[71:82].decode("ascii", "replace").strip() == VOL_LABEL,
              "volume label is not BRAMBLE")
        fh.seek((start + 6) * SECTOR)
        check(fh.read(SECTOR) == boot, "backup boot sector differs from the boot sector")
        data = self.total32 - self.reserved - self.nfats * self.fat_size
        self.clusters = data // self.spc
        check(self.clusters >= 65525, "cluster count is below the FAT32 minimum")
        check(self.fat_size * SECTOR // 4 >= self.clusters + 2,
              "FATs are too small for the cluster count")
        fat_len = self.fat_size * SECTOR
        fh.seek((start + self.reserved) * SECTOR)
        fat1 = fh.read(fat_len)
        fh.seek((start + self.reserved + self.fat_size) * SECTOR)
        fat2 = fh.read(fat_len)
        check(fat1 == fat2, "the two FAT copies differ")
        self.fat = fat1

    def ent(self, c):
        return struct.unpack_from("<I", self.fat, c * 4)[0] & 0x0FFFFFFF

    def cluster(self, c):
        lba = self.start + self.reserved + self.nfats * self.fat_size + (c - 2) * self.spc
        self.fh.seek(lba * SECTOR)
        return self.fh.read(self.spc * SECTOR)

    def chain(self, first):
        out = []
        seen = set()
        c = first
        while 2 <= c <= self.clusters + 1 and c not in seen:
            seen.add(c)
            out.append(c)
            nxt = self.ent(c)
            if nxt >= self.EOF:
                break
            c = nxt
        return out

    def dir_bytes(self, first):
        return b"".join(self.cluster(c) for c in self.chain(first))


def parse_dir(raw):
    """Split directory bytes into records: (32-byte entry, [LFN entries])."""
    recs = []
    lfn = []
    for off in range(0, len(raw) - len(raw) % 32, 32):
        ent = raw[off:off + 32]
        if ent[0] == 0x00:
            break
        if ent[11] == 0x0F:
            lfn.append(ent)
            continue
        recs.append((ent, lfn))
        lfn = []
    return recs


def short_name(ent):
    base = ent[0:8].rstrip(b" ").decode("ascii", "replace")
    ext = ent[8:11].rstrip(b" ").decode("ascii", "replace")
    return base + ("." + ext if ext else "")


def lfn_name(lfn_ents, short11):
    """Reassemble and validate a long name from its LFN entries."""
    chk = lfn_checksum(short11)
    parts = {}
    for i, ent in enumerate(lfn_ents):
        check(ent[13] == chk, "LFN checksum does not match the 8.3 name")
        ordinal = ent[0] & 0x3F
        check(ordinal == len(lfn_ents) - i, "LFN ordinals are out of order")
        if i == 0:
            check(ent[0] & 0x40, "first LFN entry lacks the 0x40 flag")
        else:
            check(not ent[0] & 0x40, "stray 0x40 flag on an LFN entry")
        parts[ordinal] = (ent[1:11] + ent[14:26] + ent[28:32]).decode("utf-16-le", "replace")
    return "".join(parts[k] for k in sorted(parts)).split("\x00")[0]


def check_volume(path, sources, expected):
    with open(path, "rb") as fh:
        fat = Fat(fh, PART_START)
        check(fat.ent(0) >= fat.EOF and fat.ent(1) >= fat.EOF,
              "FAT entries 0 and 1 are not reserved")

        fh.seek((PART_START + 1) * SECTOR)
        info = fh.read(SECTOR)
        check(struct.unpack_from("<I", info, 0)[0] == 0x41615252,
              "FSInfo lead signature missing")
        check(struct.unpack_from("<I", info, 484)[0] == 0x61417272,
              "FSInfo structure signature missing")
        check(info[508:512] == b"\x00\x00\x55\xaa", "FSInfo trail signature missing")
        free = struct.unpack_from("<I", info, 488)[0]
        hint = struct.unpack_from("<I", info, 492)[0]
        actual = sum(1 for c in range(2, fat.clusters + 2) if fat.ent(c) == 0)
        check(free == actual,
              "FSInfo free-cluster count wrong (%d, expected %d)" % (free, actual))
        check(hint == 0xFFFFFFFF or fat.ent(hint) == 0,
              "FSInfo next-free hint does not point at a free cluster")

        used = set()

        def take(chain, what):
            check(bool(chain), "empty cluster chain for %s" % what)
            check(all(b == a + 1 for a, b in zip(chain, chain[1:])),
                  "cluster chain for %s is not contiguous" % what)
            check(fat.ent(chain[-1]) >= fat.EOF,
                  "cluster chain for %s does not end in EOF" % what)
            for c in chain:
                check(c not in used, "cluster %d is claimed twice (%s)" % (c, what))
                used.add(c)

        def visit(first, parent_first, parent_is_root, is_root, tree, where):
            recs = parse_dir(fat.dir_bytes(first))
            if is_root:
                # The FAT32 specification gives the root directory no "."
                # and ".." entries: only the volume label and the children.
                check(bool(recs) and recs[0][0][11] & 0x08,
                      "root directory has no volume label entry")
                check(bool(recs) and short_name(recs[0][0]) == VOL_LABEL,
                      "volume label entry is not BRAMBLE")
                if recs:
                    check(dos_to_epoch(*entry_times(recs[0][0])) == int(EPOCH),
                          "volume label timestamp is not SOURCE_DATE_EPOCH")
                check(all(short_name(e[0]) not in (".", "..") for e in recs),
                      "root directory must not contain . or .. entries")
                recs = recs[1:]
            else:
                if not check(len(recs) >= 2,
                             "directory %r lacks . and .. entries" % where):
                    return
                dot, dotdot = recs[0], recs[1]
                check(dot[0][11] == 0x10 and short_name(dot[0]) == ".",
                      "'.' entry is wrong in %r" % where)
                check(entry_first(dot[0]) == first, "'.' cluster is wrong in %r" % where)
                want_dd = 0 if parent_is_root else parent_first
                check(dotdot[0][11] == 0x10 and short_name(dotdot[0]) == "..",
                      "'..' entry is wrong in %r" % where)
                check(entry_first(dotdot[0]) == want_dd,
                      "'..' cluster is wrong in %r (found %d, want %d)"
                      % (where, entry_first(dotdot[0]), want_dd))
                recs = recs[2:]

            kids = {}
            for ent, lfn in recs:
                name = lfn_name(lfn, ent[0:11]) if lfn else short_name(ent)
                if not lfn:
                    check(name == name.upper(),
                          "entry %r in %r has no LFN and is not upper case" % (name, where))
                check(ent[11] in (0x10, 0x20),
                      "entry %r in %r has unexpected attribute 0x%02x"
                      % (name, where, ent[11]))
                check(name not in kids, "duplicate entry %r in %r" % (name, where))
                kids[name] = (ent[11], entry_first(ent), entry_size(ent), ent)
            check(set(kids) == set(tree),
                  "children of %r: found %s, expected %s"
                  % (where, sorted(kids), sorted(tree)))

            for name, (kind, val) in sorted(tree.items()):
                if name not in kids:
                    continue
                attr, cfirst, csize, ent = kids[name]
                if kind == "dir":
                    check(attr == 0x10, "%r is not a directory" % (where + name))
                    take(fat.chain(cfirst), where + name)
                    # The child's parent is this directory: pass this
                    # directory's first cluster and whether it is the root.
                    visit(cfirst, first, is_root, False, val, where + name + "/")
                else:
                    check(attr == 0x20, "%r is not a file" % (where + name))
                    want = open(val, "rb").read()
                    check(csize == len(want), "size is wrong for %s" % name)
                    check(dos_to_epoch(*entry_times(ent)) == int(EPOCH),
                          "timestamp of %s is not SOURCE_DATE_EPOCH" % name)
                    if want:
                        chain = fat.chain(cfirst)
                        take(chain, name)
                        check(len(chain) == (len(want) + fat.spc * SECTOR - 1)
                              // (fat.spc * SECTOR), "cluster count is wrong for %s" % name)
                        data = b"".join(fat.cluster(c) for c in chain)[:len(want)]
                        check(data == want, "content of %s differs from the source" % name)
                    else:
                        check(fat.chain(cfirst) == [], "empty file %s has clusters" % name)

        take(fat.chain(fat.root), "root directory")
        visit(fat.root, 0, True, True, expected, "/")


def build_expected(sources):
    tree = {}
    for name, path in sources:
        node = tree
        parts = name.split("/")
        for part in parts[:-1]:
            node = node.setdefault(part, ("dir", {}))
            node = node[1]
        node[parts[-1]] = ("file", path)
    tree.setdefault("bramble", ("dir", {}))
    return tree


# --- reproducibility and refusal ---------------------------------------------

def check_deterministic(first, second):
    with open(first, "rb") as a, open(second, "rb") as b:
        while True:
            x, y = a.read(1 << 20), b.read(1 << 20)
            if x != y:
                fail("two builds from identical inputs are not byte-identical")
                return
            if not x:
                return


def check_refusal(tmp, sources):
    out = os.path.join(tmp, "tiny.img")
    args = [sys.executable, "-I", MKSTICK, out, "--size-mib", "4",
            "%s=%s" % sources[0]]
    env = dict(os.environ, SOURCE_DATE_EPOCH=EPOCH)
    r = subprocess.run(args, capture_output=True, text=True, env=env)
    check(r.returncode != 0, "mkstick accepted an image too small for FAT32")
    check(not os.path.exists(out), "mkstick wrote an image it should have refused")
    check(len(r.stdout.strip().splitlines()) == 1,
          "refusal message is not one line: %r" % r.stdout)


# --- macOS verification -------------------------------------------------------

def check_macos(path, sources):
    if sys.platform != "darwin":
        print("macOS checks skipped (not macOS)")
        return
    dev = None
    mounted = None
    try:
        r = subprocess.run(["hdiutil", "attach", "-readonly", "-nomount",
                            "-imagekey", "diskimage-class=CRawDiskImage", path],
                           capture_output=True, text=True)
        if not check(r.returncode == 0, "hdiutil attach failed: %s" % r.stderr.strip()):
            return
        dev = r.stdout.splitlines()[0].split()[0]
        part = dev + "s1"

        fs = subprocess.run(["fsck_msdos", "-n", dev.replace("/disk", "/rdisk") + "s1"],
                            capture_output=True, text=True)
        text = fs.stdout + fs.stderr
        check(fs.returncode == 0
              and "incorrect" not in text and "non-zero" not in text
              and "Correct?" not in text,
              "fsck_msdos found problems (exit %d):\n%s" % (fs.returncode, text))

        mnt = subprocess.run(["diskutil", "mount", "readOnly", part],
                             capture_output=True, text=True)
        if not check(mnt.returncode == 0, "diskutil mount failed: %s" % mnt.stderr.strip()):
            return
        mounted = part
        info = plistlib.loads(subprocess.run(["diskutil", "info", "-plist", part],
                                             capture_output=True).stdout)
        check(info.get("VolumeName") == VOL_LABEL,
              "mounted volume name is not BRAMBLE")
        mp = info.get("MountPoint", "")
        if not check(bool(mp), "no mount point for %s" % part):
            return

        for name, src in sources:
            target = os.path.join(mp, *name.split("/"))
            if not check(os.path.isfile(target), "mounted volume is missing %s" % name):
                continue
            with open(src, "rb") as a, open(target, "rb") as b:
                check(a.read() == b.read(), "mounted %s differs from the source" % name)
        saved = os.path.join(mp, "bramble")
        check(os.path.isdir(saved) and not os.listdir(saved),
              "bramble folder is missing or not empty on the mounted volume")
        check(os.path.isdir(os.path.join(mp, "EFI", "BOOT")),
              "EFI/BOOT folder is missing on the mounted volume")
    finally:
        if mounted:
            subprocess.run(["diskutil", "unmount", mounted], capture_output=True)
        if dev:
            d = subprocess.run(["hdiutil", "detach", dev], capture_output=True, text=True)
            if d.returncode != 0:
                subprocess.run(["hdiutil", "detach", "-force", dev], capture_output=True)


# --- driver -------------------------------------------------------------------

def run(tmp):
    sources = make_sources(tmp)
    img, r = build(tmp, sources, "stick.img")
    if not check(r.returncode == 0, "mkstick failed: %s%s" % (r.stdout, r.stderr)):
        return
    print("built %s" % img)

    check_gpt(img)
    print("GPT ok" if not failures else "GPT has failures")
    before = len(failures)
    check_protective_mbr()
    print("protective MBR cap ok" if len(failures) == before else "protective MBR cap has failures")
    before = len(failures)
    check_volume(img, sources, build_expected(sources))
    print("FAT32 volume ok" if len(failures) == before else "volume has failures")

    img2, r = build(tmp, sources, "stick2.img")
    check(r.returncode == 0, "second mkstick build failed: %s%s" % (r.stdout, r.stderr))
    check_deterministic(img, img2)
    print("reproducible build ok")

    check_refusal(tmp, sources)
    print("refusal ok")

    before = len(failures)
    check_macos(img, sources)
    print("macOS checks ok" if len(failures) == before else "macOS checks have failures")


def main():
    tmp = tempfile.mkdtemp(prefix="mkstick-test-")
    keep = True
    try:
        run(tmp)
        keep = False
    except Exception as exc:
        fail("unexpected error: %s: %s" % (type(exc).__name__, exc))
    finally:
        if keep:
            print("artifacts kept in %s" % tmp)
        else:
            shutil.rmtree(tmp, ignore_errors=True)
    if failures:
        print("FAIL")
        sys.exit(1)
    print("PASS")
    sys.exit(0)


if __name__ == "__main__":
    main()