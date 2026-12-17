//! The bytes an install writes: one GPT disk holding one FAT32 EFI system
//! partition, generated from the specifications rather than formatted by an
//! existing driver.
//!
//! This module is pure - `alloc` and nothing else - so it builds and runs in
//! the host test crate (`tools/installer-host`) as well as in the kernel, and
//! the install state machine can generate a sector's bytes as one bounded step
//! of its work. It takes a disk size, a list of files with their sizes and two
//! GUIDs, and answers "which bytes belong at which LBA".
//!
//! The on-disk rules come from the public specifications:
//!
//! * UEFI 2.10 §5.3.2 for the GPT header (HeaderSize 92; the header CRC32 is
//!   taken over HeaderSize bytes with the CRC field itself zeroed) and §5.3.3
//!   for the entries.
//! * The FAT specification for the boot sector, FSInfo and the cluster chains,
//!   at the field positions `scripts/mkstick.py` uses - including its position
//!   for the extended boot record fields, which the kernel's own FAT driver
//!   reads (`src/fs/fat.rs`, `label_text`), so a volume an install writes has
//!   the same shape as the volume the stick carries.
//! * The 8.3 and long-name rules the same driver implements when it reads a
//!   directory, so the names an install writes are the names it finds again.
//!
//! A fresh volume needs no allocator, only a fixed plan, and the plan is
//! contiguous:
//!
//!     sector 0             protective MBR, one 0xEE entry over LBA 1..end
//!     sector 1             primary GPT header
//!     sectors 2..33        primary entry array, 128 entries of 128 bytes
//!     PART_LBA (2048)      partition 1: FAT32 boot sector
//!     +1                   FSInfo
//!     +6, +7               backup boot sector, backup FSInfo
//!     +32                  FAT copy 1, then FAT copy 2
//!     data                 clusters, from cluster 2
//!     end-33..end-2        backup entry array
//!     end-1                backup GPT header

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

/// The logical block size the layout is written for. Every disk the Wyse can
/// install to reports 512 (AHCI, eMMC and USB mass storage all do); a disk
/// with another block size is refused rather than written with a layout
/// firmware may not read.
pub const SECTOR: usize = 512;
/// First LBA of the partition: 1 MiB into the disk, the usual alignment.
pub const PART_LBA: u64 = 2048;
/// Sectors the GPT needs at each end: the entry array and its header, plus the
/// protective MBR at the front.
pub const TABLE_SECTORS: u64 = 33;
/// Partition entries: UEFI allows 16 MiB of array; 128 entries of 128 bytes is
/// the norm and the most firmware is likely to read.
pub const ENTRIES: u64 = 128;
pub const ENTRY_SIZE: u64 = 128;
pub const ENTRY_SECTORS: u64 = ENTRIES * ENTRY_SIZE / SECTOR as u64;
/// Reserved sectors at the front of the FAT32 volume.
pub const RESERVED: u64 = 32;
pub const FATS: u64 = 2;
pub const ROOT_CLUSTER: u64 = 2;
/// FAT32 begins at 65 525 clusters; below that the same boot sector means
/// FAT16, so a volume that small is not FAT32 and is refused.
pub const MIN_CLUSTERS: u64 = 65_525;
/// End of cluster chain, as the kernel's FAT driver writes it.
pub const EOC: u32 = 0x0FFF_FFF8;
/// Cluster 0 carries the media descriptor.
pub const FAT0: u32 = 0x0FFF_FFF8;
pub const VOL_LABEL: &str = "BRAMBLE";
/// The volume label as its eleven 8.3 bytes: upper case, space-padded. The boot
/// sector, the GPT entry and the root's label entry all carry this.
pub fn label_field(label: &str) -> [u8; 11] {
    let mut out = [b' '; 11];
    for (i, b) in label.to_ascii_uppercase().bytes().take(11).enumerate() {
        out[i] = b;
    }
    out
}
/// A name as a volume label carries it, or `None` when it cannot: one to eleven
/// letters, digits, dashes or underscores, in upper case.
pub fn volume_name(name: &str) -> Option<String> {
    let label = name.trim().to_uppercase();
    ((1..=11).contains(&label.len()) && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')).then_some(label)
}
/// Bytes a fresh install leaves free, so the first saves have room.
pub const SPARE_BYTES: u64 = 128 << 20;

/// Sectors in one request, and so the size of one copied chunk: a megabyte, so
/// no stage of an install needs a request the drivers would have to split.
pub const CHUNK_SECTORS: u64 = 2048;
/// Sectors in one request of the erase and of the FAT. Those bytes are made and
/// summed in a single pass of the run loop, so a request is kept to 128 KiB: a
/// megabyte of FAT at a time would hold the desktop's core for milliseconds.
pub const META_SECTORS: u64 = 256;
/// The partition type an installed volume carries: the EFI system partition
/// (UEFI 2.10 table 5.7), the same as on the stick.
pub const EFI_TYPE_GUID: [u8; 16] = crate::fs::part::EFI;
/// The type an erase writes: the basic data partition, the same GUID
/// `fs::part` sniffs as a data volume, so a freshly erased disk is found again
/// and mounted as the file system it now holds.
pub const BASIC_TYPE_GUID: [u8; 16] = crate::fs::part::BASIC;
/// FAT32's data-area sector count is 32-bit, so a volume this big or bigger
/// cannot be FAT32 and an erase (FAT32 only) refuses it.
pub const FAT32_MAX_SECTORS: u64 = 0x1_0000_0000;

/// A file to install: its path on the boot volume and its size. The size is
/// needed before anything is written, because the directory entries and the
/// cluster plan are fixed at that point.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Content<'a> {
    /// Path with `/` separators, as on the stick. Only one folder deep.
    pub path: &'a str,
    pub size: u64,
}

