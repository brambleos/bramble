use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::fat::{io, le16, le32};
use super::{Error, FileSystem, Ino, Meta, Posix, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG};
use crate::{block, clock, timer};

mod dir;
mod fsck;
mod jbd;
mod map;

const MAGIC: u16 = 0xEF53;
const ROOT: u64 = 2;
const CACHE_MAX: usize = 2048;
const COMMIT_US: u64 = 1_000_000;
const MAX_WRITE: usize = 8 << 20;
const MAX_IO: usize = 1 << 20;
const MAX_LINKS: u32 = 65000;
const S_IFIFO: u32 = 0o010000;
const S_IFSOCK: u32 = 0o140000;
const S_IFCHR: u32 = 0o020000;
const S_IFBLK: u32 = 0o060000;

const COMPAT_HAS_JOURNAL: u32 = 0x4;
const COMPAT_SPARSE_SUPER2: u32 = 0x200;

const IN_COMPRESSION: u32 = 0x1;
const IN_FILETYPE: u32 = 0x2;
const IN_RECOVER: u32 = 0x4;
const IN_JOURNAL_DEV: u32 = 0x8;
const IN_META_BG: u32 = 0x10;
const IN_EXTENTS: u32 = 0x40;
const IN_64BIT: u32 = 0x80;
const IN_MMP: u32 = 0x100;
const IN_FLEX_BG: u32 = 0x200;
const IN_EA_INODE: u32 = 0x400;
const IN_DIRDATA: u32 = 0x1000;
const IN_CSUM_SEED: u32 = 0x2000;
const IN_LARGEDIR: u32 = 0x4000;
const IN_INLINE_DATA: u32 = 0x8000;
const IN_ENCRYPT: u32 = 0x10000;
const IN_CASEFOLD: u32 = 0x20000;
const IN_WRITE: u32 = IN_FILETYPE | IN_RECOVER | IN_META_BG | IN_EXTENTS | IN_64BIT | IN_FLEX_BG | IN_CSUM_SEED | IN_LARGEDIR | IN_INLINE_DATA;

const RO_SPARSE_SUPER: u32 = 0x1;
const RO_LARGE_FILE: u32 = 0x2;
const RO_BTREE_DIR: u32 = 0x4;
const RO_HUGE_FILE: u32 = 0x8;
const RO_GDT_CSUM: u32 = 0x10;
const RO_DIR_NLINK: u32 = 0x20;
const RO_EXTRA_ISIZE: u32 = 0x40;
const RO_QUOTA: u32 = 0x100;
const RO_BIGALLOC: u32 = 0x200;
const RO_METADATA_CSUM: u32 = 0x400;
const RO_READONLY: u32 = 0x1000;
const RO_PROJECT: u32 = 0x2000;
const RO_VERITY: u32 = 0x8000;
const RO_ORPHAN_PRESENT: u32 = 0x10000;
const RO_WRITE: u32 = RO_SPARSE_SUPER | RO_LARGE_FILE | RO_BTREE_DIR | RO_HUGE_FILE | RO_GDT_CSUM | RO_DIR_NLINK | RO_EXTRA_ISIZE | RO_METADATA_CSUM | RO_PROJECT | RO_VERITY | RO_ORPHAN_PRESENT;

const BG_INODE_UNINIT: u16 = 1;
const BG_BLOCK_UNINIT: u16 = 2;

const FL_IMMUTABLE: u32 = 0x10;
const FL_APPEND: u32 = 0x20;
const FL_INDEX: u32 = 0x1000;
const FL_HUGE: u32 = 0x40000;
const FL_EXTENTS: u32 = 0x80000;
const FL_INLINE: u32 = 0x1000_0000;
const FL_PROJINHERIT: u32 = 0x2000_0000;

const VALID_FS: u16 = 1;
const ERROR_FS: u16 = 2;

const SB_FREE_BLOCKS: usize = 0x0C;
const SB_FREE_INODES: usize = 0x10;
const SB_MTIME: usize = 0x2C;
const SB_WTIME: usize = 0x30;
const SB_MNT_COUNT: usize = 0x34;
const SB_STATE: usize = 0x3A;
const SB_INCOMPAT: usize = 0x60;
const SB_RO_COMPAT: usize = 0x64;
const SB_LAST_ORPHAN: usize = 0xE8;
const SB_FREE_BLOCKS_HI: usize = 0x158;
const SB_CSUM: usize = 0x3FC;

// The table is what is left when there is no hardware CRC: on aarch64 the crc32c
// instructions, on x86_64 the SSE4.2 crc32. Both gates have to agree with the
// one on crc32c below.
#[cfg(not(any(all(target_arch = "aarch64", target_feature = "crc"), all(target_arch = "x86_64", target_feature = "sse4.2"))))]
static CRC_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0x82F6_3B78 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

#[cfg(all(target_arch = "aarch64", target_feature = "crc"))]
fn crc32c(seed: u32, data: &[u8]) -> u32 {
    use core::arch::aarch64::{__crc32cb, __crc32cd};
    let mut c = seed;
    let (words, rest) = data.as_chunks::<8>();
    for w in words {
        c = unsafe { __crc32cd(c, u64::from_le_bytes(*w)) };
    }
    for &b in rest {
        c = unsafe { __crc32cb(c, b) };
    }
    c
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse4.2"))]
fn crc32c(seed: u32, data: &[u8]) -> u32 {
    // SSE4.2 crc32 computes CRC32C, the Castagnoli polynomial ext4 uses, eight
    // bytes per instruction - the same recurrence as the ARM __crc32cd, so the
    // result is bit for bit the table's. Integer instruction, not floating
    // point: it needs SSE enabled in the build, which is what -C
    // target-cpu=goldmont-plus does for a target that allows SSE at all
    // (x86_64-unknown-none does not, so the kernel keeps the table and this path
    // serves the user programs and the host tests).
    use core::arch::x86_64::{_mm_crc32_u64, _mm_crc32_u8};
    let mut c = seed;
    let (words, rest) = data.as_chunks::<8>();
    for w in words {
        c = unsafe { _mm_crc32_u64(c as u64, u64::from_le_bytes(*w)) as u32 };
    }
    for &b in rest {
        c = unsafe { _mm_crc32_u8(c, b) };
    }
    c
}

#[cfg(not(any(all(target_arch = "aarch64", target_feature = "crc"), all(target_arch = "x86_64", target_feature = "sse4.2"))))]
fn crc32c(seed: u32, data: &[u8]) -> u32 {
    let mut c = seed;
    for &b in data {
        c = CRC_TABLE[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    c
}

fn crc16(mut c: u16, data: &[u8]) -> u16 {
    for &b in data {
        c ^= b as u16;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xA001 } else { c >> 1 };
        }
    }
    c
}

fn put16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}

fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

fn now_ns() -> u64 {
    let us = timer::ticks_to_us(timer::now());
    clock::now().saturating_mul(1_000_000_000) + (us % 1_000_000) * 1000
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && name.len() <= 255 && !name.contains('/') && !name.contains('\0')
}

macro_rules! say {
    ($($t:tt)*) => { say(format!($($t)*)) };
}

#[cfg(target_os = "none")]
fn say(text: String) {
    crate::println!("{text}");
}

#[cfg(not(target_os = "none"))]
fn say(text: String) {
    crate::note::say(&text);
}

#[derive(Clone)]
struct Inode {
    raw: Vec<u8>,
}

impl Inode {
    fn mode(&self) -> u32 {
        le16(&self.raw, 0) as u32
    }

    fn kind(&self) -> u32 {
        self.mode() & S_IFMT
    }

    fn is_dir(&self) -> bool {
        self.kind() == S_IFDIR
    }

    fn uid(&self) -> u32 {
        le16(&self.raw, 2) as u32 | (le16(&self.raw, 0x78) as u32) << 16
    }

    fn gid(&self) -> u32 {
        le16(&self.raw, 0x18) as u32 | (le16(&self.raw, 0x7A) as u32) << 16
    }

    fn set_owner(&mut self, uid: u32, gid: u32) {
        put16(&mut self.raw, 2, uid as u16);
        put16(&mut self.raw, 0x78, (uid >> 16) as u16);
        put16(&mut self.raw, 0x18, gid as u16);
        put16(&mut self.raw, 0x7A, (gid >> 16) as u16);
    }

    fn size(&self) -> u64 {
        le32(&self.raw, 4) as u64 | (le32(&self.raw, 0x6C) as u64) << 32
    }

    fn set_size(&mut self, v: u64) {
        put32(&mut self.raw, 4, v as u32);
        put32(&mut self.raw, 0x6C, (v >> 32) as u32);
    }

    fn links(&self) -> u32 {
        le16(&self.raw, 0x1A) as u32
    }

    fn set_links(&mut self, v: u32) {
        put16(&mut self.raw, 0x1A, v.min(0xFFFF) as u16);
    }

    fn flags(&self) -> u32 {
        le32(&self.raw, 0x20)
    }

    fn set_flags(&mut self, v: u32) {
        put32(&mut self.raw, 0x20, v);
    }

    fn generation(&self) -> u32 {
        le32(&self.raw, 0x64)
    }

    fn acl(&self) -> u64 {
        le32(&self.raw, 0x68) as u64 | (le16(&self.raw, 0x76) as u64) << 32
    }

    fn set_acl(&mut self, v: u64) {
        put32(&mut self.raw, 0x68, v as u32);
        put16(&mut self.raw, 0x76, (v >> 32) as u16);
    }

    fn extra(&self) -> usize {
        if self.raw.len() > 128 { le16(&self.raw, 0x80) as usize } else { 0 }
    }

    fn has(&self, off: usize) -> bool {
        off + 4 <= 128 + self.extra() && off + 4 <= self.raw.len()
    }

    fn time(&self, lo: usize, ex: usize) -> u64 {
        let mut secs = le32(&self.raw, lo) as i32 as i64;
        let mut ns = 0;
        if self.has(ex) {
            let e = le32(&self.raw, ex);
            secs += ((e & 3) as i64) << 32;
            ns = ((e >> 2) as u64).min(999_999_999);
        }
        if secs < 0 { 0 } else { secs as u64 * 1_000_000_000 + ns }
    }

    fn set_time(&mut self, lo: usize, ex: usize, ns: u64) {
        let secs = (ns / 1_000_000_000) as i64;
        let low = secs as u32;
        put32(&mut self.raw, lo, low);
        if self.has(ex) {
            let epoch = ((secs - low as i32 as i64) >> 32) as u32 & 3;
            put32(&mut self.raw, ex, ((ns % 1_000_000_000) as u32) << 2 | epoch);
        }
    }

    fn atime(&self) -> u64 {
        self.time(0x08, 0x8C)
    }

    fn ctime(&self) -> u64 {
        self.time(0x0C, 0x84)
    }

    fn mtime(&self) -> u64 {
        self.time(0x10, 0x88)
    }

    fn set_ctime(&mut self, ns: u64) {
        self.set_time(0x0C, 0x84, ns);
    }

    fn set_atime(&mut self, ns: u64) {
        self.set_time(0x08, 0x8C, ns);
    }

