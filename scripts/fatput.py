#!/usr/bin/env python3
"""Copy a file into the root folder of a FAT32 volume inside a raw disk image.

Usage: python3 fatput.py IMAGE START_SECTOR SOURCE NAME

Standard library only. Never touches anything except IMAGE and SOURCE.
"""
import os
import struct
import sys
import time

EOF_MARK = 0x0FFFFFF8  # anything >= this value ends a chain too


def fail(why):
    print(why)
    sys.exit(1)


class Fat32:
    def __init__(self, fh, start_sector):
        self.fh = fh
        self.start = start_sector
        self.sector = 512
        fh.seek(start_sector * 512)
        boot = fh.read(512)
        if boot[510:512] != b"\x55\xaa":
            fail("boot sector has no 0x55AA signature")
        if boot[82:87] != b"FAT32":
            fail("not a FAT32 volume")
        if boot[11] | (boot[12] << 8) != 512:
            fail("sector size is not 512")
        self.spc = boot[13]
        if self.spc == 0:
            fail("bad sectors-per-cluster")
        self.reserved = struct.unpack_from("<H", boot, 14)[0]
        self.nfats = boot[16]
        self.root_cluster = struct.unpack_from("<I", boot, 44)[0]
        self.fat_size = struct.unpack_from("<I", boot, 36)[0]
        self.total32 = struct.unpack_from("<I", boot, 32)[0]
        self.fsinfo_sector = struct.unpack_from("<H", boot, 48)[0]
        if self.reserved == 0 or self.nfats == 0 or self.fat_size == 0:
            fail("bad BPB")
        if self.total32 == 0:
            fail("BPB has no total sector count")
        data_sectors = self.total32 - self.reserved - self.nfats * self.fat_size
        if data_sectors <= 0:
            fail("bad BPB")
        self.cluster_count = data_sectors // self.spc
        if self.cluster_count < 65525:
            fail("bad BPB")
        self.first_data_sector = self.reserved + self.nfats * self.fat_size
        # Read every FAT copy into memory (they are identical).
        fat_len = self.fat_size * 512
        fh.seek((self.start + self.reserved) * 512)
        self.fat = bytearray(fh.read(fat_len * self.nfats))
        self.fat_len = fat_len

    # --- sector helpers ---------------------------------------------------
    def read_sector(self, lba):
        self.fh.seek((self.start + lba) * 512)
        return self.fh.read(512)

    def write_sector(self, lba, data):
        self.fh.seek((self.start + lba) * 512)
        self.fh.write(data)

    def cluster_lba(self, cluster):
        return self.first_data_sector + (cluster - 2) * self.spc

    def read_cluster(self, cluster):
        self.fh.seek((self.start + self.cluster_lba(cluster)) * 512)
        return self.fh.read(self.spc * 512)

    def write_cluster(self, cluster, data):
        self.write_sector(self.cluster_lba(cluster), data)

    # --- FAT helpers ------------------------------------------------------
    def get(self, cluster):
        val = struct.unpack_from("<I", self.fat, cluster * 4)[0]
        return val & 0x0FFFFFFF

    def set(self, cluster, value):
        # Keep the top 4 bits as they were, in every FAT copy.
        off = cluster * 4
        for copy in range(self.nfats):
            base = copy * self.fat_len + off
            old = struct.unpack_from("<I", self.fat, base)[0]
            new = (old & 0xF0000000) | (value & 0x0FFFFFFF)
            self.fat[base:base + 4] = struct.pack("<I", new)

    def flush_fats(self):
        for copy in range(self.nfats):
            self.write_sector(self.reserved + copy * self.fat_size,
                              self.fat[copy * self.fat_len:(copy + 1) * self.fat_len])

    def free_clusters(self):
        """Contiguous runs of free clusters: list of (first_cluster, length)."""
        runs = []
        start = None
        for c in range(2, self.cluster_count + 2):
            if self.get(c) == 0:
                if start is None:
                    start = c
            else:
                if start is not None:
                    runs.append((start, c - start))
                    start = None
        if start is not None:
            runs.append((start, self.cluster_count + 2 - start))
        return runs

    # --- cluster chains ---------------------------------------------------
    def chain(self, first):
        clusters = []
        seen = set()
        c = first
        while 2 <= c <= self.cluster_count + 1 and c not in seen:
            seen.add(c)
            clusters.append(c)
            nxt = self.get(c)
            if nxt >= self.cluster_count + 2 or nxt >= EOF_MARK:
                break
            c = nxt
        return clusters

    # --- directory --------------------------------------------------------
    def dir_entries(self, clusters):
        ents = []
        for c in clusters:
            data = self.read_cluster(c)
            for i in range(0, len(data), 32):
                ents.append((c, i, data[i:i + 32]))
        return ents

    def scan_root(self):
        """Return (root_chain, names) where names is a set of lower-case names."""
        root = self.chain(self.root_cluster)
        names = set()
        lfn_parts = {}
        for c, off, ent in self.dir_entries(root):
            attr = ent[11]
            if ent[0] == 0xE5:  # deleted entry (or filler), never live LFN
                lfn_parts = {}
                continue
            if attr == 0x0F:  # long name fragment
                ordinal = ent[0] & 0x3F
                lfn_parts[ordinal] = ent[1:11] + ent[14:26] + ent[28:32]
                continue
            if attr & 0x08:  # volume label
                lfn_parts = {}
                continue
            if ent[0] == 0x00:
                lfn_parts = {}
                continue
            if lfn_parts:
                raw = b"".join(lfn_parts[k] for k in sorted(lfn_parts))
                text = raw.decode("utf-16-le", "ignore").split("\x00")[0]
                if text:
                    names.add(text.lower())
                lfn_parts = {}
            short = ent[0:11].decode("ascii", "ignore").strip().replace(" ", "")
            if short:
                names.add(short.lower())
        return root, names