/// One generated unit of bytes. `Dir` carries whether the folder's file
/// entries are included: `EFI/BOOT` is written twice, once naming only itself
/// and its parent, and once - after the loader's clusters are written and
/// checked - with the entry that names `BOOTX64.EFI`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum What {
    /// A run of zeroed sectors: the erase.
    Zero,
    Mbr,
    PrimaryHeader,
    PrimaryArray,
    BackupArray,
    BackupHeader,
    BootSector,
    FsInfo,
    /// One sector of a FAT copy; `fat_jobs` numbers them across both copies.
    Fat(u64),
    Dir { item: usize, files: bool },
}

/// A unit to write: where, what, how many sectors.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Job {
    pub lba: u64,
    pub what: What,
    pub sectors: u64,
}

/// The whole plan: the geometry, the GUIDs and the timestamps to write, and
/// every folder and file of the volume with the clusters it was given.
pub struct Volume {
    /// Sectors on the disk, which the volume's partition fills.
    pub blocks: u64,
    /// First sector of the partition, and the last.
    pub part_lba: u64,
    pub part_last: u64,
    /// Sectors per cluster.
    pub spc: u64,
    /// Sectors in one copy of the FAT.
    pub fat_sectors: u64,
    /// Clusters the volume has, counting from 2.
    pub clusters: u64,
    pub disk_guid: [u8; 16],
    pub part_guid: [u8; 16],
    pub ftime: u16,
    pub fdate: u16,
    /// The folders and files, in directory order: the four folders first, the
    /// payload after them. An erase carries the root folder only.
    pub items: Vec<Item>,
    /// The volume label: "BRAMBLE" for an install, the caller's name for an erase.
    pub label: String,
    /// The GPT entry's type: the EFI system partition for an install, the basic
    /// data partition for an erase.
    pub type_guid: [u8; 16],
    /// True for an erase: one empty data volume, no boot system.
    pub erase: bool,
}

/// A folder or file of the volume, with the clusters it was given.
#[derive(Clone)]
pub struct Item {
    /// The long name as the caller wrote it.
    pub name: String,
    pub parent: usize,
    pub dir: bool,
    pub size: u64,
    /// First cluster; 0 for an empty file, which owns no cluster.
    pub first: u64,
    pub clusters: u64,
    /// Bytes of directory data this folder holds, or of file data.
    pub bytes: u64,
    pub short: [u8; 11],
    pub lfn: Vec<u8>,
}

const CRC64_POLY: u64 = 0x42F0_E1EB_A9EA_3693; // ECMA-182, most significant bit first

const fn reverse64(v: u64) -> u64 {
    let mut out = 0u64;
    let mut i = 0;
    while i < 64 {
        out = out << 1 | (v >> i) & 1;
        i += 1;
    }
    out
}

/// CRC-64 with the ECMA-182 polynomial, reflected: init all ones, final
/// complement. The table is built here so the polynomial stays visible in one
/// line instead of hidden in 256 constants.
const fn crc64_table() -> [u64; 256] {
    let poly = reverse64(CRC64_POLY);
    let mut t = [0u64; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u64;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ poly } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}

static CRC64: [u64; 256] = crc64_table();

const fn crc32_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}

/// GPT's checksum. The kernel has one behind a block device in `fs::part` and
/// another in `src/gpt.rs`; this module keeps its own copy, as `src/gpt.rs`
/// does, so it stays free of anything but `alloc`.
static CRC32: [u32; 256] = crc32_table();

pub fn crc32(b: &[u8]) -> u32 {
    !b.iter().fold(!0u32, |c, &x| CRC32[((c ^ x as u32) & 0xFF) as usize] ^ (c >> 8))
}

/// The running CRC of part of the install. A plain `u64`, so a chunk can be
/// hashed across as many passes of the install's state machine as its
/// per-pass budget allows.
#[derive(Clone, Copy)]
pub struct Crc(u64);

impl Crc {
    pub const fn new() -> Self {
        Crc(!0)
    }

    pub fn update(&mut self, data: &[u8]) {
        let mut c = self.0;
        for &b in data {
            c = CRC64[((c ^ b as u64) & 0xFF) as usize] ^ (c >> 8);
        }
        self.0 = c;
    }

    /// The value a finished run hashes to.
    pub const fn value(self) -> u64 {
        !self.0
    }
}

/// The header CRC of a GPT header: over HeaderSize bytes with the CRC field
/// zeroed (UEFI 2.10 §5.3.2). The write side and the read-back check share it.
pub fn header_crc(hdr: &[u8]) -> u32 {
    let mut buf = [0u8; SECTOR];
    buf[..hdr.len()].copy_from_slice(hdr);
    buf[16..20].fill(0);
    crc32(&buf[..92])
}

/// DOS time and date from a Unix epoch, clamped into what FAT can hold.
pub fn dos_time(epoch: u64) -> (u16, u16) {
    let epoch = epoch.clamp(315_532_800, 4_306_771_198); // 1980-01-01 .. 2107-12-31
    let days = (epoch / 86_400) as i64;
    let secs = (epoch % 86_400) as u32;
    let (y, m, d) = civil_from_days(days);
    let time = ((secs / 3600) as u16) << 11 | ((secs / 60 % 60) as u16) << 5 | (secs % 60 / 2) as u16;
    let date = (((y - 1980) as u16) << 9 | (m as u16) << 5 | d as u16) & 0xFFFF;
    (time, date)
}