    fn set_mtime(&mut self, ns: u64) {
        self.set_time(0x10, 0x88, ns);
    }

    fn touch(&mut self, ns: u64) {
        self.set_mtime(ns);
        self.set_ctime(ns);
    }

    fn iblock(&self) -> &[u8] {
        &self.raw[0x28..0x64]
    }

    fn iblock_mut(&mut self) -> &mut [u8] {
        &mut self.raw[0x28..0x64]
    }

    fn sectors(&self, huge: bool) -> u64 {
        le32(&self.raw, 0x1C) as u64 | if huge { (le16(&self.raw, 0x74) as u64) << 32 } else { 0 }
    }

    fn rdev(&self) -> u64 {
        let a = le32(&self.raw, 0x28);
        if a != 0 { a as u64 } else { le32(&self.raw, 0x2C) as u64 }
    }

    fn fast_link(&self) -> bool {
        self.kind() == S_IFLNK && self.flags() & (FL_EXTENTS | FL_INLINE) == 0 && self.size() < 60
    }
}

#[derive(Clone, Copy, Default)]
struct Gd {
    block_bitmap: u64,
    inode_bitmap: u64,
    inode_table: u64,
    free_blocks: u32,
    free_inodes: u32,
    used_dirs: u32,
    flags: u16,
    itable_unused: u32,
}

struct Buf {
    data: Vec<u8>,
    dirty: bool,
    pin: bool,
    ok: bool,
    used: u64,
}

struct Undo {
    blocks: BTreeMap<u64, Option<(Vec<u8>, bool)>>,
    sb: Vec<u8>,
    sb_dirty: bool,
    freed: usize,
}

pub struct Ext4 {
    dev: block::Handle,
    start: u64,
    spb: u64,
    bs: usize,
    bsu: u64,
    total: u64,
    first_data: u64,
    bpg: u64,
    ipg: u64,
    isz: usize,
    dsz: usize,
    groups: u64,
    gdt_blocks: u64,
    inodes: u64,
    first_ino: u64,
    compat: u32,
    incompat: u32,
    ro_compat: u32,
    csum: bool,
    gdt_csum: bool,
    seed: u32,
    sb: Vec<u8>,
    sb_dirty: bool,
    sb_blk: u64,
    sb_off: usize,
    cache: BTreeMap<u64, Buf>,
    tick: u64,
    undo: Option<Undo>,
    freed: Vec<(u64, u64)>,
    bm_dirty: BTreeSet<(u64, bool)>,
    overlay: BTreeMap<u64, Vec<u8>>,
    journal: Option<jbd::Journal>,
    read_only: bool,
    why_ro: Option<String>,
    failed: Option<String>,
    unclean: bool,
    counted: bool,
    last_change: u64,
    last_check: Option<String>,
    kind: &'static str,
    salt: u32,
    kept: BTreeSet<u64>,
}

pub fn probe(sb: &[u8]) -> bool {
    sb.len() >= 1024 && le16(sb, 0x38) == MAGIC && le32(sb, 0x18) <= 6 && le32(sb, 0x20) != 0 && le32(sb, 0x28) != 0 && le32(sb, 0x04) != 0
}

fn read_super(dev: &block::Handle, start: u64) -> Result<Vec<u8>, Error> {
    let dbs = dev.info.block_size;
    if dbs == 0 {
        return Err(Error::Unsupported);
    }
    let lba = start + (1024 / dbs) as u64;
    let off = 1024 % dbs;
    let n = (off + 1024).div_ceil(dbs);
    let mut b = vec![0u8; n * dbs];
    dev.read(lba, &mut b).map_err(io)?;
    Ok(b[off..off + 1024].to_vec())
}

pub fn sniff(dev: &block::Handle, start: u64) -> bool {
    read_super(dev, start).is_ok_and(|b| probe(&b))
}

pub fn mount(dev: block::Handle, start: u64, blocks: u64, read_only: bool) -> Result<Box<dyn FileSystem>, Error> {
    Ok(Box::new(Ext4::open(dev, start, blocks, read_only)?))
}

