#!/usr/bin/env python3
"""Build a UEFI USB stick image: a GPT disk holding one FAT32 partition.

Usage: python3 -I mkstick.py OUT.img [--size-mib N] NAME=SOURCE [NAME=SOURCE ...]

Standard library only. Writes only OUT.img. NAME may contain folders
(EFI/BOOT/BOOTX64.EFI); the folders are created with "." and ".." entries
(the root directory itself has none, per the FAT32 specification).
An empty "bramble" folder is always added (Bramble's saved folder).

The disk GUID and the partition GUID are derived deterministically from the
image contents, and every timestamp comes from SOURCE_DATE_EPOCH (or a fixed
date), so the same inputs always build a byte-identical image.

Layout (512-byte sectors):
  LBA 0            protective MBR (one 0xEE entry covering the disk)
  LBA 1            primary GPT header
  LBA 2..33        partition entry array (128 entries of 128 bytes)
  LBA total-33..   backup entry array, then the backup GPT header at total-1
  one partition from LBA 2048 (1 MiB) to total-34, type EFI System Partition,
  named BRAMBLE, holding a FAT32 volume:
    sector 0       boot sector (BPB)
    sector 1       FSInfo
    sector 6       backup boot sector
    two FATs, root directory at cluster 2
"""
import datetime
import hashlib
import os
import struct
import sys
import zlib

SECTOR = 512
RESERVED_SECTORS = 32          # boot sector, FSInfo, backup boot sector, slack
FAT_COUNT = 2
ROOT_CLUSTER = 2
PART_START = 2048              # 1 MiB aligned
PARTITION_ENTRIES = 128
ENTRY_SIZE = 128
MIN_CLUSTERS = 65525           # FAT32 specification minimum cluster count
FAT32_TYPE_GUID = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B"
FIXED_DATE = (2020, 6, 15, 12, 34, 56)   # used when SOURCE_DATE_EPOCH is unset
EFI_SIG = b"EFI PART"
VOL_LABEL = "BRAMBLE"

# The 8.3 name field keeps only these characters (a conservative subset of the
# MS-DOS set); anything else is folded away and carried by the LFN entries.
_KEEP = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789!#$%&'()^-@`{}~_"

DOT = b"." + b" " * 10         # "." directory entry name field
DOTDOT = b".." + b" " * 9      # ".." directory entry name field


def fail(why):
    print(why)
    sys.exit(1)


# --- GUIDs and CRCs ---------------------------------------------------------

def guid_bytes(text):
    """Encode '8-4-4-4-12' hex text into 16 mixed-endian GPT bytes."""
    raw = bytes.fromhex("".join(text.split("-")))
    return raw[0:4][::-1] + raw[4:6][::-1] + raw[6:8][::-1] + raw[8:]


def uuid_from_hash(tag, payload):
    """A deterministic RFC 4122-shaped UUID: SHA-256 of tag+payload, version
    5, RFC 4122 variant. Identical inputs always give the identical UUID."""
    digest = bytearray(hashlib.sha256(tag + payload).digest()[:16])
    digest[6] = (digest[6] & 0x0F) | 0x50   # version 5 (name-based)
    digest[8] = (digest[8] & 0x3F) | 0x80   # variant 10xx
    return bytes(digest)


def header_crc(hdr):
    """GPT header CRC32 over the HeaderSize (92) bytes of the header with
    its own CRC field zeroed (UEFI spec 5.3.2). macOS rejects a GPT whose
    header CRC is computed over the whole sector and falls back to MBR."""
    h = bytearray(hdr[:92])
    h[16:20] = b"\x00\x00\x00\x00"
    return zlib.crc32(bytes(h)) & 0xFFFFFFFF


def gpt_header(my_lba, alternate_lba, first_usable, last_usable,
               entry_lba, disk_guid, entry_crc):
    hdr = bytearray(SECTOR)
    hdr[0:8] = EFI_SIG
    struct.pack_into("<I", hdr, 8, 0x00010000)          # revision 1.0
    struct.pack_into("<I", hdr, 12, 92)                 # header size
    struct.pack_into("<Q", hdr, 24, my_lba)
    struct.pack_into("<Q", hdr, 32, alternate_lba)
    struct.pack_into("<Q", hdr, 40, first_usable)
    struct.pack_into("<Q", hdr, 48, last_usable)
    hdr[56:72] = disk_guid
    struct.pack_into("<Q", hdr, 72, entry_lba)
    struct.pack_into("<I", hdr, 80, PARTITION_ENTRIES)
    struct.pack_into("<I", hdr, 84, ENTRY_SIZE)
    struct.pack_into("<I", hdr, 88, entry_crc)
    struct.pack_into("<I", hdr, 16, header_crc(hdr))
    return bytes(hdr)