/// Days since 1970-01-01 to (year, month, day), the civil-from-days algorithm.
fn civil_from_days(z0: i64) -> (i64, u32, u32) {
    let z = z0 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    if m <= 2 { (y + 1, m + 12, d) } else { (y, m, d) }
}

fn keep_name(c: u8) -> bool {
    matches!(c,
        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'(' | b')' | b'^'
        | b'-' | b'@' | b'`' | b'{' | b'}' | b'~' | b'_'
    )
}

fn halves(name: &str) -> (&str, &str) {
    match name.rsplit_once('.') {
        Some((b, e)) if !b.is_empty() => (b, e),
        _ => (name, ""),
    }
}

/// The 11-byte 8.3 field when the name is already a plain upper-case short
/// name, so no long-name entries are needed at all.
fn plain_83(name: &str) -> Option<[u8; 11]> {
    let (base, ext) = halves(name);
    if base.is_empty() || base.len() > 8 || ext.len() > 3 {
        return None;
    }
    if !base.bytes().all(keep_name) || !ext.bytes().all(keep_name) {
        return None;
    }
    if base != base.to_ascii_uppercase() || ext != ext.to_ascii_uppercase() {
        return None;
    }
    let mut out = [b' '; 11];
    out[..base.len()].copy_from_slice(base.as_bytes());
    out[8..8 + ext.len()].copy_from_slice(ext.as_bytes());
    Some(out)
}

/// A short name for `name` that is not in `taken`: the upper-case fold where
/// it fits and is free, else the fold with `~N`.
fn make_83(name: &str, taken: &mut Vec<[u8; 11]>) -> [u8; 11] {
    let (base, ext) = halves(name);
    let base: Vec<u8> = base.bytes().filter(|c| keep_name(*c)).map(|c| c.to_ascii_uppercase()).collect();
    let ext: Vec<u8> = ext.bytes().filter(|c| keep_name(*c)).map(|c| c.to_ascii_uppercase()).take(3).collect();
    let mut cand = [b' '; 11];
    let take = base.len().min(8);
    cand[..take].copy_from_slice(&base[..take]);
    cand[8..8 + ext.len()].copy_from_slice(&ext[..]);
    if take == 8 && !taken.contains(&cand) {
        taken.push(cand);
        return cand;
    }
    for n in 1..1000u32 {
        let tail = alloc::format!("~{n}");
        let room = 8usize.saturating_sub(tail.len());
        let mut cand = [b' '; 11];
        let take = base.len().min(room);
        cand[..take].copy_from_slice(&base[..take]);
        cand[take..take + tail.len()].copy_from_slice(tail.as_bytes());
        cand[8..8 + ext.len()].copy_from_slice(&ext[..]);
        if !taken.contains(&cand) {
            taken.push(cand);
            return cand;
        }
    }
    taken.push(cand);
    cand
}

fn lfn_checksum(name: &[u8; 11]) -> u8 {
    let mut s = 0u8;
    for &b in name {
        s = if s & 1 != 0 { (s >> 1) ^ 0x80 } else { s >> 1 }.wrapping_add(b);
    }
    s
}

/// The VFAT long-name entries for `name`, in on-disk order: the highest
/// ordinal first, which is the one carrying the 0x40 flag. Thirteen UTF-16
/// characters per entry.
pub fn build_lfn(name: &str, short: &[u8; 11]) -> Vec<u8> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let chunks: Vec<&[u16]> = units.chunks(13).collect();
    let chk = lfn_checksum(short);
    let mut out = Vec::new();
    for k in (0..chunks.len()).rev() {
        let part = chunks[k];
        let last = k + 1 == chunks.len();
        let mut buf = [b' ' as u16; 13];
        buf[..part.len()].copy_from_slice(part);
        if last && part.len() < 13 {
            buf[part.len()] = 0;
            for b in buf.iter_mut().skip(part.len() + 1) {
                *b = 0xFFFF;
            }
        }
        let raw: Vec<u8> = buf.iter().flat_map(|u| u.to_le_bytes()).collect();
        let mut ent = vec![0u8; 32];
        ent[0] = k as u8 + 1 + if last { 0x40 } else { 0 };
        ent[1..11].copy_from_slice(&raw[0..10]);
        ent[11] = 0x0F;
        ent[13] = chk;
        ent[14..26].copy_from_slice(&raw[10..22]);
        ent[28..32].copy_from_slice(&raw[22..26]);
        out.extend_from_slice(&ent);
    }
    out
}

const DOT: [u8; 11] = *b".          ";
const DOTDOT: [u8; 11] = *b"..         ";

fn entry_bytes(out: &mut [u8], name: &[u8; 11], attr: u8, first: u64, size: u32, ftime: u16, fdate: u16) {
    let e = &mut out[..32];
    e.fill(0);
    e[..11].copy_from_slice(name);
    e[11] = attr;
    e[20] = (first >> 16) as u8;
    e[21] = (first >> 24) as u8;
    e[22] = ftime as u8;
    e[23] = (ftime >> 8) as u8;
    e[24] = fdate as u8;
    e[25] = (fdate >> 8) as u8;
    e[26] = first as u8;
    e[27] = (first >> 8) as u8;
    e[28] = size as u8;
    e[29] = (size >> 8) as u8;
    e[30] = (size >> 16) as u8;
    e[31] = (size >> 24) as u8;
}