def find(fat, name):
    run = []
    for c, off, ent in fat.dir_entries(fat.chain(fat.root_cluster)):
        if ent[0] in (0x00, 0xE5) or (ent[11] & 0x08 and ent[11] != 0x0F):
            run = []
            continue
        run.append((c, off, ent))
        if ent[11] == 0x0F:
            continue
        parts = {e[0] & 0x3F: e[1:11] + e[14:26] + e[28:32] for _, _, e in run[:-1]}
        text = b"".join(parts[k] for k in sorted(parts)).decode("utf-16-le", "ignore").split("\x00")[0]
        if text.lower() == name.lower():
            first = struct.unpack_from("<H", ent, 20)[0] << 16 | struct.unpack_from("<H", ent, 26)[0]
            return [(cc, oo) for cc, oo, _ in run], first, struct.unpack_from("<I", ent, 28)[0]
        run = []
    return None


def remove(image_path, start_sector, name):
    with open(image_path, "r+b") as fh:
        fat = Fat32(fh, start_sector)
        found = find(fat, name)
        if not found:
            return False
        slots, first, _ = found
        for c in fat.chain(first) if first else []:
            fat.set(c, 0)
        fat.flush_fats()
        for c, off in slots:
            data = bytearray(fat.read_cluster(c))
            data[off] = 0xE5
            fat.write_cluster(c, bytes(data))
        info = bytearray(fat.read_sector(fat.fsinfo_sector))
        if struct.unpack_from("<I", info, 488)[0] != 0xFFFFFFFF:
            struct.pack_into("<I", info, 488, sum(1 for c in range(2, fat.cluster_count + 2) if fat.get(c) == 0))
            fat.write_sector(fat.fsinfo_sector, bytes(info))
    return True


def same(image_path, start_sector, name, source_path):
    size = os.path.getsize(source_path)
    with open(image_path, "rb") as fh, open(source_path, "rb") as src:
        fat = Fat32(fh, start_sector)
        found = find(fat, name)
        if not found or found[2] != size:
            return False
        left = size
        for c in fat.chain(found[1]) if found[1] else []:
            if left <= 0:
                break
            want = src.read(min(left, fat.spc * 512))
            if fat.read_cluster(c)[:len(want)] != want:
                return False
            left -= len(want)
        return left == 0


def lfn_checksum(name11):
    s = 0
    for b in name11:
        s = (((s & 1) << 7) + (s >> 1) + b) & 0xFF
    return s