def partition_entry(part_guid, first_lba, last_lba):
    ent = bytearray(ENTRY_SIZE)
    ent[0:16] = guid_bytes(FAT32_TYPE_GUID)
    ent[16:32] = part_guid
    struct.pack_into("<Q", ent, 32, first_lba)
    struct.pack_into("<Q", ent, 40, last_lba)
    raw = VOL_LABEL.encode("utf-16-le")
    ent[56:56 + len(raw)] = raw
    return bytes(ent)


def protective_mbr(total_sectors):
    mbr = bytearray(SECTOR)
    e = 446
    mbr[e + 4] = 0xEE                                   # protective type
    # The entry must start at LBA 1 and cover the whole disk: EDK2 (the
    # firmware on the Wyse 5070) refuses to map a GPT partition whose
    # protective entry starts anywhere else, and this is the standard
    # Windows/gdisk/Apple convention.
    struct.pack_into("<I", mbr, e + 8, 1)
    # The size field is 32 bits; the UEFI spec says to use 0xFFFFFFFF when
    # the disk does not fit (anything over 2 TiB at 512-byte sectors).
    struct.pack_into("<I", mbr, e + 12, min(total_sectors - 1, 0xFFFFFFFF))
    mbr[510:512] = b"\x55\xAA"
    return bytes(mbr)


# --- FAT32 geometry ---------------------------------------------------------