/// The four folders of the volume, and where the files go. The saved folder is
/// item 3 and the files start at item 4, in the order `Content` was given.
pub const DIR_ROOT: usize = 0;
pub const DIR_EFI: usize = 1;
pub const DIR_BOOT: usize = 2;
pub const DIR_SAVED: usize = 3;
pub const FIRST_FILE: usize = 4;

/// The volume's own folders, in the order they are pushed into the plan, which
/// is the order of the `DIR_*` constants: the root itself first, then `EFI`,
/// then `BOOT` inside it, then the saved folder. The root's parent is none, so
/// it is not its own child when the plan counts a folder's entries.
fn folders() -> [(&'static str, usize); 4] {
    [("", DIR_NONE), ("EFI", DIR_ROOT), ("BOOT", DIR_EFI), ("bramble", DIR_ROOT)]
}

/// No parent: the root of the volume.
pub const DIR_NONE: usize = usize::MAX;

/// Build the plan for a disk of `blocks` sectors holding `content`. `None`
/// when the disk is too small, is not FAT32, or the content will not fit.
pub fn build(blocks: u64, content: &[Content], disk_guid: [u8; 16], part_guid: [u8; 16], ftime: u16, fdate: u16) -> Option<Volume> {
    if blocks < PART_LBA + TABLE_SECTORS + 2 {
        return None;
    }
    let part_last = blocks - TABLE_SECTORS - 1;
    let part_sectors = part_last - PART_LBA + 1;
    let spc = choose_spc(part_sectors, content)?;
    let (fat_sectors, clusters) = resolve(part_sectors, spc)?;
    if clusters < MIN_CLUSTERS {
        return None;
    }
    let mut items: Vec<Item> = Vec::new();
    for (name, parent) in folders() {
        items.push(Item {
            name: name.to_string(),
            parent,
            dir: true,
            size: 0,
            first: 0,
            clusters: 0,
            bytes: 0,
            short: [b' '; 11],
            lfn: Vec::new(),
        });
    }
    for c in content {
        let parts: Vec<&str> = c.path.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return None;
        }
        // The folder the file goes in, from the path above its name. Anything
        // deeper than the folders this volume has is not this installer's
        // business, and a plan that cannot place a file is no plan.
        let parent = match parts.len() {
            1 => DIR_ROOT,
            2 if parts[0] == "EFI" => DIR_EFI,
            3 if parts[0] == "EFI" && parts[1] == "BOOT" => DIR_BOOT,
            2 if parts[0] == "bramble" => DIR_SAVED,
            _ => return None,
        };
        items.push(Item {
            name: parts[parts.len() - 1].to_string(),
            parent,
            dir: false,
            size: c.size,
            first: 0,
            clusters: 0,
            bytes: 0,
            short: [b' '; 11],
            lfn: Vec::new(),
        });
    }
    // Names and long names, per folder, with each folder's taken set kept
    // separate. The root's set starts with the volume label, which shares the
    // name field with a folder called `bramble`.
    for dir in 0..items.len() {
        let mut taken: Vec<[u8; 11]> = if dir == DIR_ROOT { alloc::vec![*b"BRAMBLE    "] } else { Vec::new() };
        for i in children_of(&items, dir) {
            let name = items[i].name.clone();
            let short = match plain_83(&name) {
                Some(s) if !taken.contains(&s) => {
                    taken.push(s);
                    s
                }
                _ => make_83(&name, &mut taken),
            };
            items[i].short = short;
            if plain_83(&name).is_none() || items[i].name.to_ascii_uppercase().as_bytes() != &items[i].short[..8] {
                items[i].lfn = build_lfn(&name, &short);
            }
        }
    }
    // Clusters: a folder needs room for its entries, a file for its bytes.
    let cluster = spc * SECTOR as u64;
    let mut next = ROOT_CLUSTER;
    let mut items: Vec<Item> = items;
    // The root folder: the label plus every entry below it.
    let mut entries = 1u64;
    for i in children_of(&items, DIR_ROOT) {
        entries += 1 + items[i].lfn.len() as u64 / 32;
    }
    items[DIR_ROOT].bytes = (entries * 32).div_ceil(cluster) * cluster;
    items[DIR_ROOT].first = ROOT_CLUSTER;
    items[DIR_ROOT].clusters = items[DIR_ROOT].bytes / cluster;
    next += items[DIR_ROOT].clusters;
    for i in DIR_EFI..items.len() {
        let entries = if items[i].dir {
            // ".", ".." and the children
            2 + children_of(&items, i).iter().map(|k| 1 + items[*k].lfn.len() as u64 / 32).sum::<u64>()
        } else {
            0
        };
        items[i].bytes = if items[i].dir {
            (entries * 32).div_ceil(cluster) * cluster
        } else {
            items[i].size.div_ceil(cluster) * cluster
        };
        items[i].clusters = items[i].bytes / cluster;
        if items[i].clusters == 0 {
            items[i].first = 0; // an empty file owns no cluster
            continue;
        }
        items[i].first = next;
        next += items[i].clusters;
    }
    let used: u64 = items.iter().map(|i| i.clusters).sum();
    if used + SPARE_BYTES.div_ceil(cluster) > clusters {
        return None;
    }
    Some(Volume {
        blocks,
        part_lba: PART_LBA,
        part_last,
        spc,
        fat_sectors,
        clusters,
        disk_guid,
        part_guid,
        ftime,
        fdate,
        items,
        label: VOL_LABEL.to_string(),
        type_guid: EFI_TYPE_GUID,
        erase: false,
    })
}