def make_short_name(name, taken):
    """Return the 11-byte 8.3 name field (8 name + 3 ext, no dot) or None."""
    base, _, ext = name.partition(".")
    keep = lambda ch: ch.isalnum() or ch in "!#$%&'()^-@`{}~_"
    base = "".join(ch for ch in base.upper() if keep(ch))
    ext = "".join(ch for ch in ext.upper() if keep(ch))[:3]
    if not base:
        base = "FILE"
    if not ext:
        ext = "BIN"
    for n in range(1, 1000):
        suffix = "~%d" % n
        stem = base[:8 - len(suffix)]
        name8 = (stem + suffix).ljust(8).encode("ascii")
        short11 = name8 + ext.ljust(3).encode("ascii")
        key = short11.decode("ascii").lower()
        if key not in taken and key.rstrip().lower() not in taken:
            return short11
    return None


def build_lfn_entries(name, name11):
    chk = lfn_checksum(name11)
    chunks = []
    for i in range(0, len(name), 13):
        chunks.append(name[i:i + 13])
    n = len(chunks)
    entries = []
    for idx in range(n):  # on-disk order: highest ordinal first, first 13 chars last
        ordinal = n - idx
        chars = chunks[n - 1 - idx]
        last = (idx == 0)  # the final name fragment sits first on disk
        if last and len(chars) < 13:
            chars = chars + "\x00" + "\uffff" * (13 - len(chars) - 1)
        else:
            chars = chars + " " * (13 - len(chars))
        raw = chars.encode("utf-16-le")
        ent = bytearray(32)
        ent[0] = ordinal | (0x40 if idx == 0 else 0)
        ent[1:11] = raw[0:10]
        ent[11] = 0x0F
        ent[13] = chk
        ent[14:26] = raw[10:22]
        ent[26:28] = b"\x00\x00"
        ent[28:32] = raw[22:26] if len(raw) >= 26 else raw[22:] + b"\x00" * (26 - len(raw))
        entries.append(bytes(ent))
    return entries