def fat_geometry(part_sectors, spc):
    """Resolve the circular cluster-count / FAT-size dependency."""
    fat_size = max(1, (part_sectors * 4) // (spc * SECTOR) + 2)
    for _ in range(64):
        clusters = (part_sectors - RESERVED_SECTORS - FAT_COUNT * fat_size) // spc
        want = ((clusters + 2) * 4 + SECTOR - 1) // SECTOR
        if want == fat_size:
            return fat_size, clusters
        fat_size = want
    clusters = (part_sectors - RESERVED_SECTORS - FAT_COUNT * fat_size) // spc
    # The iteration can oscillate by one sector; a FAT one sector too small
    # would leave the last clusters unaddressable, so grow it until it fits.
    while ((clusters + 2) * 4 + SECTOR - 1) // SECTOR > fat_size:
        fat_size += 1
        clusters = (part_sectors - RESERVED_SECTORS - FAT_COUNT * fat_size) // spc
    return fat_size, clusters


def choose_spc(part_sectors):
    """Sensible sectors per cluster for the size (Windows-like: bigger volume,
    bigger cluster), clamped so the volume keeps at least MIN_CLUSTERS."""
    size = part_sectors * SECTOR
    if size >= (16 << 30):
        target = 64            # a card-sized volume: 1 MB of table for 8 GB
    elif size >= (8 << 30):
        target = 16
    elif size >= (256 << 20):
        target = 8
    elif size >= (64 << 20):
        target = 4
    else:
        target = 1
    best = 1
    for spc in (1, 2, 4, 8, 16, 32, 64, 128):
        if spc > target:
            break
        if fat_geometry(part_sectors, spc)[1] >= MIN_CLUSTERS:
            best = spc
    return best


# --- timestamps -------------------------------------------------------------

def dos_timestamp(epoch):
    """DOS time and date for a Unix epoch, clamped to the representable range."""
    if epoch < 315532800:      # 1980-01-01, the FAT epoch
        epoch = 315532800
    if epoch > 4306771198:     # 2107-12-31, the largest representable date
        epoch = 4306771198
    dt = datetime.datetime(1970, 1, 1) + datetime.timedelta(seconds=epoch)
    fdate = ((dt.year - 1980) << 9) | (dt.month << 5) | dt.day
    ftime = (dt.hour << 11) | (dt.minute << 5) | (dt.second // 2)
    return ftime, fdate


def epoch_from_env():
    raw = os.environ.get("SOURCE_DATE_EPOCH")
    if raw is None:
        y, mo, d, h, mi, s = FIXED_DATE
        dt = datetime.datetime(y, mo, d, h, mi, s)
        return int((dt - datetime.datetime(1970, 1, 1)).total_seconds())
    try:
        return int(raw)
    except ValueError:
        fail("SOURCE_DATE_EPOCH must be an integer number of seconds")


# --- 8.3 and LFN names ------------------------------------------------------

def lfn_checksum(name11):
    s = 0
    for b in name11:
        s = (((s & 1) << 7) + (s >> 1) + b) & 0xFF
    return s


def plain_83(name):
    """The 11-byte 8.3 field when name is already a plain upper-case 8.3
    name, else None (then an LFN entry is required)."""
    base, sep, ext = name.rpartition(".")
    if not sep:
        base, ext = name, ""
    if not base or len(base) > 8 or not all(c in _KEEP for c in base):
        return None
    if ext and (len(ext) > 3 or not all(c in _KEEP for c in ext)):
        return None
    if base != base.upper() or ext != ext.upper():
        return None          # not a plain upper-case 8.3 name: needs an LFN
    return base.ljust(8).encode("ascii") + ext.ljust(3).encode("ascii")


def make_short_name(name, taken):
    """An 11-byte 8.3 field for name, unique within taken (a set of
    lower-cased 11-char strings already used in the directory)."""
    base, sep, ext = name.rpartition(".")
    if not sep:
        base, ext = name, ""
    base = "".join(c for c in base.upper() if c in _KEEP)
    ext = "".join(c for c in ext.upper() if c in _KEEP)[:3]
    if not base:
        base = "FILE"
    if len(base) <= 8:
        cand = base.ljust(8).encode("ascii") + ext.ljust(3).encode("ascii")
        if cand.decode("ascii").lower() not in taken:
            return cand
    for n in range(1, 1000):
        suffix = "~%d" % n
        stem = base[:8 - len(suffix)]
        cand = (stem + suffix).ljust(8).encode("ascii") + ext.ljust(3).encode("ascii")
        if cand.decode("ascii").lower() not in taken:
            return cand
    return None


def build_lfn_entries(name, name11):
    """VFAT long-name entries for name, in on-disk order: the entry with the
    highest ordinal (and the 0x40 flag) comes first and holds the final
    fragment; ordinal 1 holds the first fragment and sits next to the 8.3
    entry. Every entry carries the checksum of the 8.3 field."""
    chk = lfn_checksum(name11)
    chunks = [name[i:i + 13] for i in range(0, len(name), 13)]
    n = len(chunks)
    entries = []
    for k in range(n, 0, -1):
        chars = chunks[k - 1]
        last = (k == n)        # highest ordinal: first on disk, carries 0x40
        if last and len(chars) < 13:
            chars = chars + "\x00" + "\uffff" * (13 - len(chars) - 1)
        else:
            chars = chars + " " * (13 - len(chars))
        raw = chars.encode("utf-16-le")
        ent = bytearray(32)
        ent[0] = k | (0x40 if last else 0)
        ent[1:11] = raw[0:10]
        ent[11] = 0x0F
        ent[13] = chk
        ent[14:26] = raw[10:22]
        ent[26:28] = b"\x00\x00"
        ent[28:32] = raw[22:26] if len(raw) >= 26 else raw[22:] + b"\x00" * (26 - len(raw))
        entries.append(bytes(ent))
    return entries


# --- directory entries ------------------------------------------------------

def short_entry(name11, attr, first_cluster, size, ftime, fdate):
    ent = bytearray(32)
    ent[0:11] = name11
    ent[11] = attr
    struct.pack_into("<H", ent, 20, (first_cluster >> 16) & 0xFFFF)
    struct.pack_into("<H", ent, 22, ftime)
    struct.pack_into("<H", ent, 24, fdate)
    struct.pack_into("<H", ent, 26, first_cluster & 0xFFFF)
    struct.pack_into("<I", ent, 28, size)
    return bytes(ent)


# --- name tree --------------------------------------------------------------

class Node:
    def __init__(self, name):
        self.name = name
        self.is_dir = False
        self.is_root = False
        self.source = None     # file content source path, when a file
        self.children = {}     # component -> Node
        self.kids = []         # children sorted by name
        self.plan = []         # (child, lfn_entries, short11) for this folder
        self.first = 0         # first cluster of this folder's or file's data
        self.parent_first = 0  # first cluster of the parent folder
        self.size = 0          # file size in bytes


def validate_name(name):
    if not name or name.startswith("/") or "\\" in name:
        fail("bad NAME: %r" % name)
    parts = name.split("/")
    for part in parts:
        if part in ("", ".", ".."):
            fail("bad NAME: %r" % name)
    if len(name) > 255:
        fail("NAME is too long: %r" % name)


def add_path(root, name, source):
    parts = name.split("/")
    node = root
    for part in parts[:-1]:
        child = node.children.get(part)
        if child is None:
            child = Node(part)
            child.is_dir = True
            node.children[part] = child
        elif not child.is_dir:
            fail("NAME %r conflicts with a file of the same name" % name)
        node = child
    leaf = parts[-1]
    if leaf in node.children:
        fail("duplicate NAME: %s" % name)
    child = Node(leaf)
    child.source = source
    node.children[leaf] = child


def build_tree(pairs):
    root = Node("")
    root.is_dir = True
    root.is_root = True
    for name, source in pairs:
        add_path(root, name, source)
    return root


def finalize(node):
    node.kids = [node.children[k] for k in sorted(node.children)]
    for child in node.kids:
        if child.is_dir:
            finalize(child)


def check_folds(node):
    seen = {}
    for child in node.kids:
        fold = child.name.casefold()
        if fold in seen:
            fail("NAMEs %r and %r collide; FAT names are case-insensitive"
                 % (seen[fold], child.name))
        seen[fold] = child.name
    for child in node.kids:
        if child.is_dir:
            check_folds(child)


def plan(node):
    """Assign 8.3 short names and LFN entries to node's children. The short
    name and the LFN entries depend only on the names, so this runs before
    any cluster is assigned."""
    node.plan = []
    taken = set()
    for child in node.kids:
        short11 = plain_83(child.name)
        lfn = []
        if short11 is None or short11.decode("ascii").lower() in taken:
            short11 = make_short_name(child.name, taken)
            if short11 is None:
                fail("cannot build a unique 8.3 short name for %s" % child.name)
            lfn = build_lfn_entries(child.name, short11)
        taken.add(short11.decode("ascii").lower())
        node.plan.append((child, lfn, short11))
        if child.is_dir:
            plan(child)


def dir_entry_count(node, spc):
    """Number of clusters a folder needs for its directory entries."""
    n = 1 if node.is_root else 2               # root: label only, no dots
    for _, lfn, _ in node.plan:
        n += 1 + len(lfn)                      # short entry plus LFN entries
    return (n * 32 + spc * SECTOR - 1) // (spc * SECTOR)


def dir_data(node, ftime, fdate):
    """The directory's on-disk bytes. The root holds only the volume label:
    the FAT32 specification gives it no "." and ".." entries. Sub-folders
    start with "." (own cluster) and ".." (parent cluster, 0 when the parent
    is the root), then each child's LFN and 8.3 entries. Unused tail bytes
    stay zero (the fresh image is zeroed)."""
    ents = []
    if node.is_root:
        ents.append(short_entry((VOL_LABEL + " " * 11)[:11].encode("ascii"),
                                0x08, 0, 0, ftime, fdate))
    else:
        ents.append(short_entry(DOT, 0x10, node.first, 0, ftime, fdate))
        ents.append(short_entry(DOTDOT, 0x10, node.parent_first, 0, ftime, fdate))
    for child, lfn, short11 in node.plan:
        ents.extend(lfn)
        attr = 0x10 if child.is_dir else 0x20
        size = 0 if child.is_dir else child.size
        ents.append(short_entry(short11, attr, child.first, size, ftime, fdate))
    return b"".join(ents)


# --- image building ---------------------------------------------------------

def build_image(out_path, size_mib, pairs):
    total_sectors = size_mib * 2048
    if total_sectors < PART_START + 64:
        fail("image too small for a GPT disk with a FAT32 partition")
    part_last = total_sectors - 34             # leave room for the backup GPT
    part_sectors = part_last - PART_START + 1

    spc = choose_spc(part_sectors)
    fat_size, clusters = fat_geometry(part_sectors, spc)
    if clusters < MIN_CLUSTERS:
        fail("image too small for a valid FAT32 volume")

    # Deterministic GUIDs derived from the image contents.
    disk_payload = struct.pack("<QQQ", total_sectors, PART_START, part_last)
    for name, source in sorted(pairs):
        disk_payload += name.encode("utf-8") + b"\x00"
        with open(source, "rb") as fh:
            while True:
                block = fh.read(1 << 20)
                if not block:
                    break
                disk_payload += block
    disk_guid = uuid_from_hash(b"bramble-stick-disk", disk_payload)
    part_payload = (disk_guid + VOL_LABEL.encode("utf-16-le")
                    + struct.pack("<QQ", PART_START, part_last))
    part_guid = uuid_from_hash(b"bramble-stick-part", part_payload)

    ftime, fdate = dos_timestamp(epoch_from_env())

    # Read every source now, so a refusal happens before anything is written.
    contents = {}
    for name, source in pairs:
        if not os.path.isfile(source):
            fail("source file not found: %s" % source)
        with open(source, "rb") as fh:
            contents[name] = fh.read()

    root = build_tree(pairs)
    bramble = root.children.get("bramble")
    if bramble is not None and not bramble.is_dir:
        fail("NAME bramble is a file, not the Bramble saved folder")
    if bramble is None:
        bramble = Node("bramble")
        bramble.is_dir = True
        root.children["bramble"] = bramble
    finalize(root)
    check_folds(root)
    plan(root)

    # Bump allocator over contiguous clusters; cluster 2 is the root folder.
    nxt = [ROOT_CLUSTER + 1]
    used = [0]
    fat = bytearray((clusters + 2) * 4)
    struct.pack_into("<I", fat, 0, 0x0FFFFFF8)
    struct.pack_into("<I", fat, 4, 0x0FFFFFF8)

    def alloc(n):
        if nxt[0] + n - 1 > clusters + 1:
            fail("files do not fit on the image")
        first = nxt[0]
        nxt[0] += n
        used[0] += n
        return first

    def set_chain(first, count):
        for i in range(count):
            c = first + i
            struct.pack_into("<I", fat, c * 4,
                             (c + 1) if i + 1 < count else 0x0FFFFFF8)

    root_need = dir_entry_count(root, spc)
    root.first = ROOT_CLUSTER
    set_chain(ROOT_CLUSTER, root_need)
    nxt[0] = ROOT_CLUSTER + root_need
    used[0] += root_need

    def place_dirs(node):
        for child in node.kids:
            if child.is_dir:
                need = dir_entry_count(child, spc)
                child.first = alloc(need)
                # A folder whose parent is the root folder gets a ".." entry
                # with start cluster 0 (the FAT convention fsck_msdos
                # requires); nested folders point at their parent's cluster.
                child.parent_first = 0 if node.is_root else node.first
                set_chain(child.first, need)
                place_dirs(child)
    place_dirs(root)

    for name in sorted(contents):
        node = root
        for part in name.split("/"):
            node = node.children[part]
        data = contents[name]
        node.size = len(data)
        if data:
            need = (len(data) + spc * SECTOR - 1) // (spc * SECTOR)
            node.first = alloc(need)
            set_chain(node.first, need)

    free_count = clusters - used[0]
    next_free = nxt[0] if nxt[0] <= clusters + 1 else 0xFFFFFFFF

    parent = os.path.dirname(os.path.abspath(out_path))
    os.makedirs(parent, exist_ok=True)
    with open(out_path, "wb") as out:
        def write_at(lba, data):
            out.seek(lba * SECTOR)
            out.write(data)

        def write_chain(first, data):
            chunk = spc * SECTOR
            base = PART_START + RESERVED_SECTORS + FAT_COUNT * fat_size
            for i in range(0, len(data), chunk):
                lba = base + (first - 2 + i // chunk) * spc
                out.seek(lba * SECTOR)
                out.write(data[i:i + chunk])

        # GPT: protective MBR, primary header and entries, backup at the end.
        entries_blob = bytearray(PARTITION_ENTRIES * ENTRY_SIZE)
        entries_blob[0:ENTRY_SIZE] = partition_entry(part_guid, PART_START, part_last)
        entry_crc = zlib.crc32(bytes(entries_blob)) & 0xFFFFFFFF
        first_usable = 2 + (PARTITION_ENTRIES * ENTRY_SIZE + SECTOR - 1) // SECTOR
        write_at(0, protective_mbr(total_sectors))
        write_at(1, gpt_header(1, total_sectors - 1, first_usable,
                               total_sectors - 34, 2, disk_guid, entry_crc))
        write_at(2, bytes(entries_blob))
        write_at(total_sectors - 33, bytes(entries_blob))
        write_at(total_sectors - 1, gpt_header(total_sectors - 1, 1,
                                               first_usable, total_sectors - 34,
                                               total_sectors - 33,
                                               disk_guid, entry_crc))

        # FAT32 boot sector and its backup at sector 6.
        boot = bytearray(SECTOR)
        boot[0:3] = b"\xEB\x58\x90"
        boot[3:11] = b"MSDOS5.0"
        struct.pack_into("<H", boot, 11, SECTOR)
        boot[13] = spc
        struct.pack_into("<H", boot, 14, RESERVED_SECTORS)
        boot[16] = FAT_COUNT
        boot[21] = 0xF8
        struct.pack_into("<I", boot, 28, PART_START)   # hidden sectors
        struct.pack_into("<I", boot, 32, part_sectors)
        struct.pack_into("<I", boot, 36, fat_size)
        struct.pack_into("<I", boot, 44, ROOT_CLUSTER)
        struct.pack_into("<H", boot, 48, 1)            # FSInfo sector
        struct.pack_into("<H", boot, 50, 6)            # backup boot sector
        boot[66] = 0x29                                # extended signature
        struct.pack_into("<I", boot, 67, 0)            # volume ID
        boot[71:82] = (VOL_LABEL + " " * 11)[:11].encode("ascii")
        boot[82:90] = b"FAT32   "
        boot[510:512] = b"\x55\xAA"
        write_at(PART_START, bytes(boot))
        write_at(PART_START + 6, bytes(boot))

        # FSInfo: free count and next-free hint at the specification offsets.
        info = bytearray(SECTOR)
        struct.pack_into("<I", info, 0, 0x41615252)
        struct.pack_into("<I", info, 484, 0x61417272)
        struct.pack_into("<I", info, 488, free_count)
        struct.pack_into("<I", info, 492, next_free)
        struct.pack_into("<H", info, 510, 0xAA55)
        write_at(PART_START + 1, bytes(info))

        # Both FATs, identical.
        fat_bytes = fat + b"\x00" * (fat_size * SECTOR - len(fat))
        for copy in range(FAT_COUNT):
            write_at(PART_START + RESERVED_SECTORS + copy * fat_size, fat_bytes)

        # Root folder, sub-folder data, then file data.
        write_chain(root.first, dir_data(root, ftime, fdate))

        def write_subdirs(node):
            for child in node.kids:
                if child.is_dir:
                    write_chain(child.first, dir_data(child, ftime, fdate))
                    write_subdirs(child)
        write_subdirs(root)

        for name in sorted(contents):
            node = root
            for part in name.split("/"):
                node = node.children[part]
            if contents[name]:
                write_chain(node.first, contents[name])


def main():
    args = sys.argv[1:]
    if not args:
        fail("usage: mkstick.py OUT.img [--size-mib N] NAME=SOURCE [NAME=SOURCE ...]")
    out_path = args[0]
    size_mib = 512
    pairs = []
    i = 1
    while i < len(args):
        if args[i] == "--size-mib":
            if i + 1 >= len(args):
                fail("--size-mib needs a value")
            try:
                size_mib = int(args[i + 1])
            except ValueError:
                fail("--size-mib must be an integer")
            if size_mib < 1:
                fail("--size-mib must be at least 1")
            i += 2
            continue
        name, sep, source = args[i].partition("=")
        if not sep:
            fail("expected NAME=SOURCE, got %r" % args[i])
        validate_name(name)
        pairs.append((name, source))
        i += 1
    if not pairs:
        fail("no NAME=SOURCE pairs given")
    try:
        build_image(out_path, size_mib, pairs)
    except OSError as exc:
        fail("cannot write %s: %s" % (out_path, exc))
    print("wrote %s (%d MiB)" % (out_path, size_mib))


if __name__ == "__main__":
    main()