fn feature_names(bits: u32, names: &[(u32, &'static str)]) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = names.iter().filter(|(b, _)| bits & b != 0).map(|(_, n)| *n).collect();
    if bits & !names.iter().fold(0, |a, (b, _)| a | b) != 0 {
        out.push("unknown features");
    }
    out
}

impl Ext4 {
    pub fn open(dev: block::Handle, start: u64, blocks: u64, read_only: bool) -> Result<Ext4, Error> {
        let sb = read_super(&dev, start)?;
        if !probe(&sb) {
            return Err(Error::Unsupported);
        }
        let rev = le32(&sb, 0x4C);
        let bs = 1024usize << le32(&sb, 0x18);
        let dbs = dev.info.block_size;
        if bs > 65536 || dbs == 0 || !bs.is_multiple_of(dbs) {
            return Err(Error::Unsupported);
        }
        let (compat, incompat, ro_compat) = if rev == 0 { (0, 0, 0) } else { (le32(&sb, 0x5C), le32(&sb, SB_INCOMPAT), le32(&sb, SB_RO_COMPAT)) };
        let unreadable = incompat & (IN_COMPRESSION | IN_JOURNAL_DEV | IN_DIRDATA);
        if unreadable != 0 {
            let what = feature_names(unreadable, &[(IN_COMPRESSION, "compression"), (IN_JOURNAL_DEV, "an external journal device"), (IN_DIRDATA, "directory data")]);
            say!("ext4: this volume uses {}, which Bramble cannot read", what.join(", "));
            return Err(Error::Unsupported);
        }
        let b64 = incompat & IN_64BIT != 0;
        let total = le32(&sb, 0x04) as u64 | if b64 { (le32(&sb, 0x150) as u64) << 32 } else { 0 };
        let spb = (bs / dbs) as u64;
        if total.checked_mul(spb).is_none_or(|n| n > blocks) {
            say!("ext4: the file system is larger than its partition");
            return Err(Error::Io);
        }
        let dsz = if b64 { le16(&sb, 0xFE) as usize } else { 32 };
        let isz = if rev == 0 { 128 } else { le16(&sb, 0x58) as usize };
        let bpg = le32(&sb, 0x20) as u64;
        let ipg = le32(&sb, 0x28) as u64;
        let first_data = le32(&sb, 0x14) as u64;
        let cpg = if ro_compat & RO_BIGALLOC != 0 { le32(&sb, 0x24) as u64 } else { bpg };
        if dsz < 32 || !dsz.is_power_of_two() || dsz > bs || isz < 128 || !isz.is_power_of_two() || isz > bs || bpg == 0 || cpg > bs as u64 * 8 || ipg > bs as u64 * 8 || first_data >= total {
            return Err(Error::Unsupported);
        }
        let groups = (total - first_data).div_ceil(bpg);
        let inodes = le32(&sb, 0x00) as u64;
        if groups == 0 || inodes > groups * ipg {
            return Err(Error::Unsupported);
        }
        let csum = ro_compat & RO_METADATA_CSUM != 0;
        let seed = if incompat & IN_CSUM_SEED != 0 { le32(&sb, 0x270) } else { crc32c(!0, &sb[0x68..0x78]) };
        let mut why: Vec<String> = Vec::new();
        let in_ro = incompat & !IN_WRITE;
        if in_ro != 0 {
            let names = feature_names(in_ro, &[(IN_MMP, "multiple-mount protection"), (IN_EA_INODE, "large extended attributes"), (IN_ENCRYPT, "encryption"), (IN_CASEFOLD, "case-insensitive folders")]);
            why.push(format!("it uses {}", names.join(", ")));
        }
        let ro_ro = ro_compat & !RO_WRITE;
        if ro_ro != 0 {
            let names = feature_names(ro_ro, &[(RO_QUOTA, "quotas"), (RO_BIGALLOC, "bigalloc"), (RO_READONLY, "the read-only flag"), (0x80, "snapshots"), (0x800, "replicas"), (0x4000, "shared blocks")]);
            why.push(format!("it uses {}", names.join(", ")));
        }
        if compat & COMPAT_SPARSE_SUPER2 != 0 {
            why.push(String::from("it uses sparse_super2"));
        }
        if csum && le32(&sb, SB_CSUM) != crc32c(!0, &sb[..SB_CSUM]) {
            why.push(String::from("its superblock checksum is wrong"));
        }
        if csum && sb[0x175] != 1 {
            why.push(String::from("it uses an unknown checksum type"));
        }
        let state = le16(&sb, SB_STATE);
        if state & ERROR_FS != 0 {
            why.push(String::from("Linux recorded errors on it; check it with e2fsck"));
        }
        let journaled = compat & COMPAT_HAS_JOURNAL != 0;
        if state & VALID_FS == 0 && !(journaled && incompat & IN_RECOVER != 0) {
            why.push(String::from("it was not cleanly unmounted; check it with e2fsck"));
        }
        let gdt_blocks = (groups * dsz as u64).div_ceil(bs as u64);
        let kind = if incompat & (IN_EXTENTS | IN_64BIT | IN_FLEX_BG | IN_INLINE_DATA) != 0 || ro_compat & (RO_HUGE_FILE | RO_METADATA_CSUM | RO_DIR_NLINK | RO_EXTRA_ISIZE | RO_GDT_CSUM) != 0 {
            "ext4"
        } else if journaled {
            "ext3"
        } else {
            "ext2"
        };
        let mut fs = Ext4 {
            dev,
            start,
            spb,
            bs,
            bsu: bs as u64,
            total,
            first_data,
            bpg,
            ipg,
            isz,
            dsz,
            groups,
            gdt_blocks,
            inodes,
            first_ino: if rev == 0 { 11 } else { le32(&sb, 0x54) as u64 },
            compat,
            incompat,
            ro_compat,
            csum,
            gdt_csum: ro_compat & RO_GDT_CSUM != 0,
            seed,
            sb,
            sb_dirty: false,
            sb_blk: 1024 / bs as u64,
            sb_off: 1024 % bs,
            cache: BTreeMap::new(),
            tick: 0,
            undo: None,
            freed: Vec::new(),
            bm_dirty: BTreeSet::new(),
            overlay: BTreeMap::new(),
            journal: None,
            read_only: true,
            why_ro: None,
            failed: None,
            unclean: false,
            counted: false,
            last_change: 0,
            last_check: None,
            kind,
            salt: timer::now() as u32 ^ 0x9E37_79B9,
            kept: BTreeSet::new(),
        };
        let device_ro = read_only || fs.dev.info.read_only;
        fs.pin_meta()?;
        if let Some(e) = fs.check_groups() {
            why.push(e);
        }
        if journaled {
            fs.open_journal(device_ro || !why.is_empty(), &mut why)?;
        }
        if fs.incompat & IN_RECOVER != 0 && fs.journal.is_none() && why.is_empty() {
            why.push(String::from("its journal needs recovery"));
        }
        let writable = !device_ro && why.is_empty();
        if writable {
            fs.read_only = false;
            fs.orphans(&mut why)?;
            if !why.is_empty() {
                fs.read_only = true;
            }
        }
        fs.count_free();
        if !why.is_empty() {
            let text = why.join("; ");
            say!("ext4: mounted read-only because {text}");
            fs.why_ro = Some(format!("read-only: {text}"));
        }
        Ok(fs)
    }

    fn pin_meta(&mut self) -> Result<(), Error> {
        self.cache.clear();
        let sb_blk = self.sb_blk;
        self.load(sb_blk)?;
        let o = self.sb_off;
        if let Some(e) = self.cache.get_mut(&sb_blk) {
            e.pin = true;
            self.sb = e.data[o..o + 1024].to_vec();
        }
        let mut seen = BTreeSet::new();
        for g in 0..self.groups {
            let (b, _) = self.gd_loc(g);
            if seen.insert(b) {
                self.load(b)?;
                if let Some(e) = self.cache.get_mut(&b) {
                    e.pin = true;
                }
            }
        }
        Ok(())
    }

    fn check_groups(&mut self) -> Option<String> {
        if !self.csum && !self.gdt_csum {
            return None;
        }
        for g in 0..self.groups {
            let (b, o) = self.gd_loc(g);
            let dsz = self.dsz;
            let d = self.get(b).ok()?[o..o + dsz].to_vec();
            if le16(&d, 0x1E) != self.gd_csum(g, &d) {
                return Some(format!("the checksum of block group {g} is wrong"));
            }
        }
        None
    }

    fn count_free(&mut self) {
        let mut blocks = 0u64;
        let mut inodes = 0u64;
        for g in 0..self.groups {
            if let Ok(d) = self.gd(g) {
                blocks += d.free_blocks as u64;
                inodes += d.free_inodes as u64;
            }
        }
        if self.free_blocks() != blocks || self.s32(SB_FREE_INODES) as u64 != inodes {
            let dirty = self.sb_dirty;
            self.set_free_blocks(blocks);
            self.set_s32(SB_FREE_INODES, inodes as u32);
            self.sb_dirty = dirty;
        }
    }

    fn s32(&self, o: usize) -> u32 {
        le32(&self.sb, o)
    }

    fn set_s32(&mut self, o: usize, v: u32) {
        put32(&mut self.sb, o, v);
        self.sb_dirty = true;
    }

    fn free_blocks(&self) -> u64 {
        self.s32(SB_FREE_BLOCKS) as u64 | if self.incompat & IN_64BIT != 0 { (self.s32(SB_FREE_BLOCKS_HI) as u64) << 32 } else { 0 }
    }

    fn set_free_blocks(&mut self, v: u64) {
        self.set_s32(SB_FREE_BLOCKS, v as u32);
        if self.incompat & IN_64BIT != 0 {
            self.set_s32(SB_FREE_BLOCKS_HI, (v >> 32) as u32);
        }
    }

    fn reserved_blocks(&self) -> u64 {
        self.s32(0x08) as u64 | if self.incompat & IN_64BIT != 0 { (self.s32(0x154) as u64) << 32 } else { 0 }
    }

    fn has_super(&self, g: u64) -> bool {
        if g <= 1 || self.ro_compat & RO_SPARSE_SUPER == 0 {
            return true;
        }
        for p in [3u64, 5, 7] {
            let mut x = p;
            while x < g {
                x *= p;
            }
            if x == g {
                return true;
            }
        }
        false
    }

    fn group_first(&self, g: u64) -> u64 {
        self.first_data + g * self.bpg
    }

    fn group_len(&self, g: u64) -> u64 {
        self.bpg.min(self.total - self.group_first(g))
    }

    fn group_of(&self, b: u64) -> u64 {
        (b.max(self.first_data) - self.first_data) / self.bpg
    }

    fn gd_loc(&self, g: u64) -> (u64, usize) {
        let dpb = (self.bs / self.dsz) as u64;
        let i = g / dpb;
        let first_meta = self.s32(0x104) as u64;
        let b = if self.incompat & IN_META_BG != 0 && i >= first_meta {
            let leader = i * dpb;
            self.group_first(leader) + self.has_super(leader) as u64
        } else {
            self.sb_blk + 1 + i
        };
        (b, (g % dpb) as usize * self.dsz)
    }

    fn super_span(&self, g: u64) -> u64 {
        let mut n = 0;
        let sup = self.has_super(g);
        if sup {
            n += 1;
        }
        if self.incompat & IN_META_BG != 0 {
            let first_meta = self.s32(0x104) as u64;
            if sup {
                n += first_meta + le16(&self.sb, 0xCE) as u64;
            }
            let dpb = (self.bs / self.dsz) as u64;
            let (mg, idx) = (g / dpb, g % dpb);
            if mg >= first_meta && (idx == 0 || idx == 1 || idx == dpb - 1) {
                n += 1;
            }
        } else if sup {
            n += self.gdt_blocks + le16(&self.sb, 0xCE) as u64;
        }
        n
    }

    fn gd_csum(&self, g: u64, d: &[u8]) -> u16 {
        if self.csum {
            let c = crc32c(self.seed, &(g as u32).to_le_bytes());
            let c = crc32c(c, &d[..0x1E]);
            let c = crc32c(c, &[0, 0]);
            let c = crc32c(c, &d[0x20..self.dsz]);
            c as u16
        } else if self.gdt_csum {
            let c = crc16(!0, &self.sb[0x68..0x78]);
            let c = crc16(c, &(g as u32).to_le_bytes());
            let c = crc16(c, &d[..0x1E]);
            if self.incompat & IN_64BIT != 0 && self.dsz > 0x20 { crc16(c, &d[0x20..self.dsz]) } else { c }
        } else {
            le16(d, 0x1E)
        }
    }

    fn gd(&mut self, g: u64) -> Result<Gd, Error> {
        if g >= self.groups {
            return Err(Error::Io);
        }
        let (b, o) = self.gd_loc(g);
        let wide = self.dsz >= 64;
        let d = &self.get(b)?[o..];
        let hi32 = |lo: usize, hi: usize| le32(d, lo) as u64 | if wide { (le32(d, hi) as u64) << 32 } else { 0 };
        let hi16 = |lo: usize, hi: usize| le16(d, lo) as u32 | if wide { (le16(d, hi) as u32) << 16 } else { 0 };
        Ok(Gd {
            block_bitmap: hi32(0x00, 0x20),
            inode_bitmap: hi32(0x04, 0x24),
            inode_table: hi32(0x08, 0x28),
            free_blocks: hi16(0x0C, 0x2C),
            free_inodes: hi16(0x0E, 0x2E),
            used_dirs: hi16(0x10, 0x30),
            flags: le16(d, 0x12),
            itable_unused: hi16(0x1C, 0x32),
        })
    }

    fn put_gd(&mut self, g: u64, gd: &Gd) -> Result<(), Error> {
        let (b, o) = self.gd_loc(g);
        let dsz = self.dsz;
        let mut d = self.get(b)?[o..o + dsz].to_vec();
        let wide = dsz >= 64;
        put16(&mut d, 0x0C, gd.free_blocks as u16);
        put16(&mut d, 0x0E, gd.free_inodes as u16);
        put16(&mut d, 0x10, gd.used_dirs as u16);
        put16(&mut d, 0x12, gd.flags);
        put16(&mut d, 0x1C, gd.itable_unused as u16);
        if wide {
            put16(&mut d, 0x2C, (gd.free_blocks >> 16) as u16);
            put16(&mut d, 0x2E, (gd.free_inodes >> 16) as u16);
            put16(&mut d, 0x30, (gd.used_dirs >> 16) as u16);
            put16(&mut d, 0x32, (gd.itable_unused >> 16) as u16);
        }
        let c = self.gd_csum(g, &d);
        put16(&mut d, 0x1E, c);
        self.put(b, |blk| blk[o..o + dsz].copy_from_slice(&d))
    }

    fn dev_read(&self, b: u64, buf: &mut [u8]) -> Result<(), Error> {
        let n = (buf.len() / self.bs) as u64;
        if buf.is_empty() || !buf.len().is_multiple_of(self.bs) || b.checked_add(n).is_none_or(|e| e > self.total) {
            return Err(Error::Io);
        }
        let mut done = 0;
        while done < buf.len() {
            let k = (buf.len() - done).min(MAX_IO);
            let lba = self.start + (b + (done / self.bs) as u64) * self.spb;
            self.dev.read(lba, &mut buf[done..done + k]).map_err(io)?;
            done += k;
        }
        for (&ob, data) in self.overlay.range(b..b + n) {
            let o = (ob - b) as usize * self.bs;
            buf[o..o + self.bs].copy_from_slice(data);
        }
        Ok(())
    }

    fn dev_write(&self, b: u64, buf: &[u8]) -> Result<(), Error> {
        let n = (buf.len() / self.bs) as u64;
        if buf.is_empty() || !buf.len().is_multiple_of(self.bs) || b.checked_add(n).is_none_or(|e| e > self.total) || b < self.first_data && self.sb_blk != b {
            return Err(Error::Io);
        }
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let mut done = 0;
        while done < buf.len() {
            let k = (buf.len() - done).min(MAX_IO);
            let lba = self.start + (b + (done / self.bs) as u64) * self.spb;
            self.dev.write(lba, &buf[done..done + k]).map_err(io)?;
            done += k;
        }
        Ok(())
    }

    fn write_runs(&self, blocks: &[(u64, &[u8])]) -> Result<(), Error> {
        let mut i = 0;
        let mut buf = Vec::new();
        while i < blocks.len() {
            let first = blocks[i].0;
            buf.clear();
            buf.extend_from_slice(blocks[i].1);
            let mut j = i + 1;
            while j < blocks.len() && blocks[j].0 == first + (j - i) as u64 && buf.len() < MAX_IO {
                buf.extend_from_slice(blocks[j].1);
                j += 1;
            }
            self.dev_write(first, &buf)?;
            i = j;
        }
        Ok(())
    }

    fn flush(&self) -> Result<(), Error> {
        self.dev.flush().map_err(io)
    }

    fn load(&mut self, b: u64) -> Result<(), Error> {
        self.tick += 1;
        if let Some(e) = self.cache.get_mut(&b) {
            e.used = self.tick;
            return Ok(());
        }
        let mut data = vec![0u8; self.bs];
        self.dev_read(b, &mut data)?;
        self.trim();
        self.cache.insert(b, Buf { data, dirty: false, pin: false, ok: false, used: self.tick });
        Ok(())
    }

    fn get(&mut self, b: u64) -> Result<&[u8], Error> {
        self.load(b)?;
        self.cache.get(&b).map(|e| e.data.as_slice()).ok_or(Error::Io)
    }

    fn checked(&mut self, b: u64, verify: impl FnOnce(&[u8]) -> bool) -> Result<&[u8], Error> {
        self.load(b)?;
        let e = self.cache.get_mut(&b).ok_or(Error::Io)?;
        if !e.ok {
            if !verify(&e.data) {
                return Err(Error::Io);
            }
            e.ok = true;
        }
        Ok(&e.data)
    }

    fn save(&mut self, b: u64) {
        let Some(u) = self.undo.as_mut() else { return };
        if u.blocks.contains_key(&b) {
            return;
        }
        let prev = self.cache.get(&b).map(|e| (e.data.clone(), e.dirty));
        u.blocks.insert(b, prev);
    }

    fn put<R>(&mut self, b: u64, f: impl FnOnce(&mut [u8]) -> R) -> Result<R, Error> {
        self.load(b)?;
        self.save(b);
        let e = self.cache.get_mut(&b).ok_or(Error::Io)?;
        e.dirty = true;
        e.ok = false;
        Ok(f(&mut e.data))
    }

    fn fresh(&mut self, b: u64, data: Vec<u8>) {
        self.save(b);
        self.tick += 1;
        let tick = self.tick;
        if let Some(e) = self.cache.get_mut(&b) {
            if e.data != data {
                e.data = data;
                e.dirty = true;
                e.ok = false;
            }
            e.used = tick;
            return;
        }
        self.trim();
        self.cache.insert(b, Buf { data, dirty: true, pin: false, ok: false, used: tick });
    }

    fn trim(&mut self) {
        if self.cache.len() < CACHE_MAX {
            return;
        }
        let mut clean: Vec<(u64, u64)> = self.cache.iter().filter(|(_, e)| !e.dirty && !e.pin).map(|(&b, e)| (e.used, b)).collect();
        clean.sort_unstable();
        for &(_, b) in clean.iter().take(CACHE_MAX / 4) {
            self.cache.remove(&b);
        }
    }

    fn dirty_blocks(&self) -> usize {
        self.cache.values().filter(|e| e.dirty).count()
    }

    fn rollback(&mut self) {
        let Some(u) = self.undo.take() else { return };
        for (b, prev) in u.blocks {
            match prev {
                Some((data, dirty)) => {
                    let tick = self.tick;
                    let e = self.cache.entry(b).or_insert(Buf { data: Vec::new(), dirty: false, pin: false, ok: false, used: tick });
                    e.data = data;
                    e.dirty = dirty;
                    e.ok = false;
                }
                None => {
                    self.cache.remove(&b);
                }
            }
        }
        self.sb = u.sb;
        self.sb_dirty = u.sb_dirty;
        self.freed.truncate(u.freed);
    }

    fn writable(&self) -> Result<(), Error> {
        if self.read_only || self.failed.is_some() { Err(Error::ReadOnly) } else { Ok(()) }
    }

    fn dirty_limit(&self) -> usize {
        match &self.journal {
            Some(j) => (j.capacity(self) / 2).clamp(64, 4096),
            None => 4096,
        }
    }

    fn op<R>(&mut self, f: impl FnOnce(&mut Self) -> Result<R, Error>) -> Result<R, Error> {
        self.writable()?;
        if self.dirty_blocks() > self.dirty_limit() {
            self.commit()?;
        }
        self.undo = Some(Undo { blocks: BTreeMap::new(), sb: self.sb.clone(), sb_dirty: self.sb_dirty, freed: self.freed.len() });
        let r = f(self);
        if r.is_err() {
            self.rollback();
        }
        self.undo = None;
        self.last_change = timer::now();
        r
    }

    fn iseed(&self, ino: u64, generation: u32) -> u32 {
        crc32c(crc32c(self.seed, &(ino as u32).to_le_bytes()), &generation.to_le_bytes())
    }

    fn inode_csum(&self, ino: u64, raw: &[u8]) -> (u32, bool) {
        let mut c = self.iseed(ino, le32(raw, 0x64));
        let hi = raw.len() > 128 && le16(raw, 0x80) >= 4;
        c = crc32c(c, &raw[..0x7C]);
        c = crc32c(c, &[0, 0]);
        if hi {
            c = crc32c(c, &raw[0x7E..0x82]);
            c = crc32c(c, &[0, 0]);
            c = crc32c(c, &raw[0x84..]);
        } else {
            c = crc32c(c, &raw[0x7E..]);
        }
        (c, hi)
    }

    fn iloc(&mut self, ino: u64) -> Result<(u64, usize), Error> {
        if ino == 0 || ino > self.inodes {
            return Err(Error::NotFound);
        }
        let g = (ino - 1) / self.ipg;
        let off = (ino - 1) % self.ipg * self.isz as u64;
        let d = self.gd(g)?;
        Ok((d.inode_table + off / self.bsu, (off % self.bsu) as usize))
    }

    fn inode_raw(&mut self, ino: u64) -> Result<Inode, Error> {
        let (b, o) = self.iloc(ino)?;
        let isz = self.isz;
        Ok(Inode { raw: self.get(b)?[o..o + isz].to_vec() })
    }

    fn inode(&mut self, ino: u64) -> Result<Inode, Error> {
        let n = self.inode_raw(ino)?;
        if (n.links() == 0 && !self.kept.contains(&ino)) || n.mode() == 0 {
            return Err(Error::NotFound);
        }
        if self.csum {
            let (c, hi) = self.inode_csum(ino, &n.raw);
            let stored = le16(&n.raw, 0x7C) as u32 | if hi { (le16(&n.raw, 0x82) as u32) << 16 } else { 0 };
            if stored != if hi { c } else { c & 0xFFFF } {
                self.damage(format!("the checksum of inode {ino} is wrong"));
                return Err(Error::Io);
            }
        }
        Ok(n)
    }

    fn set_inode(&mut self, ino: u64, n: &mut Inode) -> Result<(), Error> {
        if self.csum {
            let (c, hi) = self.inode_csum(ino, &n.raw);
            put16(&mut n.raw, 0x7C, c as u16);
            if hi {
                put16(&mut n.raw, 0x82, (c >> 16) as u16);
            }
        }
        let (b, o) = self.iloc(ino)?;
        let isz = self.isz;
        self.put(b, |d| d[o..o + isz].copy_from_slice(&n.raw))
    }

    fn damage(&mut self, text: String) {
        if self.last_check.is_none() {
            say!("ext4: {text}");
            self.last_check = Some(format!("damaged: {text}"));
        }
    }

    fn huge(&self) -> bool {
        self.ro_compat & RO_HUGE_FILE != 0
    }

    fn add_blocks(&self, n: &mut Inode, delta: i64) {
        let unit = if n.flags() & FL_HUGE != 0 { 1 } else { self.bsu / 512 } as i64;
        let cur = n.sectors(self.huge()) as i64;
        let v = (cur + delta * unit).max(0) as u64;
        put32(&mut n.raw, 0x1C, v as u32);
        if self.huge() {
            put16(&mut n.raw, 0x74, (v >> 32) as u16);
        }
    }

    fn block_bitmap(&mut self, g: u64) -> Result<u64, Error> {
        let mut d = self.gd(g)?;
        if d.flags & BG_BLOCK_UNINIT == 0 || !(self.csum || self.gdt_csum) {
            return Ok(d.block_bitmap);
        }
        let mut bm = vec![0u8; self.bs];
        let gs = self.group_first(g);
        let len = self.group_len(g);
        let mut mark = |b: u64, n: u64| {
            for x in b..b + n {
                if x >= gs && x < gs + len {
                    let i = (x - gs) as usize;
                    bm[i / 8] |= 1 << (i % 8);
                }
            }
        };
        mark(gs, self.super_span(g));
        let itb = (self.ipg * self.isz as u64).div_ceil(self.bsu);
        for h in 0..self.groups {
            let o = self.gd(h)?;
            mark(o.block_bitmap, 1);
            mark(o.inode_bitmap, 1);
            mark(o.inode_table, itb);
        }
        for i in len as usize..self.bs * 8 {
            bm[i / 8] |= 1 << (i % 8);
        }
        self.fresh(d.block_bitmap, bm);
        d.flags &= !BG_BLOCK_UNINIT;
        self.put_gd(g, &d)?;
        self.bm_dirty.insert((g, true));
        Ok(d.block_bitmap)
    }

    fn alloc(&mut self, goal: u64, want: u64) -> Result<(u64, u64), Error> {
        if want == 0 {
            return Err(Error::Io);
        }
        let goal = if goal < self.first_data || goal >= self.total { self.first_data } else { goal };
        let g0 = self.group_of(goal);
        for k in 0..=self.groups {
            let g = (g0 + k) % self.groups;
            let d = self.gd(g)?;
            if d.free_blocks == 0 {
                continue;
            }
            let from = if k == 0 { goal - self.group_first(g) } else { 0 } as usize;
            let limit = self.group_len(g) as usize;
            let bb = self.block_bitmap(g)?;
            let found = {
                let bm = self.get(bb)?;
                find_run(bm, from, limit, want as usize)
            };
            let Some((at, n)) = found else { continue };
            self.put(bb, |bm| {
                for i in at..at + n {
                    bm[i / 8] |= 1 << (i % 8);
                }
            })?;
            let mut d = self.gd(g)?;
            d.free_blocks = d.free_blocks.saturating_sub(n as u32);
            self.put_gd(g, &d)?;
            let free = self.free_blocks().saturating_sub(n as u64);
            self.set_free_blocks(free);
            self.bm_dirty.insert((g, true));
            return Ok((self.group_first(g) + at as u64, n as u64));
        }
        Err(Error::NoSpace)
    }

    fn alloc_meta(&mut self, goal: u64) -> Result<u64, Error> {
        Ok(self.alloc(goal, 1)?.0)
    }

    fn free(&mut self, start: u64, len: u64) {
        if len == 0 {
            return;
        }
        let n = self.freed.len();
        let mergeable = self.undo.as_ref().is_none_or(|u| u.freed < n);
        if let Some(last) = self.freed.last_mut()
            && last.0 + last.1 == start
            && mergeable
        {
            last.1 += len;
            return;
        }
        self.freed.push((start, len));
    }

    fn release(&mut self, start: u64, len: u64) -> Result<(), Error> {
        let mut b = start;
        let end = start + len;
        while b < end {
            if b < self.first_data || b >= self.total {
                return Err(Error::Io);
            }
            let g = self.group_of(b);
            let gs = self.group_first(g);
            let stop = end.min(gs + self.group_len(g));
            let bb = self.block_bitmap(g)?;
            let (a, z) = ((b - gs) as usize, (stop - gs) as usize);
            let cleared = self.put(bb, |bm| {
                let mut n = 0;
                for i in a..z {
                    if bm[i / 8] & (1 << (i % 8)) != 0 {
                        bm[i / 8] &= !(1 << (i % 8));
                        n += 1;
                    }
                }
                n
            })?;
            let mut d = self.gd(g)?;
            d.free_blocks += cleared;
            self.put_gd(g, &d)?;
            let free = self.free_blocks() + cleared as u64;
            self.set_free_blocks(free);
            self.bm_dirty.insert((g, true));
            let gone: Vec<u64> = self.cache.range(b..stop).filter(|(_, e)| !e.pin).map(|(&k, _)| k).collect();
            for k in gone {
                self.cache.remove(&k);
            }
            b = stop;
        }
        Ok(())
    }

    fn inode_bitmap(&mut self, g: u64) -> Result<u64, Error> {
        let mut d = self.gd(g)?;
        if d.flags & BG_INODE_UNINIT == 0 || !(self.csum || self.gdt_csum) {
            return Ok(d.inode_bitmap);
        }
        let mut bm = vec![0u8; self.bs];
        for i in self.ipg as usize..self.bs * 8 {
            bm[i / 8] |= 1 << (i % 8);
        }
        self.fresh(d.inode_bitmap, bm);
        d.flags &= !BG_INODE_UNINIT;
        self.put_gd(g, &d)?;
        self.bm_dirty.insert((g, false));
        Ok(d.inode_bitmap)
    }

    fn new_ino(&mut self, parent: u64, dir: bool) -> Result<u64, Error> {
        let pg = (parent.max(1) - 1) / self.ipg;
        let start = if dir {
            let mut best = (pg, 0u32);
            for g in 0..self.groups {
                let d = self.gd(g)?;
                if d.free_inodes > best.1 {
                    best = (g, d.free_inodes);
                }
            }
            best.0
        } else {
            pg
        };
        for k in 0..self.groups {
            let g = (start + k) % self.groups;
            let d = self.gd(g)?;
            if d.free_inodes == 0 {
                continue;
            }
            let ib = self.inode_bitmap(g)?;
            let lo = if g == 0 { self.first_ino.saturating_sub(1) as usize } else { 0 };
            let ipg = self.ipg as usize;
            let found = find_run(self.get(ib)?, lo, ipg, 1);
            let Some((idx, _)) = found else { continue };
            self.put(ib, |bm| bm[idx / 8] |= 1 << (idx % 8))?;
            let mut d = self.gd(g)?;
            d.free_inodes -= 1;
            if dir {
                d.used_dirs += 1;
            }
            if (self.csum || self.gdt_csum) && idx as u64 >= self.ipg - d.itable_unused as u64 {
                d.itable_unused = (self.ipg - idx as u64 - 1) as u32;
            }
            self.put_gd(g, &d)?;
            let free = self.s32(SB_FREE_INODES).saturating_sub(1);
            self.set_s32(SB_FREE_INODES, free);
            self.bm_dirty.insert((g, false));
            return Ok(g * self.ipg + idx as u64 + 1);
        }
        Err(Error::NoSpace)
    }

    fn free_ino(&mut self, ino: u64, dir: bool) -> Result<(), Error> {
        let g = (ino - 1) / self.ipg;
        let idx = ((ino - 1) % self.ipg) as usize;
        let ib = self.inode_bitmap(g)?;
        let was = self.put(ib, |bm| {
            let was = bm[idx / 8] & (1 << (idx % 8)) != 0;
            bm[idx / 8] &= !(1 << (idx % 8));
            was
        })?;
        if !was {
            return Ok(());
        }
        let mut d = self.gd(g)?;
        d.free_inodes += 1;
        if dir {
            d.used_dirs = d.used_dirs.saturating_sub(1);
        }
        self.put_gd(g, &d)?;
        let free = self.s32(SB_FREE_INODES) + 1;
        self.set_s32(SB_FREE_INODES, free);
        self.bm_dirty.insert((g, false));
        Ok(())
    }

    fn make_inode(&mut self, parent: u64, pn: &Inode, mode: u32, uid: u32, gid: u32) -> Result<(u64, Inode), Error> {
        let dir = mode & S_IFMT == S_IFDIR;
        let ino = self.new_ino(parent, dir)?;
        let mut n = Inode { raw: vec![0u8; self.isz] };
        put16(&mut n.raw, 0, mode as u16);
        n.set_owner(uid, gid);
        if self.isz > 128 {
            let want = (le16(&self.sb, 0x15E) as usize).max(32).min(self.isz - 128);
            put16(&mut n.raw, 0x80, want as u16);
        }
        self.salt = self.salt.wrapping_mul(0x0019_660D).wrapping_add(0x3C6E_F35F ^ timer::now() as u32);
        put32(&mut n.raw, 0x64, self.salt);
        let now = now_ns();
        n.set_time(0x08, 0x8C, now);
        n.touch(now);
        if n.has(0x90) {
            n.set_time(0x90, 0x94, now);
        }
        let mut flags = 0;
        if pn.flags() & FL_PROJINHERIT != 0 && n.has(0x9C) && pn.has(0x9C) {
            flags |= FL_PROJINHERIT;
            put32(&mut n.raw, 0x9C, le32(&pn.raw, 0x9C));
        }
        if self.incompat & IN_EXTENTS != 0 && matches!(mode & S_IFMT, S_IFREG | S_IFDIR) {
            flags |= FL_EXTENTS;
            map::empty_root(n.iblock_mut());
        }
        n.set_flags(flags);
        Ok((ino, n))
    }

    fn drop_inode(&mut self, ino: u64, n: &mut Inode) -> Result<(), Error> {
        let dir = n.is_dir();
        if !n.fast_link() && n.flags() & FL_INLINE == 0 {
            self.map_cut(ino, n, 0)?;
        }
        let acl = n.acl();
        if acl != 0 {
            self.drop_xattr_block(acl)?;
            n.set_acl(0);
            self.add_blocks(n, -1);
        }
        n.set_links(0);
        n.set_size(0);
        put32(&mut n.raw, 0x14, (now_ns() / 1_000_000_000).max(1) as u32);
        if n.flags() & FL_EXTENTS != 0 {
            map::empty_root(n.iblock_mut());
        } else {
            n.iblock_mut().fill(0);
        }
        put32(&mut n.raw, 0x1C, 0);
        put16(&mut n.raw, 0x74, 0);
        self.set_inode(ino, n)?;
        self.free_ino(ino, dir)
    }

    fn drop_xattr_block(&mut self, b: u64) -> Result<(), Error> {
        if b < self.first_data || b >= self.total {
            return Err(Error::Io);
        }
        let blk = self.get(b)?.to_vec();
        if le32(&blk, 0) != 0xEA02_0000 {
            return Err(Error::Io);
        }
        let refs = le32(&blk, 4);
        if refs > 1 {
            let csum = self.csum;
            let seed = self.seed;
            self.put(b, |d| {
                put32(d, 4, refs - 1);
                if csum {
                    put32(d, 0x10, 0);
                    let c = crc32c(crc32c(seed, &b.to_le_bytes()), d);
                    put32(d, 0x10, c);
                }
            })?;
        } else {
            self.free(b, 1);
        }
        Ok(())
    }

    fn finalize(&mut self) -> Result<(), Error> {
        let freed = core::mem::take(&mut self.freed);
        for (s, n) in freed {
            self.release(s, n)?;
        }
        let dirty: Vec<(u64, bool)> = core::mem::take(&mut self.bm_dirty).into_iter().collect();
        if self.csum {
            for (g, blocks) in dirty {
                let mut d = self.gd(g)?;
                let (b, len, lo, hi) = if blocks { (d.block_bitmap, self.bpg as usize / 8, 0x18, 0x38) } else { (d.inode_bitmap, self.ipg as usize / 8, 0x1A, 0x3A) };
                let c = crc32c(self.seed, &self.get(b)?[..len]);
                let (gb, o) = self.gd_loc(g);
                let wide = self.dsz >= 64;
                self.put(gb, |blk| {
                    put16(blk, o + lo, c as u16);
                    if wide {
                        put16(blk, o + hi, (c >> 16) as u16);
                    }
                })?;
                d = self.gd(g)?;
                self.put_gd(g, &d)?;
            }
        }
        if !self.counted {
            self.counted = true;
            let n = le16(&self.sb, SB_MNT_COUNT).wrapping_add(1);
            put16(&mut self.sb, SB_MNT_COUNT, n);
            self.set_s32(SB_MTIME, clock::now() as u32);
        }
        if self.sb_dirty {
            self.set_s32(SB_WTIME, clock::now() as u32);
            if self.csum {
                let c = crc32c(!0, &self.sb[..SB_CSUM]);
                put32(&mut self.sb, SB_CSUM, c);
            }
            let (b, o) = (self.sb_blk, self.sb_off);
            let sb = self.sb.clone();
            self.put(b, |d| d[o..o + 1024].copy_from_slice(&sb))?;
            self.sb_dirty = false;
        }
        Ok(())
    }

    fn sb_block_with(&self, flag: u32, set: bool, state: Option<u16>) -> Vec<u8> {
        let mut blk = self.cache.get(&self.sb_blk).map(|e| e.data.clone()).unwrap_or_else(|| vec![0u8; self.bs]);
        let o = self.sb_off;
        let mut sb = self.sb.clone();
        let v = le32(&sb, SB_INCOMPAT);
        put32(&mut sb, SB_INCOMPAT, if set { v | flag } else { v & !flag });
        if let Some(s) = state {
            put16(&mut sb, SB_STATE, s);
        }
        if self.csum {
            let c = crc32c(!0, &sb[..SB_CSUM]);
            put32(&mut sb, SB_CSUM, c);
        }
        blk[o..o + 1024].copy_from_slice(&sb);
        blk
    }

    pub fn commit(&mut self) -> Result<(), Error> {
        if self.failed.is_some() {
            return Err(Error::Io);
        }
        if self.read_only {
            return Ok(());
        }
        if !self.sb_dirty && self.freed.is_empty() && self.bm_dirty.is_empty() && !self.cache.values().any(|e| e.dirty) {
            return Ok(());
        }
        self.finalize()?;
        let dirty: Vec<u64> = self.cache.iter().filter(|(_, e)| e.dirty).map(|(&b, _)| b).collect();
        let fits = self.journal.as_ref().is_some_and(|j| j.fits(self, dirty.len()));
        let r = if fits { self.commit_journal(&dirty) } else { self.commit_direct(&dirty) };
        if let Err(e) = r {
            let text = format!("writing to the disk failed ({})", e.text());
            say!("ext4: {text}");
            self.failed = Some(text);
            return Err(e);
        }
        for b in dirty {
            if let Some(e) = self.cache.get_mut(&b) {
                e.dirty = false;
            }
        }
        Ok(())
    }

    fn commit_direct(&mut self, dirty: &[u64]) -> Result<(), Error> {
        let state = le16(&self.sb, SB_STATE);
        if !self.unclean {
            let blk = self.sb_block_with(0, false, Some(state & !VALID_FS));
            self.dev_write(self.sb_blk, &blk)?;
            self.flush()?;
            self.unclean = true;
        }
        let blocks: Vec<(u64, &[u8])> = dirty.iter().filter(|&&b| b != self.sb_blk).filter_map(|b| self.cache.get(b).map(|e| (*b, e.data.as_slice()))).collect();
        self.write_runs(&blocks)?;
        self.flush()?;
        let blk = self.sb_block_with(0, false, Some(state | VALID_FS));
        self.dev_write(self.sb_blk, &blk)?;
        self.flush()?;
        self.unclean = false;
        Ok(())
    }

    fn commit_journal(&mut self, dirty: &[u64]) -> Result<(), Error> {
        let Some(mut j) = self.journal.take() else { return Err(Error::Io) };
        let sb_blk = self.sb_blk;
        let busy = self.sb_block_with(IN_RECOVER, true, None);
        let idle = self.sb_block_with(IN_RECOVER, false, None);
        if let Some(e) = self.cache.get_mut(&sb_blk) {
            e.data.clone_from(&busy);
        }
        let r = (|| {
            self.dev_write(sb_blk, &busy)?;
            j.write(self, dirty)?;
            self.flush()?;
            j.mark(self, true)?;
            self.flush()?;
            let blocks: Vec<(u64, &[u8])> = dirty.iter().filter_map(|b| self.cache.get(b).map(|e| (*b, e.data.as_slice()))).collect();
            self.write_runs(&blocks)?;
            self.flush()?;
            j.mark(self, false)?;
            self.flush()?;
            self.dev_write(sb_blk, &idle)?;
            self.flush()
        })();
        if let Some(e) = self.cache.get_mut(&sb_blk) {
            e.data = idle;
        }
        self.journal = Some(j);
        r
    }

    fn orphans(&mut self, why: &mut Vec<String>) -> Result<(), Error> {
        if self.ro_compat & RO_ORPHAN_PRESENT != 0 {
            match self.orphan_file_empty() {
                Ok(true) => {
                    self.ro_compat &= !RO_ORPHAN_PRESENT;
                    let v = self.ro_compat;
                    self.set_s32(SB_RO_COMPAT, v);
                }
                _ => {
                    why.push(String::from("files deleted while open still wait in its orphan file; mount it on Linux once"));
                    return Ok(());
                }
            }
        }
        let mut ino = self.s32(SB_LAST_ORPHAN) as u64;
        if ino == 0 {
            return Ok(());
        }
        let mut done = 0;
        let mut seen = BTreeSet::new();
        let r = self.op(|fs| {
            while ino != 0 && seen.insert(ino) {
                let mut n = fs.inode_raw(ino)?;
                let next = le32(&n.raw, 0x14) as u64;
                if n.mode() != 0 {
                    put32(&mut n.raw, 0x14, 0);
                    if n.links() == 0 {
                        fs.drop_inode(ino, &mut n)?;
                    } else {
                        let size = n.size();
                        if !n.fast_link() && n.flags() & FL_INLINE == 0 {
                            fs.map_cut(ino, &mut n, size.div_ceil(fs.bsu))?;
                        }
                        fs.set_inode(ino, &mut n)?;
                    }
                }
                ino = if next > fs.inodes { 0 } else { next };
                done += 1;
            }
            fs.set_s32(SB_LAST_ORPHAN, 0);
            Ok(())
        });
        match r {
            Ok(()) => {
                say!("ext4: cleaned up {done} deleted files that were still open when the volume was last used");
                self.commit()
            }
            Err(e) => {
                why.push(format!("its list of files deleted while open could not be cleaned up ({})", e.text()));
                Ok(())
            }
        }
    }

    fn orphan_file_empty(&mut self) -> Result<bool, Error> {
        let ino = self.s32(0x280) as u64;
        if ino == 0 {
            return Ok(true);
        }
        let n = self.inode(ino)?;
        let blocks = n.size() / self.bsu;
        for l in 0..blocks {
            if let map::Run::Data(p, _) = self.lookup_blk(ino, &n, l)? {
                let b = self.get(p)?;
                let end = b.len() - 8;
                if b[..end].iter().any(|&x| x != 0) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    fn open_journal(&mut self, ro: bool, why: &mut Vec<String>) -> Result<(), Error> {
        let jino = self.s32(0xE0) as u64;
        let recover = self.incompat & IN_RECOVER != 0;
        if jino == 0 {
            why.push(String::from("it keeps its journal on another device"));
            return Ok(());
        }
        let mut j = match jbd::Journal::open(self, jino) {
            Ok(j) => j,
            Err(e) => {
                if recover {
                    why.push(format!("its journal needs recovery but {e}"));
                } else {
                    say!("ext4: {e}; changes are written without the journal");
                }
                return Ok(());
            }
        };
        if !recover {
            if j.busy() {
                why.push(String::from("its journal holds changes but is not marked for recovery; check it with e2fsck"));
                return Ok(());
            }
            if !j.can_write() {
                say!("ext4: the journal uses features Bramble cannot write; changes are written without it");
                return Ok(());
            }
            self.journal = Some(j);
            return Ok(());
        }
        let (blocks, next) = match j.replay(self) {
            Ok(r) => r,
            Err(e) => {
                why.push(format!("its journal could not be replayed ({e})"));
                return Ok(());
            }
        };
        let n = blocks.len();
        if ro {
            if blocks.values().map(|v| v.len()).sum::<usize>() > 64 << 20 {
                why.push(String::from("its journal needs recovery and is too large to replay in memory"));
                return Ok(());
            }
            self.overlay = blocks;
            self.pin_meta()?;
            self.incompat &= !IN_RECOVER;
            say!("ext4: replayed {n} journal blocks in memory; the disk is left as it was");
            return Ok(());
        }
        self.read_only = false;
        let list: Vec<(u64, &[u8])> = blocks.iter().map(|(&b, d)| (b, d.as_slice())).collect();
        let written = self.write_runs(&list).and_then(|_| self.flush()).and_then(|_| j.reset(self, next)).and_then(|_| self.flush());
        if let Err(e) = written {
            self.read_only = true;
            why.push(format!("replaying its journal failed ({})", e.text()));
            return Ok(());
        }
        self.pin_meta()?;
        self.incompat = le32(&self.sb, SB_INCOMPAT) & !IN_RECOVER;
        let v = self.incompat;
        self.set_s32(SB_INCOMPAT, v);
        let state = le16(&self.sb, SB_STATE) | VALID_FS;
        put16(&mut self.sb, SB_STATE, state);
        let blk = self.sb_block_with(0, false, None);
        let wrote = self.dev_write(self.sb_blk, &blk).and_then(|_| self.flush());
        self.read_only = true;
        if let Err(e) = wrote {
            why.push(format!("replaying its journal failed ({})", e.text()));
            return Ok(());
        }
        self.sb_dirty = false;
        self.pin_meta()?;
        say!("ext4: replayed {n} blocks from the journal");
        if !j.can_write() {
            say!("ext4: the journal uses features Bramble cannot write; changes are written without it");
            return Ok(());
        }
        self.journal = Some(j);
        Ok(())
    }

    fn posix(&self, ino: u64, n: &Inode) -> Posix {
        Posix {
            mode: n.mode(),
            uid: n.uid(),
            gid: n.gid(),
            nlink: n.links(),
            ino,
            atime_ns: n.atime(),
            mtime_ns: n.mtime(),
            ctime_ns: n.ctime(),
            rdev: if matches!(n.kind(), S_IFCHR | S_IFBLK) { n.rdev() } else { 0 },
        }
    }

    fn dir_inode(&mut self, ino: u64) -> Result<Inode, Error> {
        let n = self.inode(ino)?;
        if !n.is_dir() {
            return Err(Error::NotDirectory);
        }
        Ok(n)
    }

    fn mutable(n: &Inode) -> Result<(), Error> {
        if n.flags() & (FL_IMMUTABLE | FL_APPEND) != 0 { Err(Error::Permission) } else { Ok(()) }
    }

    fn read_at(&mut self, ino: u64, off: u64, buf: &mut [u8]) -> Result<usize, Error> {
        let n = self.inode(ino)?;
        if n.is_dir() {
            return Err(Error::IsDirectory);
        }
        let size = n.size();
        if off >= size || buf.is_empty() {
            return Ok(0);
        }
        let want = ((size - off).min(buf.len() as u64)) as usize;
        let buf = &mut buf[..want];
        if n.flags() & FL_INLINE != 0 {
            let data = self.inline_data(ino, &n)?;
            for (i, b) in buf.iter_mut().enumerate() {
                *b = data.get(off as usize + i).copied().unwrap_or(0);
            }
            return Ok(want);
        }
        if n.fast_link() {
            for (i, b) in buf.iter_mut().enumerate() {
                *b = n.iblock().get(off as usize + i).copied().unwrap_or(0);
            }
            return Ok(want);
        }
        let bsu = self.bsu;
        let mut done = 0usize;
        let mut tmp = Vec::new();
        while done < want {
            let pos = off + done as u64;
            let lblk = pos / bsu;
            let inner = (pos % bsu) as usize;
            let left = want - done;
            let blocks_needed = (inner + left).div_ceil(self.bs) as u64;
            match self.lookup_blk(ino, &n, lblk)? {
                map::Run::Data(p, cnt) => {
                    let cnt = cnt.min(blocks_needed).min((MAX_IO / self.bs) as u64);
                    if inner == 0 && left >= self.bs {
                        let whole = (cnt as usize).min(left / self.bs);
                        self.dev_read(p, &mut buf[done..done + whole * self.bs])?;
                        done += whole * self.bs;
                    } else {
                        tmp.resize(self.bs, 0);
                        self.dev_read(p, &mut tmp)?;
                        let k = (self.bs - inner).min(left);
                        buf[done..done + k].copy_from_slice(&tmp[inner..inner + k]);
                        done += k;
                    }
                }
                map::Run::Zero(_, cnt) | map::Run::Hole(cnt) => {
                    let span = (cnt.min(blocks_needed) * bsu - inner as u64).min(left as u64) as usize;
                    buf[done..done + span].fill(0);
                    done += span;
                }
            }
        }
        Ok(want)
    }

    fn write_at(&mut self, ino: u64, off: u64, data: &[u8]) -> Result<usize, Error> {
        let mut n = self.inode(ino)?;
        if n.is_dir() {
            return Err(Error::IsDirectory);
        }
        Self::mutable(&n)?;
        if n.flags() & FL_INLINE != 0 {
            return Err(Error::Unsupported);
        }
        let data = &data[..data.len().min(MAX_WRITE)];
        if data.is_empty() {
            return Ok(0);
        }
        let end = off.checked_add(data.len() as u64).ok_or(Error::TooBig)?;
        let max = if n.flags() & FL_EXTENTS != 0 { (1u64 << 32) * self.bsu } else { map::ind_limit(self.bsu) * self.bsu };
        if end > max {
            return Err(Error::TooBig);
        }
        let bsu = self.bsu;
        let bs = self.bs;
        let mut done = 0usize;
        let mut tmp = vec![0u8; bs];
        while done < data.len() {
            let pos = off + done as u64;
            let lblk = pos / bsu;
            let inner = (pos % bsu) as usize;
            let left = data.len() - done;
            let need = (inner + left).div_ceil(bs) as u64;
            let run = self.lookup_blk(ino, &n, lblk)?;
            let (p, cnt, fresh) = match run {
                map::Run::Data(p, c) => (p, c.min(need), false),
                map::Run::Zero(p, c) => (p, c.min(need), true),
                map::Run::Hole(c) => {
                    let want = c.min(need).min((MAX_IO / bs) as u64);
                    let goal = self.goal(ino, &n, lblk)?;
                    let (p, got) = match self.alloc(goal, want) {
                        Ok(x) => x,
                        Err(e) if done > 0 => {
                            if e == Error::NoSpace {
                                break;
                            }
                            return Err(e);
                        }
                        Err(e) => return Err(e),
                    };
                    (p, got, true)
                }
            };
            let cnt = cnt.min((MAX_IO / bs) as u64);
            let span = ((cnt * bsu) as usize - inner).min(left);
            let mut w = 0;
            let mut b = p;
            if inner != 0 || span < bs {
                let k = (bs - inner).min(span);
                if fresh {
                    tmp.fill(0);
                } else {
                    self.dev_read(b, &mut tmp)?;
                }
                tmp[inner..inner + k].copy_from_slice(&data[done..done + k]);
                self.dev_write(b, &tmp)?;
                w = k;
                b += 1;
            }
            let whole = (span - w) / bs;
            if whole > 0 {
                self.dev_write(b, &data[done + w..done + w + whole * bs])?;
                w += whole * bs;
                b += whole as u64;
            }
            if w < span {
                let rest = span - w;
                if fresh {
                    tmp.fill(0);
                } else {
                    self.dev_read(b, &mut tmp)?;
                }
                tmp[..rest].copy_from_slice(&data[done + w..done + span]);
                self.dev_write(b, &tmp)?;
            }
            let used = (inner + span).div_ceil(bs) as u64;
            match run {
                map::Run::Hole(_) => {
                    if used < cnt {
                        self.free_now(p + used, cnt - used)?;
                    }
                    self.map_add(ino, &mut n, lblk, p, used)?;
                }
                map::Run::Zero(..) => self.map_written(ino, &mut n, lblk, used)?,
                map::Run::Data(..) => {}
            }
            done += span;
        }
        if off + done as u64 > n.size() {
            n.set_size(off + done as u64);
            if n.size() >= 1 << 31 && self.ro_compat & RO_LARGE_FILE == 0 {
                self.ro_compat |= RO_LARGE_FILE;
                let v = self.ro_compat;
                self.set_s32(SB_RO_COMPAT, v);
            }
        }
        n.touch(now_ns());
        self.set_inode(ino, &mut n)?;
        Ok(done)
    }

    fn free_now(&mut self, start: u64, len: u64) -> Result<(), Error> {
        let g = self.group_of(start);
        let gs = self.group_first(g);
        let bb = self.block_bitmap(g)?;
        let a = (start - gs) as usize;
        self.put(bb, |bm| {
            for i in a..a + len as usize {
                bm[i / 8] &= !(1 << (i % 8));
            }
        })?;
        let mut d = self.gd(g)?;
        d.free_blocks += len as u32;
        self.put_gd(g, &d)?;
        let free = self.free_blocks() + len;
        self.set_free_blocks(free);
        Ok(())
    }

    fn goal(&mut self, ino: u64, n: &Inode, lblk: u64) -> Result<u64, Error> {
        if lblk > 0
            && let map::Run::Data(p, _) | map::Run::Zero(p, _) = self.lookup_blk(ino, n, lblk - 1)?
        {
            return Ok(p + 1);
        }
        let g = (ino - 1) / self.ipg;
        Ok(self.group_first(g))
    }

    fn truncate_to(&mut self, ino: u64, size: u64) -> Result<(), Error> {
        let mut n = self.inode(ino)?;
        if n.is_dir() {
            return Err(Error::IsDirectory);
        }
        Self::mutable(&n)?;
        if n.flags() & FL_INLINE != 0 {
            return Err(Error::Unsupported);
        }
        let old = n.size();
        if size < old {
            let keep = size.div_ceil(self.bsu);
            self.map_cut(ino, &mut n, keep)?;
            let inner = (size % self.bsu) as usize;
            if inner != 0
                && let map::Run::Data(p, _) = self.lookup_blk(ino, &n, size / self.bsu)?
            {
                let mut tmp = vec![0u8; self.bs];
                self.dev_read(p, &mut tmp)?;
                tmp[inner..].fill(0);
                self.dev_write(p, &tmp)?;
            }
        } else if size > old && old % self.bsu != 0
            && let map::Run::Data(p, _) = self.lookup_blk(ino, &n, old / self.bsu)?
        {
            let inner = (old % self.bsu) as usize;
            let mut tmp = vec![0u8; self.bs];
            self.dev_read(p, &mut tmp)?;
            if tmp[inner..].iter().any(|&b| b != 0) {
                tmp[inner..].fill(0);
                self.dev_write(p, &tmp)?;
            }
        }
        n.set_size(size);
        n.touch(now_ns());
        self.set_inode(ino, &mut n)
    }

    fn make(&mut self, dir: u64, name: &str, mode: u32, uid: u32, gid: u32) -> Result<u64, Error> {
        if !valid_name(name) {
            return Err(Error::InvalidName);
        }
        let mut dn = self.dir_inode(dir)?;
        Self::mutable(&dn)?;
        if self.find(dir, &dn, name.as_bytes())?.is_some() {
            return Err(Error::Exists);
        }
        let is_dir = mode & S_IFMT == S_IFDIR;
        if is_dir && dn.links() >= MAX_LINKS && self.ro_compat & RO_DIR_NLINK == 0 {
            return Err(Error::TooBig);
        }
        let (ino, mut n) = self.make_inode(dir, &dn, mode, uid, gid)?;
        if is_dir {
            n.set_links(2);
            self.dir_init(ino, &mut n, dir)?;
        } else {
            n.set_links(1);
        }
        self.set_inode(ino, &mut n)?;
        self.dir_add(dir, &mut dn, name.as_bytes(), ino, dir::ftype(mode))?;
        if is_dir {
            let l = dn.links();
            if l != 1 {
                dn.set_links(if l + 1 >= MAX_LINKS { 1 } else { l + 1 });
            }
        }
        dn.touch(now_ns());
        self.set_inode(dir, &mut dn)?;
        Ok(ino)
    }

    fn unlink(&mut self, dir: u64, name: &str) -> Result<(), Error> {
        let mut dn = self.dir_inode(dir)?;
        Self::mutable(&dn)?;
        let (ino, _) = self.find(dir, &dn, name.as_bytes())?.ok_or(Error::NotFound)?;
        let mut n = self.inode(ino)?;
        Self::mutable(&n)?;
        if n.is_dir() {
            if !self.dir_empty(ino, &n)? {
                return Err(Error::NotEmpty);
            }
            self.dir_del(dir, &mut dn, name.as_bytes())?;
            let l = dn.links();
            if l > 2 {
                dn.set_links(l - 1);
            }
            self.drop_inode(ino, &mut n)?;
        } else {
            self.dir_del(dir, &mut dn, name.as_bytes())?;
            let l = n.links().saturating_sub(1);
            if l == 0 {
                self.drop_inode(ino, &mut n)?;
            } else {
                n.set_links(l);
                n.set_ctime(now_ns());
                self.set_inode(ino, &mut n)?;
            }
        }
        dn.touch(now_ns());
        self.set_inode(dir, &mut dn)
    }

    fn unlink_keeping(&mut self, dir: u64, name: &str) -> Result<bool, Error> {
        let mut dn = self.dir_inode(dir)?;
        Self::mutable(&dn)?;
        let (ino, _) = self.find(dir, &dn, name.as_bytes())?.ok_or(Error::NotFound)?;
        let mut n = self.inode(ino)?;
        Self::mutable(&n)?;
        if n.is_dir() {
            return Err(Error::Unsupported);
        }
        self.dir_del(dir, &mut dn, name.as_bytes())?;
        let l = n.links().saturating_sub(1);
        n.set_links(l);
        n.set_ctime(now_ns());
        if l == 0 {
            put32(&mut n.raw, 0x14, self.s32(SB_LAST_ORPHAN));
            self.set_s32(SB_LAST_ORPHAN, ino as u32);
        }
        self.set_inode(ino, &mut n)?;
        dn.touch(now_ns());
        self.set_inode(dir, &mut dn)?;
        if l == 0 {
            self.kept.insert(ino);
        }
        Ok(l == 0)
    }

    fn drop_keeping(&mut self, ino: u64) -> Result<(), Error> {
        let mut prev = 0u64;
        let mut at = self.s32(SB_LAST_ORPHAN) as u64;
        for _ in 0..self.inodes.min(1 << 20) {
            if at == 0 || at > self.inodes {
                break;
            }
            let next = le32(&self.inode_raw(at)?.raw, 0x14);
            if at == ino {
                if prev == 0 {
                    self.set_s32(SB_LAST_ORPHAN, next);
                } else {
                    let mut p = self.inode_raw(prev)?;
                    put32(&mut p.raw, 0x14, next);
                    self.set_inode(prev, &mut p)?;
                }
                break;
            }
            prev = at;
            at = next as u64;
        }
        let mut n = self.inode_raw(ino)?;
        if n.mode() == 0 || n.links() != 0 {
            return Ok(());
        }
        self.drop_inode(ino, &mut n)
    }

    fn is_inside(&mut self, mut dir: u64, ancestor: u64) -> Result<bool, Error> {
        for _ in 0..4096 {
            if dir == ancestor {
                return Ok(true);
            }
            if dir == ROOT {
                return Ok(false);
            }
            let n = self.dir_inode(dir)?;
            dir = self.find(dir, &n, b"..")?.map(|x| x.0).ok_or(Error::Io)?;
        }
        Err(Error::Io)
    }

    fn rename_entry(&mut self, dir: u64, name: &str, to_dir: u64, to_name: &str) -> Result<(), Error> {
        if !valid_name(to_name) {
            return Err(Error::InvalidName);
        }
        let mut dn = self.dir_inode(dir)?;
        Self::mutable(&dn)?;
        let (ino, ft) = self.find(dir, &dn, name.as_bytes())?.ok_or(Error::NotFound)?;
        if dir == to_dir && name == to_name {
            return Ok(());
        }
        let mut n = self.inode(ino)?;
        Self::mutable(&n)?;
        let is_dir = n.is_dir();
        if is_dir && to_dir != dir && self.is_inside(to_dir, ino)? {
            return Err(Error::InvalidName);
        }
        let mut tn = if to_dir == dir { dn.clone() } else { self.dir_inode(to_dir)? };
        Self::mutable(&tn)?;
        if let Some((old, _)) = self.find(to_dir, &tn, to_name.as_bytes())? {
            if old == ino {
                return Ok(());
            }
            let on = self.inode(old)?;
            if on.is_dir() != is_dir {
                return Err(if on.is_dir() { Error::IsDirectory } else { Error::NotDirectory });
            }
            self.unlink(to_dir, to_name)?;
            dn = self.dir_inode(dir)?;
            tn = if to_dir == dir { dn.clone() } else { self.dir_inode(to_dir)? };
        }
        if is_dir && to_dir != dir && tn.links() >= MAX_LINKS && self.ro_compat & RO_DIR_NLINK == 0 {
            return Err(Error::TooBig);
        }
        self.dir_add(to_dir, &mut tn, to_name.as_bytes(), ino, ft)?;
        if to_dir == dir {
            dn = tn.clone();
        }
        self.dir_del(dir, &mut dn, name.as_bytes())?;
        if to_dir == dir {
            tn = dn.clone();
        }
        let now = now_ns();
        if is_dir && to_dir != dir {
            self.dir_set(ino, &mut n, b"..", to_dir)?;
            let l = dn.links();
            if l > 2 {
                dn.set_links(l - 1);
            }
            let l = tn.links();
            if l != 1 {
                tn.set_links(if l + 1 >= MAX_LINKS { 1 } else { l + 1 });
            }
        }
        n.set_ctime(now);
        self.set_inode(ino, &mut n)?;
        dn.touch(now);
        self.set_inode(dir, &mut dn)?;
        if to_dir != dir {
            tn.touch(now);
            self.set_inode(to_dir, &mut tn)?;
        }
        Ok(())
    }

    fn change(&mut self, ino: u64, f: impl FnOnce(&mut Inode)) -> Result<(), Error> {
        let mut n = self.inode(ino)?;
        f(&mut n);
        n.set_ctime(now_ns());
        self.set_inode(ino, &mut n)
    }

    pub fn check(&mut self) -> Result<String, String> {
        fsck::check(self)
    }
}

fn find_run(bm: &[u8], from: usize, limit: usize, want: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while i < limit {
        if i.is_multiple_of(8) && i + 8 <= limit && bm[i / 8] == 0xFF {
            i += 8;
            continue;
        }
        if bm[i / 8] & (1 << (i % 8)) == 0 {
            let s = i;
            while i < limit && i - s < want && bm[i / 8] & (1 << (i % 8)) == 0 {
                i += 1;
            }
            return Some((s, i - s));
        }
        i += 1;
    }
    None
}

impl Drop for Ext4 {
    fn drop(&mut self) {
        if !self.read_only && self.failed.is_none() && self.commit().is_ok() {
            let _ = self.flush();
        }
    }
}

impl FileSystem for Ext4 {
    fn kind(&self) -> &'static str {
        self.kind
    }

    fn label(&self) -> String {
        let raw = &self.sb[0x78..0x88];
        let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        String::from_utf8_lossy(&raw[..end]).into_owned()
    }

    fn root(&self) -> Ino {
        ROOT
    }

    fn read_only(&self) -> bool {
        self.read_only || self.failed.is_some()
    }

    fn meta(&mut self, ino: Ino) -> Result<Meta, Error> {
        let n = self.inode(ino)?;
        Ok(Meta {
            dir: n.is_dir(),
            size: n.size(),
            mtime: n.mtime() / 1_000_000_000,
            read_only: n.flags() & FL_IMMUTABLE != 0,
            posix: Some(self.posix(ino, &n)),
        })
    }

    fn list(&mut self, dir: Ino) -> Result<Vec<(String, Ino)>, Error> {
        let n = self.dir_inode(dir)?;
        let all = self.entries(dir, &n)?;
        Ok(all.into_iter().filter(|(name, _, _)| name != b"." && name != b"..").map(|(name, ino, _)| (String::from_utf8_lossy(&name).into_owned(), ino)).collect())
    }

    fn lookup(&mut self, dir: Ino, name: &str) -> Result<Ino, Error> {
        let n = self.dir_inode(dir)?;
        self.find(dir, &n, name.as_bytes())?.map(|x| x.0).ok_or(Error::NotFound)
    }

    fn read(&mut self, ino: Ino, offset: u64, buf: &mut [u8]) -> Result<usize, Error> {
        self.read_at(ino, offset, buf)
    }

    fn write(&mut self, ino: Ino, offset: u64, data: &[u8]) -> Result<usize, Error> {
        self.op(|fs| fs.write_at(ino, offset, data))
    }

    fn truncate(&mut self, ino: Ino, size: u64) -> Result<(), Error> {
        self.op(|fs| fs.truncate_to(ino, size))
    }

    fn create(&mut self, dir: Ino, name: &str, is_dir: bool) -> Result<Ino, Error> {
        self.op(|fs| fs.make(dir, name, if is_dir { S_IFDIR | 0o755 } else { S_IFREG | 0o644 }, 0, 0))
    }

    fn create_node(&mut self, dir: Ino, name: &str, mode: u32, uid: u32, gid: u32) -> Result<Ino, Error> {
        let mode = if mode & S_IFMT == 0 { mode | S_IFREG } else { mode };
        if !matches!(mode & S_IFMT, S_IFREG | S_IFDIR | S_IFIFO | S_IFSOCK) {
            return Err(Error::Unsupported);
        }
        self.op(|fs| fs.make(dir, name, mode, uid, gid))
    }

    fn remove(&mut self, dir: Ino, name: &str) -> Result<(), Error> {
        self.op(|fs| fs.unlink(dir, name))
    }

    fn unlink_kept(&mut self, dir: Ino, name: &str) -> Result<bool, Error> {
        self.op(|fs| fs.unlink_keeping(dir, name))
    }

    fn drop_kept(&mut self, ino: Ino) -> Result<(), Error> {
        if !self.kept.remove(&ino) {
            return Ok(());
        }
        self.op(|fs| fs.drop_keeping(ino))
    }

    fn rename(&mut self, dir: Ino, name: &str, to_dir: Ino, to_name: &str) -> Result<(), Error> {
        self.op(|fs| fs.rename_entry(dir, name, to_dir, to_name))
    }

    fn set_mtime(&mut self, ino: Ino, secs: u64) -> Result<(), Error> {
        self.op(|fs| fs.change(ino, |n| n.set_mtime(secs.saturating_mul(1_000_000_000))))
    }

    fn set_times(&mut self, ino: Ino, atime: Option<u64>, mtime: Option<u64>) -> Result<(), Error> {
        self.op(|fs| fs.change(ino, |n| {
            if let Some(when) = atime {
                n.set_atime(when.saturating_mul(1_000_000_000));
            }
            if let Some(when) = mtime {
                n.set_mtime(when.saturating_mul(1_000_000_000));
            }
        }))
    }

    fn set_mode(&mut self, ino: Ino, mode: u32) -> Result<(), Error> {
        self.op(|fs| fs.change(ino, |n| {
            let m = ((n.mode() & S_IFMT) | (mode & 0o7777)) as u16;
            put16(&mut n.raw, 0, m)
        }))
    }

    fn set_owner(&mut self, ino: Ino, uid: u32, gid: u32) -> Result<(), Error> {
        self.op(|fs| fs.change(ino, |n| n.set_owner(uid, gid)))
    }

    fn symlink(&mut self, dir: Ino, name: &str, target: &str, uid: u32, gid: u32) -> Result<Ino, Error> {
        if target.is_empty() || target.len() >= self.bs.min(4096) {
            return Err(Error::InvalidName);
        }
        self.op(|fs| {
            let ino = fs.make(dir, name, S_IFLNK | 0o777, uid, gid)?;
            let mut n = fs.inode(ino)?;
            let t = target.as_bytes();
            if t.len() < 60 {
                n.iblock_mut()[..t.len()].copy_from_slice(t);
            } else {
                let goal = fs.group_first((ino - 1) / fs.ipg);
                let (p, _) = fs.alloc(goal, 1)?;
                let mut blk = vec![0u8; fs.bs];
                blk[..t.len()].copy_from_slice(t);
                fs.dev_write(p, &blk)?;
                if fs.incompat & IN_EXTENTS != 0 {
                    n.set_flags(n.flags() | FL_EXTENTS);
                    map::empty_root(n.iblock_mut());
                }
                fs.map_add(ino, &mut n, 0, p, 1)?;
            }
            n.set_size(t.len() as u64);
            fs.set_inode(ino, &mut n)?;
            Ok(ino)
        })
    }

    fn readlink(&mut self, ino: Ino) -> Result<String, Error> {
        let n = self.inode(ino)?;
        if n.kind() != S_IFLNK {
            return Err(Error::InvalidName);
        }
        let size = n.size() as usize;
        if size > 65536 {
            return Err(Error::Io);
        }
        let mut b = vec![0u8; size];
        let got = self.read_at(ino, 0, &mut b)?;
        b.truncate(got);
        String::from_utf8(b).map_err(|_| Error::Io)
    }

    fn link(&mut self, ino: Ino, dir: Ino, name: &str) -> Result<(), Error> {
        self.op(|fs| {
            if !valid_name(name) {
                return Err(Error::InvalidName);
            }
            if fs.kept.contains(&ino) {
                return Err(Error::NotFound);
            }
            let n = fs.inode(ino)?;
            if n.is_dir() {
                return Err(Error::IsDirectory);
            }
            Self::mutable(&n)?;
            if n.links() >= MAX_LINKS {
                return Err(Error::TooBig);
            }
            let mut dn = fs.dir_inode(dir)?;
            Self::mutable(&dn)?;
            if fs.find(dir, &dn, name.as_bytes())?.is_some() {
                return Err(Error::Exists);
            }
            fs.dir_add(dir, &mut dn, name.as_bytes(), ino, dir::ftype(n.mode()))?;
            dn.touch(now_ns());
            fs.set_inode(dir, &mut dn)?;
            let mut n = fs.inode(ino)?;
            n.set_links(n.links() + 1);
            n.set_ctime(now_ns());
            fs.set_inode(ino, &mut n)
        })
    }

    fn usage(&mut self) -> Result<(u64, u64), Error> {
        let pending: u64 = self.freed.iter().map(|f| f.1).sum();
        let free = (self.free_blocks() + pending).saturating_sub(self.reserved_blocks());
        Ok((self.total * self.bsu, free * self.bsu))
    }

    fn sync(&mut self) -> Result<(), Error> {
        self.commit()?;
        if !self.read_only() {
            self.flush()?;
        }
        Ok(())
    }

    fn extents(&mut self, ino: Ino) -> Result<Vec<(u64, u64)>, Error> {
        let n = self.inode(ino)?;
        if n.is_dir() {
            return Err(Error::IsDirectory);
        }
        let blocks = n.size().div_ceil(self.bsu);
        let mut out: Vec<(u64, u64)> = Vec::new();
        let mut l = 0;
        while l < blocks {
            let (p, len) = match self.lookup_blk(ino, &n, l)? {
                map::Run::Data(p, len) | map::Run::Zero(p, len) => (p, len.min(blocks - l)),
                map::Run::Hole(_) => return Err(Error::Unsupported),
            };
            if len == 0 {
                return Err(Error::Io);
            }
            let (start, count) = (self.start + p * self.spb, len * self.spb);
            match out.last_mut() {
                Some(last) if last.0 + last.1 == start => last.1 += count,
                _ => out.push((start, count)),
            }
            l += len;
        }
        Ok(out)
    }

    fn background(&mut self, _budget_us: u64) -> bool {
        if !self.read_only() && timer::ticks_to_us(timer::now().saturating_sub(self.last_change)) >= COMMIT_US && (self.sb_dirty || !self.freed.is_empty() || self.cache.values().any(|e| e.dirty)) {
            let _ = self.commit();
        }
        false
    }

    fn health(&self) -> Option<String> {
        self.failed.clone().or_else(|| self.why_ro.clone())
    }

    fn first_aid(&mut self) -> Result<String, String> {
        if let Some(f) = &self.failed {
            return Err(f.clone());
        }
        self.commit().map_err(|e| format!("saving before the check failed: {}", e.text()))?;
        let r = self.check().map(|s| format!("no problems found; {s}"));
        self.last_check = Some(match &r {
            Ok(s) => s.clone(),
            Err(e) => format!("damaged: {e}"),
        });
        r
    }

    fn checked(&self) -> Option<String> {
        self.last_check.clone()
    }
}