/// Build the plan for an erase of a `blocks`-sector disk to a FAT32 data volume
/// named `label`: one GPT table, one basic data partition from PART_LBA to the
/// last usable sector, a FAT32 volume with that label and an empty root. It
/// writes no boot system. `None` when the disk is too small to hold a FAT32
/// volume or is past the FAT32 sector limit.
pub fn erase_build(blocks: u64, label: &str, disk_guid: [u8; 16], part_guid: [u8; 16], ftime: u16, fdate: u16) -> Option<Volume> {
    if blocks < PART_LBA + TABLE_SECTORS + 2 {
        return None;
    }
    let part_last = blocks - TABLE_SECTORS - 1;
    let part_sectors = part_last - PART_LBA + 1;
    if part_sectors >= FAT32_MAX_SECTORS {
        return None;
    }
    let spc = choose_spc(part_sectors, &[])?;
    let (fat_sectors, clusters) = resolve(part_sectors, spc)?;
    if clusters < MIN_CLUSTERS {
        return None;
    }
    // The root folder only: the volume label and nothing else. It owns the first data
    // cluster, exactly as the install's root does. The label is a single 32-byte entry, so
    // the folder rounds up to one whole cluster: with a fractional size it would be told
    // to own zero clusters, cluster 2 would stay free, and the first file saved would be
    // written over the root directory.
    let cluster = spc * SECTOR as u64;
    let bytes = (32u64).div_ceil(cluster) * cluster;
    let root = Item {
        name: String::new(),
        parent: DIR_NONE,
        dir: true,
        size: 0,
        first: ROOT_CLUSTER,
        clusters: bytes / cluster,
        bytes,
        short: label_field(label),
        lfn: Vec::new(),
    };
    let items = vec![root];
    Some(Volume {
        blocks,
        part_lba: PART_LBA,
        part_last,
        spc,
        fat_sectors,
        clusters,
        disk_guid,
        part_guid,
        ftime,
        fdate,
        items,
        label: label.to_string(),
        type_guid: BASIC_TYPE_GUID,
        erase: true,
    })
}

fn children_of(items: &[Item], dir: usize) -> Vec<usize> {
    (1..items.len()).filter(|i| items[*i].parent == dir).collect()
}

impl Volume {
    pub fn fat_bytes(&self) -> u64 {
        self.fat_sectors * SECTOR as u64
    }

    /// First data sector of the volume, where cluster 2 lives.
    pub fn data_lba(&self) -> u64 {
        self.part_lba + RESERVED + FATS * self.fat_sectors
    }

    pub fn cluster_lba(&self, cluster: u64) -> u64 {
        self.data_lba() + (cluster - 2) * self.spc
    }

    /// Payload bytes: the files, not the file system.
    pub fn used_bytes(&self) -> u64 {
        self.items.iter().skip(FIRST_FILE).map(|i| i.size).sum()
    }

    pub fn free_clusters(&self) -> u64 {
        self.clusters.saturating_sub(self.items.iter().map(|i| i.clusters).sum())
    }

    /// The next-free hint for FSInfo: the first cluster past everything the
    /// plan allocated.
    pub fn next_free(&self) -> u64 {
        let last = self.items.iter().filter(|i| i.clusters > 0).map(|i| i.first + i.clusters).max().unwrap_or(ROOT_CLUSTER + 1);
        if last > self.clusters + 1 {
            0 // the FAT has no room left to point at
        } else {
            last
        }
    }

    pub fn children(&self, dir: usize) -> Vec<usize> {
        children_of(&self.items, dir)
    }

    /// The cluster-chain value of one cluster of this volume.
    pub fn fat_value(&self, cluster: u64) -> u32 {
        if cluster < 2 {
            return FAT0;
        }
        for item in &self.items {
            if item.clusters > 0 && cluster >= item.first && cluster < item.first + item.clusters {
                return if cluster + 1 == item.first + item.clusters { EOC } else { (cluster + 1) as u32 };
            }
        }
        0
    }

    /// The directory bytes of one folder, into `out` (whose length is the
    /// folder's size). `files` false leaves the file entries out, which is how
    /// `EFI/BOOT` is written before its loader has been checked.
    pub fn dir_bytes(&self, dir: usize, files: bool, out: &mut [u8]) {
        out.fill(0);
        let mut at = 0usize;
        let put = |bytes: &[u8], at: &mut usize, out: &mut [u8]| {
            if *at + bytes.len() <= out.len() {
                out[*at..*at + bytes.len()].copy_from_slice(bytes);
            }
            *at += bytes.len();
        };
        if dir == DIR_ROOT {
            let rest = at.min(out.len().saturating_sub(32));
            entry_bytes(&mut out[rest..], &label_field(&self.label), 0x08, 0, 0, self.ftime, self.fdate);
            at += 32;
        } else {
            let own = self.items[dir].first;
            let mut e = [0u8; 32];
            entry_bytes(&mut e, &DOT, 0x10, own, 0, self.ftime, self.fdate);
            put(&e, &mut at, out);
            // The FAT convention: a folder whose parent is the root gets a
            // `..` naming cluster 0, which `fsck_msdos` and the kernel's
            // driver both expect.
            let parent = if self.items[dir].parent == DIR_ROOT { 0 } else { self.items[self.items[dir].parent].first };
            entry_bytes(&mut e, &DOTDOT, 0x10, parent, 0, self.ftime, self.fdate);
            put(&e, &mut at, out);
        }
        let mut e = [0u8; 32];
        for i in self.children(dir) {
            let kid = &self.items[i];
            if !kid.dir && !files {
                continue;
            }
            put(&kid.lfn, &mut at, out);
            entry_bytes(&mut e, &kid.short, if kid.dir { 0x10 } else { 0x20 }, kid.first, kid.size as u32, self.ftime, self.fdate);
            put(&e, &mut at, out);
        }
    }