def main():
    if len(sys.argv) != 5:
        fail("usage: fatput.py IMAGE START_SECTOR SOURCE NAME")
    image_path, start_arg, source_path, name = sys.argv[1:5]
    try:
        start_sector = int(start_arg)
    except ValueError:
        fail("START_SECTOR must be an integer")
    if not os.path.isfile(image_path):
        fail("image not found: %s" % image_path)
    if not os.path.isfile(source_path):
        fail("source file not found: %s" % source_path)
    if not name or "/" in name or "\\" in name:
        fail("bad NAME: %r" % name)
    if len(name) > 255:
        fail("NAME is too long")

    with open(source_path, "rb") as sf:
        data = sf.read()
    size = len(data)

    with open(image_path, "r+b") as fh:
        fat = Fat32(fh, start_sector)

        # Root folder and name collision check.
        root_chain, existing = fat.scan_root()
        if name.lower() in existing:
            fail("NAME already exists in the root folder: %s" % name)

        need = (size + fat.spc * 512 - 1) // (fat.spc * 512)

        # Allocate: prefer one contiguous run, otherwise any free clusters.
        runs = fat.free_clusters()
        total_free = sum(length for _, length in runs)
        if total_free < need:
            fail("not enough free space for %d bytes" % size)
        alloc = []
        for first, length in runs:
            if length >= need:
                alloc = list(range(first, first + need))
                break
        if not alloc:
            for first, length in runs:
                for c in range(first, first + length):
                    alloc.append(c)
                    if len(alloc) == need:
                        break
                if len(alloc) == need:
                    break

        short11 = make_short_name(name, existing)
        if short11 is None:
            fail("cannot build a unique 8.3 short name for %s" % name)

        # Find room in the root folder for the LFN + 8.3 entries.
        lfn = build_lfn_entries(name, short11)
        nslot = len(lfn) + 1
        root_clusters = root_chain[:]
        pos = None  # (cluster, slot_index_in_chain)
        for ci, c in enumerate(root_clusters):
            d = fat.read_cluster(c)
            for off in range(0, len(d), 32):
                ent = d[off:off + 32]
                attr = ent[11]
                if ent[0] not in (0x00, 0xE5) or attr == 0x08:
                    continue
                # Need nslot consecutive empty slots, not split by live data.
                ok = True
                for k in range(nslot):
                    o2 = off + k * 32
                    if o2 >= len(d):
                        ok = False
                        break
                    if d[o2 + 11] not in (0x00, 0x0F) or (d[o2] != 0x00 and d[o2] != 0xE5):
                        ok = False
                        break
                if ok:
                    pos = (ci, off)
                    break
            if pos:
                break
        if pos is None:
            # Extend the root folder with a fresh zeroed cluster.
            last = root_clusters[-1]
            for first, length in runs:
                placed = False
                for cand in range(first, first + length):
                    if cand in alloc:
                        continue
                    fat.set(last, cand)
                    fat.set(cand, 0x0FFFFFFF)  # end of the root chain
                    fat.write_cluster(cand, bytes(fat.spc * 512))
                    root_clusters.append(cand)
                    pos = (len(root_clusters) - 1, 0)
                    placed = True
                    break
                if placed:
                    break
        if pos is None:
            fail("cannot extend the root folder")

        # Write data into the allocated clusters.
        for i, c in enumerate(alloc):
            chunk = data[i * fat.spc * 512:(i + 1) * fat.spc * 512]
            fat.write_cluster(c, chunk)

        # Cluster chain in every FAT copy.
        first_cluster = alloc[0]
        for i, c in enumerate(alloc):
            fat.set(c, alloc[i + 1] if i + 1 < len(alloc) else 0x0FFFFFFF)
        fat.flush_fats()

        # Directory entries.
        ci, off = pos
        c = root_clusters[ci]
        d = bytearray(fat.read_cluster(c))
        for k, ent in enumerate(lfn):
            o = off + k * 32
            d[o:o + 32] = ent
        # 8.3 entry.
        tm = time.localtime()
        fdate = ((tm.tm_year - 1980) << 9) | (tm.tm_mon << 5) | tm.tm_mday
        ftime = (tm.tm_hour << 11) | (tm.tm_min << 5) | (tm.tm_sec // 2)
        o = off + len(lfn) * 32
        ent = bytearray(32)
        ent[0:11] = short11
        ent[11] = 0x20  # archive
        struct.pack_into("<H", ent, 22, ftime)
        struct.pack_into("<H", ent, 24, fdate)
        struct.pack_into("<H", ent, 20, (first_cluster >> 16) & 0xFFFF)
        struct.pack_into("<H", ent, 26, first_cluster & 0xFFFF)
        struct.pack_into("<I", ent, 28, size)
        d[o:o + 32] = ent
        fat.write_cluster(c, bytes(d))

        # fsck_msdos treats a 0x00 slot as end-of-directory and complains
        # about entries after it.  Mark unused slots in every root cluster
        # except the last as deleted (0xE5) so the directory only ends at
        # the last cluster.
        for rc in root_clusters[:-1]:
            dd = bytearray(fat.read_cluster(rc))
            dirty = False
            for off2 in range(0, len(dd), 32):
                if dd[off2] == 0x00:
                    dd[off2] = 0xE5
                    dd[off2 + 11] = 0x0F
                    dirty = True
            if dirty:
                fat.write_cluster(rc, bytes(dd))

        # FSInfo update if signatures are valid.
        info = bytearray(fat.read_sector(fat.fsinfo_sector))
        if (struct.unpack_from("<I", info, 0)[0] == 0x41615252
                and struct.unpack_from("<I", info, 484)[0] == 0x61417272
                and struct.unpack_from("<I", info, 508)[0] == 0xAA550000):
            new_free = total_free - len(alloc) - (len(root_clusters) - len(root_chain))
            hint = 0
            for cc in range(2, fat.cluster_count + 2):
                if fat.get(cc) == 0:
                    hint = cc
                    break
            struct.pack_into("<I", info, 48, new_free)
            struct.pack_into("<I", info, 52, hint)
            # macOS newfs_msdos/fsck_msdos keep the same values at 488/492.
            struct.pack_into("<I", info, 488, new_free)
            struct.pack_into("<I", info, 492, hint)
            fat.write_sector(fat.fsinfo_sector, info)


if __name__ == "__main__":
    main()