    /// Fill `out` with the bytes of one job. `out` must be exactly the job's
    /// size in bytes, and a `Fat` or `Dir` job is one unit at a time.
    pub fn bytes_of(&self, job: Job, out: &mut [u8]) {
        out.fill(0);
        match job.what {
            What::Zero => {}
            What::Mbr => self.mbr(out),
            What::PrimaryHeader => self.header(1, self.blocks - 1, 2, out),
            What::BackupHeader => self.header(self.blocks - 1, 1, self.blocks - 1 - ENTRY_SECTORS, out),
            What::PrimaryArray | What::BackupArray => {
                let a = self.entry_array();
                let take = out.len().min(a.len());
                out[..take].copy_from_slice(&a[..take]);
            }
            What::BootSector => self.boot_sector(out),
            What::FsInfo => self.fsinfo(out),
            // `index` counts sectors over both copies, so it wraps at the end
            // of one. Both copies hold the same table, which is why the sector
            // within its copy is all `fat_sector` needs.
            What::Fat(index) => {
                for (n, part) in out.chunks_mut(SECTOR).enumerate() {
                    self.fat_sector((index + n as u64) % self.fat_sectors, part);
                }
            }
            What::Dir { item, files } => {
                let need = self.items[item].bytes as usize;
                let n = out.len().min(need);
                self.dir_bytes(item, files, &mut out[..n]);
            }
        }
    }

    fn mbr(&self, out: &mut [u8]) {
        out[446] = 0x00; // not bootable: firmware reads the GPT entry
        out[446 + 1] = 0x00;
        out[446 + 2] = 0x02; // CHS start 0/2/1, which is LBA 1
        out[446 + 3] = 0x01;
        out[446 + 4] = 0xEE;
        out[446 + 5] = 0xFE; // CHS end 254/255/255
        out[446 + 6] = 0xFF;
        out[446 + 7] = 0xFF;
        put32(out, 446 + 8, 1);
        put32(out, 446 + 12, (self.blocks - 1).min(0xFFFF_FFFF) as u32);
        out[510] = 0x55;
        out[511] = 0xAA;
    }

    fn header(&self, my_lba: u64, alternate: u64, entry_lba: u64, out: &mut [u8]) {
        out[..8].copy_from_slice(b"EFI PART");
        put32(out, 8, 0x0001_0000);
        put32(out, 12, 92);
        put64(out, 24, my_lba);
        put64(out, 32, alternate);
        put64(out, 40, 2 + ENTRY_SECTORS); // first usable
        put64(out, 48, self.part_last); // last usable
        out[56..72].copy_from_slice(&self.disk_guid);
        put64(out, 72, entry_lba);
        put32(out, 80, ENTRIES as u32);
        put32(out, 84, ENTRY_SIZE as u32);
        put32(out, 88, crc32(&self.entry_array()));
        let crc = header_crc(&out[..92]);
        put32(out, 16, crc);
    }

    pub fn entry_array(&self) -> Vec<u8> {
        let mut a = vec![0u8; (ENTRIES * ENTRY_SIZE) as usize];
        a[..ENTRY_SIZE as usize].copy_from_slice(&self.entry(0));
        a
    }

    /// The one partition entry, as its 128 bytes.
    pub fn entry(&self, index: usize) -> [u8; ENTRY_SIZE as usize] {
        let mut e = [0u8; ENTRY_SIZE as usize];
        e[..16].copy_from_slice(&self.type_guid);
        e[16..32].copy_from_slice(&self.part_guid);
        put64(&mut e, 32, self.part_lba);
        put64(&mut e, 40, self.part_last);
        let _ = index;
        for (i, u) in self.label.encode_utf16().take(36).enumerate() {
            e[56 + i * 2] = u as u8;
            e[56 + i * 2 + 1] = (u >> 8) as u8;
        }
        e
    }

    fn boot_sector(&self, out: &mut [u8]) {
        out[0] = 0xEB;
        out[1] = 0x58;
        out[2] = 0x90;
        out[3..11].copy_from_slice(b"MSDOS5.0");
        put16(out, 11, SECTOR as u16);
        out[13] = self.spc as u8;
        put16(out, 14, RESERVED as u16);
        out[16] = FATS as u8;
        out[21] = 0xF8;
        put32(out, 28, self.part_lba as u32); // hidden sectors
        put32(out, 32, (self.part_last - self.part_lba + 1) as u32);
        put32(out, 36, self.fat_sectors as u32);
        put32(out, 44, ROOT_CLUSTER as u32);
        put16(out, 48, 1); // FSInfo sector
        put16(out, 50, 6); // backup boot sector
        out[66] = 0x29; // extended boot record signature, at mkstick's offset
        put32(out, 67, 0); // volume serial
        out[71..82].copy_from_slice(&label_field(&self.label));
        out[82..90].copy_from_slice(b"FAT32   ");
        out[510] = 0x55;
        out[511] = 0xAA;
    }

    fn fsinfo(&self, out: &mut [u8]) {
        put32(out, 0, 0x4161_5252);
        put32(out, 484, 0x6141_7272);
        put32(out, 488, self.free_clusters().min(0xFFFF_FFFF) as u32);
        put32(out, 492, self.next_free() as u32);
        put16(out, 510, 0xAA55);
    }

    /// One sector of a FAT, `index` numbering across the first copy.
    fn fat_sector(&self, index: u64, out: &mut [u8]) {
        let per = SECTOR / 4;
        let base = index * per as u64;
        for (i, slot) in out.chunks_mut(4).enumerate() {
            let c = base + i as u64;
            if c < self.clusters + 2 {
                put32(slot, 0, self.fat_value(c));
            }
        }
    }

    /// Jobs that write zeros over everything an old system could be found by:
    /// both GPTs and the first 32 MiB of the partition area, where any FAT
    /// boot sector, FAT or root directory of whatever was there before must be.
    pub fn erase_jobs(&self, chunk: u64) -> Vec<Job> {
        let mut out = Vec::new();
        let run = |lba: u64, sectors: u64, out: &mut Vec<Job>| {
            let mut at = 0;
            while at < sectors {
                let take = (sectors - at).min(chunk);
                out.push(Job { lba: lba + at, what: What::Zero, sectors: take });
                at += take;
            }
        };
        run(0, TABLE_SECTORS + 2, &mut out);
        run(self.blocks - TABLE_SECTORS - 1, TABLE_SECTORS + 1, &mut out);
        run(self.part_lba, 32 * 2048, &mut out);
        out
    }

    /// The jobs of the table phase, in the order that leaves a half-written
    /// table blank rather than misleading.
    pub fn table_jobs(&self) -> Vec<Job> {
        alloc::vec![
            Job { lba: 0, what: What::Mbr, sectors: 1 },
            Job { lba: 1, what: What::PrimaryHeader, sectors: 1 },
            Job { lba: 2, what: What::PrimaryArray, sectors: ENTRY_SECTORS },
            // The backup array sits just above the last usable block, which
            // is where the backup header says it is: 33 sectors from the end,
            // the header itself in the last sector.
            Job { lba: self.part_last + 1, what: What::BackupArray, sectors: ENTRY_SECTORS },
            Job { lba: self.blocks - 1, what: What::BackupHeader, sectors: 1 },
        ]
    }

    /// The jobs of the volume phase: the file system's own metadata. The
    /// `EFI/BOOT` folder is written without its file entry, and the root
    /// folder without the entries that name the payload, both of which come
    /// back in the commit.
    pub fn volume_jobs(&self) -> Vec<Job> {
        let mut out = alloc::vec![
            Job { lba: self.part_lba, what: What::BootSector, sectors: 1 },
            Job { lba: self.part_lba + 1, what: What::FsInfo, sectors: 1 },
            Job { lba: self.part_lba + 6, what: What::BootSector, sectors: 1 },
            Job { lba: self.part_lba + 7, what: What::FsInfo, sectors: 1 },
        ];
        out.extend(self.fat_jobs());
        if self.erase {
            out.push(self.dir_job(DIR_ROOT, false));
        } else {
            for dir in [DIR_BOOT, DIR_EFI, DIR_SAVED, DIR_ROOT] {
                out.push(self.dir_job(dir, false));
            }
        }
        out
    }

    /// Both FAT copies, in runs of at most a request. `What::Fat` counts
    /// sectors into the first copy, so a run may cross a copy boundary only
    /// when the copies are contiguous, which they are.
    pub fn fat_jobs(&self) -> Vec<Job> {
        let mut out = Vec::new();
        let total = FATS * self.fat_sectors;
        let mut index = 0u64;
        while index < total {
            let take = (total - index).min(META_SECTORS);
            out.push(Job { lba: self.part_lba + RESERVED + index, what: What::Fat(index), sectors: take });
            index += take;
        }
        out
    }

    pub fn dir_job(&self, dir: usize, files: bool) -> Job {
        Job {
            lba: self.cluster_lba(self.items[dir].first),
            what: What::Dir { item: dir, files },
            sectors: self.items[dir].bytes / SECTOR as u64,
        }
    }

    /// The commit jobs: the root folder with its file entries, and last of all
    /// the entry that names the loader. An install stopped between the two
    /// leaves a disk with no loader to find, which is the same state as one
    /// stopped before them.
    pub fn commit_jobs(&self) -> Vec<Job> {
        if self.erase {
            // Nothing to commit: an empty volume has no payload and no loader.
            Vec::new()
        } else {
            alloc::vec![self.dir_job(DIR_ROOT, true), self.dir_job(DIR_BOOT, true)]
        }
    }

    /// The target LBA of part of a file's data. `off` must be a whole number
    /// of sectors.
    pub fn data_lba_of(&self, item: usize, off: u64) -> u64 {
        self.cluster_lba(self.items[item].first) + off / SECTOR as u64
    }

    /// The items whose data is copied, in the order the copy does them: the
    /// big archives first, the loader's clusters last of the payload.
    pub fn copy_order(&self) -> Vec<usize> {
        let mut v: Vec<usize> = (FIRST_FILE..self.items.len()).collect();
        v.sort_by_key(|i| core::cmp::Reverse(self.items[*i].size));
        if let Some(at) = v.iter().position(|i| self.items[*i].name == "BOOTX64.EFI") {
            let loader = v.remove(at);
            v.push(loader);
        }
        v
    }

    /// The bytes of volume content: what an interrupted install would leave
    /// behind, for the log line.
    pub fn content_bytes(&self) -> u64 {
        self.items[FIRST_FILE..].iter().map(|i| i.bytes).sum()
    }
}

fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    let n = b.len().min(at + 4);
    if n - at == 4 {
        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
}

fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

/// Sectors per cluster for a volume of `part_sectors`: bigger volume, bigger
/// cluster, clamped so the cluster count stays over the FAT32 minimum.
fn choose_spc(part_sectors: u64, content: &[Content]) -> Option<u64> {
    let bytes = part_sectors * SECTOR as u64;
    let target = if bytes >= 128 << 30 {
        128
    } else if bytes >= 32 << 30 {
        64
    } else if bytes >= 8 << 30 {
        32
    } else if bytes >= 2 << 30 {
        16
    } else if bytes >= 256 << 20 {
        8
    } else if bytes >= 64 << 20 {
        4
    } else {
        1
    };
    let mut best = 0u64;
    for spc in [1u64, 2, 4, 8, 16, 32, 64, 128] {
        if spc > target {
            break;
        }
        let Some((_, clusters)) = resolve(part_sectors, spc) else { continue };
        if clusters < MIN_CLUSTERS {
            break;
        }
        best = spc;
    }
    if best == 0 {
        return None;
    }
    let payload: u64 = content.iter().map(|c| c.size).sum();
    if payload.div_ceil(best * SECTOR as u64) > 0x0FFF_FFF0 {
        return None; // a file larger than the FAT32 size field
    }
    Some(best)
}

/// The FAT-size/cluster-count circular dependency, resolved to a fixed point,
/// then grown if the last pass left clusters the FAT could not name.
fn resolve(part_sectors: u64, spc: u64) -> Option<(u64, u64)> {
    if spc == 0 || !spc.is_power_of_two() || spc > 128 {
        return None;
    }
    let room = part_sectors.checked_sub(RESERVED)?;
    let mut fat = room / spc * 4 / SECTOR as u64 + 2;
    for _ in 0..64 {
        let clusters = room.checked_sub(FATS * fat)? / spc;
        let want = (clusters + 2).saturating_mul(4).div_ceil(SECTOR as u64);
        if want == fat {
            return Some((fat, clusters));
        }
        fat = want;
    }
    let mut clusters = room / spc;
    for _ in 0..64 {
        if (clusters + 2).saturating_mul(4).div_ceil(SECTOR as u64) <= fat {
            return Some((fat, clusters));
        }
        fat += 1;
        if RESERVED + FATS * fat >= part_sectors {
            return None;
        }
        clusters = (part_sectors - RESERVED - FATS * fat) / spc;
    }
    None
}

/// The smallest disk, in sectors, that takes `content` - the number a
/// too-small refusal quotes. Bisection over a range that is known to fit.
/// Two random GUIDs, for a new disk and its new partition. A fixed pair would
/// make every installed machine the same, and the firmware keeps its boot
/// entries keyed by the partition GUID.
pub fn random_guids() -> ([u8; 16], [u8; 16]) {
    let mut disk = [0u8; 16];
    let mut part = [0u8; 16];
    crate::random::fill(&mut disk);
    crate::random::fill(&mut part);
    // Version 4, randomly drawn. The field is the top of the third group, which
    // GPT stores little-endian, so its high byte is the second of the two.
    disk[7] = (disk[7] & 0x0f) | 0x40;
    part[7] = (part[7] & 0x0f) | 0x40;
    disk[8] = (disk[8] & 0x3f) | 0x80; // variant 1 (RFC 4122), as the loader's own
    part[8] = (part[8] & 0x3f) | 0x80;
    (disk, part)
}

pub fn needed(content: &[Content]) -> u64 {
    let payload = content.iter().map(|c| c.size).sum::<u64>() / SECTOR as u64;
    let mut lo = payload + PART_LBA + TABLE_SECTORS + 16;
    // The smallest disk that takes a FAT32 volume at all is set by the cluster
    // minimum, not by the payload: with four sectors per cluster that is close
    // to 300 MB, well past a 50 MB payload. Grow the ceiling until it fits
    // rather than assuming a size, because the ceiling is what the bisection
    // reports when the payload is the odd thing.
    let mut hi = (payload + PART_LBA + TABLE_SECTORS + 2 * 1024 * 1024 + 8192).max(1 << 22);
    let fits = |n: u64| build(n, content, [0x11; 16], [0x22; 16], 0, 0).is_some();
    while !fits(hi) {
        if hi > 1 << 33 {
            return u64::MAX; // 4 TiB, past any disk this machine can hold
        }
        hi *= 2;
    }
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        if fits(mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    hi
}

/// Whether a `blocks`-sector disk holds a FAT32 volume at all: the partition
/// fits inside it, and what is left after the file system's own bookkeeping is
/// a FAT32 volume. The one decision an erase's size refusal is made on.
pub fn erase_fits(blocks: u64) -> bool {
    if blocks < PART_LBA + TABLE_SECTORS + 2 {
        return false;
    }
    let part_last = blocks - TABLE_SECTORS - 1;
    let part_sectors = part_last - PART_LBA + 1;
    if part_sectors >= FAT32_MAX_SECTORS {
        return false;
    }
    let Some(spc) = choose_spc(part_sectors, &[]) else {
        return false;
    };
    match resolve(part_sectors, spc) {
        Some((_, clusters)) => clusters >= MIN_CLUSTERS,
        None => false,
    }
}

/// The smallest disk an erase would take, in sectors: the smallest that holds a
/// FAT32 volume. Searched once for a refusal's number, not per listing.
pub fn erase_min_blocks() -> u64 {
    let mut lo = PART_LBA + TABLE_SECTORS + 2;
    let mut hi = 1 << 20;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if erase_fits(mid) {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}
