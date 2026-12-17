use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::fat::io;
use super::{Error, FileSystem, Ino, Map, Meta, Posix, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG};
use core::sync::atomic::{AtomicU64, Ordering};

use crate::{block, clock, timer};

pub const BS: usize = 4096;
const BSU: u64 = BS as u64;
const MAGIC: &[u8; 8] = b"BRAMBLFS";
const NODE_MAGIC: u32 = 0x444E_5442;
const VERSION: u32 = 1;
const PLACED: u32 = 2;
const REGION: u64 = BSU * 8;
const MAX_REGIONS: usize = (BS - 4 - 128) / 4;
pub const ROOT_INO: u64 = 1;
const CHUNK: u64 = 32;
const COMMIT_US: u64 = 2_000_000;
const SETTLE_US: u64 = 1_000_000;
const CACHE_NODES: usize = 4096;
const CACHE_DATA: usize = 256;
const DIRTY_NODES: usize = 3072;
const NOSUM: u32 = 1 << 24;
const RESERVE: u64 = 128;
const OP_ROOM: u64 = 64;
const BATCH: usize = 16;
const HDR: usize = 32;
const LEAF_ITEM: usize = 19;
const INNER_ITEM: usize = 25;
const MAX_VALUE: usize = 1800;
const MAX_RUN: usize = 64;
const INODE_LEN: usize = 72;
#[allow(dead_code)]
const MAX_LINK: usize = 1024;

const K_INODE: u8 = 1;
const K_DIRENT: u8 = 2;
const K_DATA: u8 = 3;
const K_ORPHAN: u8 = 4;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Key {
    obj: u64,
    kind: u8,
    off: u64,
}

const fn key(obj: u64, kind: u8, off: u64) -> Key {
    Key { obj, kind, off }
}

#[derive(Clone)]
enum Node {
    Leaf(Vec<(Key, Vec<u8>)>),
    Inner(Vec<(Key, u64)>),
}

struct Cached {
    node: Node,
    level: u8,
    dirty: bool,
    used: u64,
}

#[derive(Clone, Copy, Default)]
struct Inode {
    mode: u32,
    uid: u32,
    gid: u32,
    nlink: u32,
    size: u64,
    atime: u64,
    mtime: u64,
    ctime: u64,
    rdev: u64,
    parent: u64,
}

#[cfg(any(not(target_os = "none"), not(any(all(target_arch = "aarch64", target_feature = "crc"), all(target_arch = "x86_64", target_feature = "sse4.2")))))]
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
pub fn crc32c(data: &[u8]) -> u32 {
    use core::arch::aarch64::{__crc32cb, __crc32cd};
    let mut c = !0u32;
    let (words, rest) = data.as_chunks::<8>();
    for w in words {
        c = unsafe { __crc32cd(c, u64::from_le_bytes(*w)) };
    }
    for &b in rest {
        c = unsafe { __crc32cb(c, b) };
    }
    !c
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse4.2"))]
pub fn crc32c(data: &[u8]) -> u32 {
    // SSE4.2 crc32 computes CRC32C, the Castagnoli polynomial BrambleFS uses,
    // eight bytes per instruction, the same recurrence as the ARM __crc32cd, so
    // hardware and table agree bit for bit. It needs SSE enabled in the build,
    // which -C target-cpu=goldmont-plus does for any target that allows SSE: the
    // bare-metal x86_64 kernel target forbids it, so there the table below stands
    // and this path serves the user programs and the host tests.
    use core::arch::x86_64::{_mm_crc32_u64, _mm_crc32_u8};
    let mut c = !0u32;
    let (words, rest) = data.as_chunks::<8>();
    for w in words {
        c = unsafe { _mm_crc32_u64(c as u64, u64::from_le_bytes(*w)) as u32 };
    }
    for &b in rest {
        c = unsafe { _mm_crc32_u8(c, b) };
    }
    !c
}

#[cfg(not(any(all(target_arch = "aarch64", target_feature = "crc"), all(target_arch = "x86_64", target_feature = "sse4.2"))))]
pub fn crc32c(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c = CRC_TABLE[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

#[cfg(not(target_os = "none"))]
pub fn crc32c_soft(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c = CRC_TABLE[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn le64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap_or([0; 8]))
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

fn name_hash(name: &str) -> u64 {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    for b in name.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    (h >> 1).max(1)
}

fn now_ns() -> u64 {
    clock::now().saturating_mul(1_000_000_000)
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && name.len() <= 255 && !name.contains('/') && !name.contains('\0')
}

impl Inode {
    fn new(mode: u32, uid: u32, gid: u32, parent: u64) -> Self {
        let t = now_ns();
        Inode { mode, uid, gid, nlink: 1, size: 0, atime: t, mtime: t, ctime: t, rdev: 0, parent }
    }

    fn is_dir(&self) -> bool {
        self.mode & S_IFMT == S_IFDIR
    }

    fn encode(&self) -> Vec<u8> {
        let mut b = vec![0u8; INODE_LEN];
        put32(&mut b, 0, self.mode);
        put32(&mut b, 4, self.uid);
        put32(&mut b, 8, self.gid);
        put32(&mut b, 12, self.nlink);
        put64(&mut b, 16, self.size);
        put64(&mut b, 24, self.atime);
        put64(&mut b, 32, self.mtime);
        put64(&mut b, 40, self.ctime);
        put64(&mut b, 48, self.rdev);
        put64(&mut b, 56, self.parent);
        b
    }

    fn decode(b: &[u8]) -> Result<Self, Error> {
        if b.len() < INODE_LEN {
            return Err(Error::Io);
        }
        Ok(Inode {
            mode: le32(b, 0),
            uid: le32(b, 4),
            gid: le32(b, 8),
            nlink: le32(b, 12),
            size: le64(b, 16),
            atime: le64(b, 24),
            mtime: le64(b, 32),
            ctime: le64(b, 40),
            rdev: le64(b, 48),
            parent: le64(b, 56),
        })
    }
}

fn dirents(v: &[u8]) -> Vec<(String, u64)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 10 <= v.len() {
        let ino = le64(v, i);
        let n = v[i + 9] as usize;
        let Some(raw) = v.get(i + 10..i + 10 + n) else { break };
        out.push((String::from_utf8_lossy(raw).into_owned(), ino));
        i += 10 + n;
    }
    out
}

fn encode_dirents(list: &[(String, u64, u8)]) -> Vec<u8> {
    let mut v = Vec::new();
    for (name, ino, t) in list {
        v.extend_from_slice(&ino.to_le_bytes());
        v.push(*t);
        v.push(name.len() as u8);
        v.extend_from_slice(name.as_bytes());
    }
    v
}

fn dirent_find(v: &[u8], name: &str) -> Option<(u64, u8)> {
    let mut i = 0;
    while i + 10 <= v.len() {
        let n = v[i + 9] as usize;
        let raw = v.get(i + 10..i + 10 + n)?;
        if String::from_utf8_lossy(raw) == name {
            return Some((le64(v, i), v[i + 8]));
        }
        i += 10 + n;
    }
    None
}

fn dirent_types(v: &[u8]) -> Vec<(String, u64, u8)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 10 <= v.len() {
        let ino = le64(v, i);
        let t = v[i + 8];
        let n = v[i + 9] as usize;
        let Some(raw) = v.get(i + 10..i + 10 + n) else { break };
        out.push((String::from_utf8_lossy(raw).into_owned(), ino, t));
        i += 10 + n;
    }
    out
}

fn chunk_entries(v: &[u8]) -> Vec<(u64, u32)> {
    v.as_chunks::<8>().0.iter().map(|e| (le32(e, 0) as u64, le32(e, 4))).collect()
}

fn encode_chunk(e: &[(u64, u32)]) -> Vec<u8> {
    let last = e.iter().rposition(|x| x.0 != 0).map_or(0, |i| i + 1);
    let mut v = Vec::with_capacity(last * 8);
    for x in &e[..last] {
        v.extend_from_slice(&(x.0 as u32).to_le_bytes());
        v.extend_from_slice(&x.1.to_le_bytes());
    }
    v
}

fn leaf_size(items: &[(Key, Vec<u8>)]) -> usize {
    HDR + items.iter().map(|(_, v)| LEAF_ITEM + v.len()).sum::<usize>()
}

fn inner_size(n: usize) -> usize {
    HDR + n * INNER_ITEM
}

fn encode_node(node: &Node, level: u8, generation: u64, at: u64) -> Vec<u8> {
    let mut b = vec![0u8; BS];
    put32(&mut b, 0, NODE_MAGIC);
    put64(&mut b, 8, generation);
    put64(&mut b, 16, at);
    b[24] = level;
    let mut p = HDR;
    match node {
        Node::Leaf(items) => {
            b[26..28].copy_from_slice(&(items.len() as u16).to_le_bytes());
            for (k, v) in items {
                put64(&mut b, p, k.obj);
                b[p + 8] = k.kind;
                put64(&mut b, p + 9, k.off);
                b[p + 17..p + 19].copy_from_slice(&(v.len() as u16).to_le_bytes());
                b[p + 19..p + 19 + v.len()].copy_from_slice(v);
                p += LEAF_ITEM + v.len();
            }
        }
        Node::Inner(items) => {
            b[26..28].copy_from_slice(&(items.len() as u16).to_le_bytes());
            for (k, c) in items {
                put64(&mut b, p, k.obj);
                b[p + 8] = k.kind;
                put64(&mut b, p + 9, k.off);
                put64(&mut b, p + 17, *c);
                p += INNER_ITEM;
            }
        }
    }
    let c = crc32c(&b[8..]);
    put32(&mut b, 4, c);
    b
}

fn decode_node(b: &[u8], at: u64, max_gen: u64) -> Result<(Node, u8), Error> {
    if le32(b, 0) != NODE_MAGIC || le32(b, 4) != crc32c(&b[8..]) || le64(b, 16) != at || le64(b, 8) > max_gen {
        return Err(Error::Io);
    }
    let level = b[24];
    let n = u16::from_le_bytes([b[26], b[27]]) as usize;
    let mut p = HDR;
    if level == 0 {
        let mut items = Vec::with_capacity(n);
        for _ in 0..n {
            if p + LEAF_ITEM > BS {
                return Err(Error::Io);
            }
            let k = key(le64(b, p), b[p + 8], le64(b, p + 9));
            let len = u16::from_le_bytes([b[p + 17], b[p + 18]]) as usize;
            let v = b.get(p + 19..p + 19 + len).ok_or(Error::Io)?.to_vec();
            items.push((k, v));
            p += LEAF_ITEM + len;
        }
        Ok((Node::Leaf(items), 0))
    } else {
        let mut items = Vec::with_capacity(n);
        for _ in 0..n {
            if p + INNER_ITEM > BS {
                return Err(Error::Io);
            }
            items.push((key(le64(b, p), b[p + 8], le64(b, p + 9)), le64(b, p + 17)));
            p += INNER_ITEM;
        }
        if items.is_empty() {
            return Err(Error::Io);
        }
        Ok((Node::Inner(items), level))
    }
}

#[derive(Clone)]
pub struct Dev {
    h: block::Handle,
    runs: Vec<(u64, u64, u64)>,
    spb: u64,
    pub blocks: u64,
}

impl Dev {
    pub fn new(h: block::Handle, extents: &[(u64, u64)]) -> Result<Dev, Error> {
        let bs = h.info.block_size as u64;
        if bs == 0 || !BSU.is_multiple_of(bs) {
            return Err(Error::Unsupported);
        }
        let spb = BSU / bs;
        let mut runs = Vec::new();
        let mut at = 0u64;
        for &(lba, count) in extents {
            let n = count / spb;
            if n == 0 {
                continue;
            }
            if lba.checked_add(n * spb).is_none_or(|e| e > h.info.blocks) {
                return Err(Error::Io);
            }
            runs.push((at, lba, n));
            at += n;
        }
        if at == 0 {
            return Err(Error::NoSpace);
        }
        Ok(Dev { h, runs, spb, blocks: at })
    }

    fn piece(&self, b: u64) -> Result<(u64, u64), Error> {
        let i = self.runs.partition_point(|r| r.0 <= b).checked_sub(1).ok_or(Error::Io)?;
        let (first, lba, n) = self.runs[i];
        if b >= first + n {
            return Err(Error::Io);
        }
        Ok((lba + (b - first) * self.spb, first + n - b))
    }

    pub fn read_blocks(&self, b: u64, buf: &mut [u8]) -> Result<(), Error> {
        self.read(b, buf)
    }

    fn read(&self, mut b: u64, buf: &mut [u8]) -> Result<(), Error> {
        let mut done = 0;
        while done < buf.len() {
            let (lba, left) = self.piece(b)?;
            let n = ((buf.len() - done) / BS).min(left as usize);
            self.h.read(lba, &mut buf[done..done + n * BS]).map_err(io)?;
            done += n * BS;
            b += n as u64;
        }
        Ok(())
    }

    fn write(&self, mut b: u64, buf: &[u8]) -> Result<(), Error> {
        let mut done = 0;
        while done < buf.len() {
            let (lba, left) = self.piece(b)?;
            let n = ((buf.len() - done) / BS).min(left as usize);
            self.h.write(lba, &buf[done..done + n * BS]).map_err(io)?;
            done += n * BS;
            b += n as u64;
        }
        Ok(())
    }

    fn flush(&self) -> Result<(), Error> {
        self.h.flush().map_err(io)
    }

    fn spans(&self, mut b: u64, mut blocks: u64) -> Result<Vec<(u64, u64)>, Error> {
        let mut out: Vec<(u64, u64)> = Vec::new();
        while blocks > 0 {
            let (lba, left) = self.piece(b)?;
            let n = blocks.min(left);
            match out.last_mut() {
                Some(last) if last.0 + last.1 == lba => last.1 += n * self.spb,
                _ => out.push((lba, n * self.spb)),
            }
            b += n;
            blocks -= n;
        }
        Ok(out)
    }

    #[cfg(target_os = "none")]
    fn queues(&self) -> bool {
        self.h.queues()
    }

    #[cfg(not(target_os = "none"))]
    fn queues(&self) -> bool {
        false
    }

    #[cfg(target_os = "none")]
    fn room(&self) -> usize {
        self.h.room()
    }

    #[cfg(not(target_os = "none"))]
    fn room(&self) -> usize {
        0
    }

    #[cfg(target_os = "none")]
    fn depth(&self) -> usize {
        self.h.depth()
    }

    #[cfg(not(target_os = "none"))]
    fn depth(&self) -> usize {
        0
    }

    #[cfg(target_os = "none")]
    fn queue(&self, b: u64, buf: &[u8]) -> Option<u64> {
        if !self.h.queues() {
            return None;
        }
        let runs = self.spans(b, (buf.len() / BS) as u64).ok()?;
        let mut q = block::Buffer::new(buf.len())?;
        q.bytes_mut()[..buf.len()].copy_from_slice(buf);
        self.h.write_async(&runs, q).ok()
    }

    #[cfg(not(target_os = "none"))]
    fn queue(&self, _b: u64, _buf: &[u8]) -> Option<u64> {
        None
    }
}

type Piece = (u64, u64, u64, u64, Option<Vec<u8>>);

static PARTS: [AtomicU64; 14] = [const { AtomicU64::new(0) }; 14];

fn part(i: usize, since: u64) -> u64 {
    let now = timer::now();
    PARTS[i].fetch_add(now.saturating_sub(since), Ordering::Relaxed);
    now
}

pub fn commit_parts() -> [u64; 14] {
    core::array::from_fn(|i| if i < 7 { timer::ticks_to_us(PARTS[i].load(Ordering::Relaxed)) } else { PARTS[i].load(Ordering::Relaxed) })
}

static QUEUED_WRITES: AtomicU64 = AtomicU64::new(0);
static DIRECT_WRITES: AtomicU64 = AtomicU64::new(0);
static COMMIT_DIRECT: AtomicU64 = AtomicU64::new(0);
static COMMIT_WAITS: AtomicU64 = AtomicU64::new(0);

pub fn data_writes() -> [u64; 4] {
    [QUEUED_WRITES.load(Ordering::Relaxed), DIRECT_WRITES.load(Ordering::Relaxed), COMMIT_DIRECT.load(Ordering::Relaxed), COMMIT_WAITS.load(Ordering::Relaxed)]
}

#[cfg(target_os = "none")]
fn landed(req: u64) -> Option<bool> {
    block::finished(req).map(|f| !matches!(f, block::Finished::Failed))
}

#[cfg(target_os = "none")]
fn due(req: u64) -> u64 {
    block::eta(req)
}

#[cfg(target_os = "none")]
fn soon() -> u64 {
    timer::now() + timer::us_to_ticks(1_000)
}

#[cfg(target_os = "none")]
fn say(text: &str) {
    crate::println!("bfs: {text}");
}

#[cfg(not(target_os = "none"))]
fn say(_text: &str) {}

#[cfg(target_os = "none")]
fn poll_queue() {
    block::poll();
}

#[cfg(not(target_os = "none"))]
fn landed(_req: u64) -> Option<bool> {
    Some(true)
}

#[cfg(not(target_os = "none"))]
fn due(_req: u64) -> u64 {
    0
}

#[cfg(not(target_os = "none"))]
fn soon() -> u64 {
    0
}

#[cfg(not(target_os = "none"))]
fn poll_queue() {}

#[cfg(target_os = "none")]
fn abandon(req: u64) {
    block::abandon(req);
}

#[cfg(not(target_os = "none"))]
fn abandon(_req: u64) {}

#[cfg(target_os = "none")]
fn woke() {
    block::nudge();
}

#[cfg(not(target_os = "none"))]
fn woke() {}

impl Drop for Bfs {
    fn drop(&mut self) {
        for r in self.queued.drain(..) {
            abandon(r);
        }
        if let Some(f) = self.flight.take() {
            for r in f.reqs.iter().chain(f.sb_req.iter()) {
                abandon(*r);
            }
        }
    }
}

struct Flight {
    seq: u64,
    reqs: Vec<u64>,
    waiting: Vec<(u64, Vec<u8>)>,
    sb: Option<Vec<u8>>,
    sb_req: Option<u64>,
    copy: u64,
    snapshot: Vec<u64>,
    nodes: Vec<u64>,
    changed: BTreeSet<u64>,
}

pub struct Bfs {
    dev: Dev,
    total: u64,
    nregions: u64,
    first: u64,
    bitmaps: u64,
    seq: u64,
    root: u64,
    level: u8,
    next_ino: u64,
    committed: Vec<u64>,
    working: Vec<u64>,
    dirty_regions: BTreeSet<u64>,
    prev_regions: BTreeSet<u64>,
    region_crc: [Vec<u32>; 2],
    cache: BTreeMap<u64, Cached>,
    data: BTreeMap<u64, (Vec<u8>, u64)>,
    tick: u64,
    dirty: bool,
    dirty_nodes: usize,
    last_commit: u64,
    cursor: u64,
    failed: Option<String>,
    queued: Vec<u64>,
    last_check: Option<String>,
    read_only: bool,
    label: String,
    created: u64,
    used_count: u64,
    busy: u64,
    kept: BTreeSet<u64>,
    changed: BTreeSet<u64>,
    flight: Option<Flight>,
    pub commits: u64,
    pub notes: Vec<String>,
}

fn bitmap_start(copy: u64, nregions: u64) -> u64 {
    2 + copy * nregions
}

fn first_data(nregions: u64) -> u64 {
    2 + 2 * nregions
}

pub fn format(dev: &Dev, label: &str) -> Result<(), Error> {
    let total = dev.blocks;
    let nregions = total.div_ceil(REGION);
    if nregions as usize > MAX_REGIONS || total < first_data(nregions) + RESERVE + 16 {
        return Err(Error::NoSpace);
    }
    let words = (total.div_ceil(64)) as usize;
    let mut bits = vec![0u64; words];
    let set = |bits: &mut Vec<u64>, b: u64| bits[(b / 64) as usize] |= 1 << (b % 64);
    for b in 0..first_data(nregions) {
        set(&mut bits, b);
    }
    let root_block = first_data(nregions);
    set(&mut bits, root_block);
    let root = Inode::new(S_IFDIR | 0o755, 0, 0, ROOT_INO);
    let mut root = root;
    root.nlink = 2;
    let leaf = Node::Leaf(vec![(key(ROOT_INO, K_INODE, 0), root.encode())]);
    dev.write(root_block, &encode_node(&leaf, 0, 1, root_block))?;
    let mut crcs = vec![0u32; nregions as usize];
    for r in 0..nregions {
        let blk = region_bytes(&bits, r, total);
        crcs[r as usize] = crc32c(&blk);
        dev.write(bitmap_start(1, nregions) + r, &blk)?;
        dev.write(bitmap_start(0, nregions) + r, &blk)?;
    }
    dev.write(0, &vec![0u8; BS])?;
    let sb = superblock(1, total, root_block, 0, nregions, ROOT_INO + 1, clock::now(), label, &crcs, (2, first_data(nregions)));
    dev.write(1, &sb)?;
    dev.flush()
}

fn region_bytes(bits: &[u64], r: u64, total: u64) -> Vec<u8> {
    let mut out = vec![0u8; BS];
    let first_word = (r * REGION / 64) as usize;
    for i in 0..BS / 8 {
        let w = bits.get(first_word + i).copied().unwrap_or(0);
        out[i * 8..i * 8 + 8].copy_from_slice(&w.to_le_bytes());
    }
    let end_in_region = total.saturating_sub(r * REGION).min(REGION);
    for b in end_in_region..REGION {
        out[(b / 8) as usize] |= 1 << (b % 8);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn superblock(seq: u64, total: u64, root: u64, level: u8, nregions: u64, next_ino: u64, created: u64, label: &str, crcs: &[u32], place: (u64, u64)) -> Vec<u8> {
    let mut b = vec![0u8; BS];
    b[0..8].copy_from_slice(MAGIC);
    if place == (2, first_data(nregions)) {
        put32(&mut b, 8, VERSION);
    } else {
        put32(&mut b, 8, PLACED);
        put64(&mut b, 56, place.0);
        put64(&mut b, 72, place.1);
    }
    put64(&mut b, 16, seq);
    put64(&mut b, 24, total);
    put64(&mut b, 32, root);
    put32(&mut b, 40, level as u32);
    put32(&mut b, 44, nregions as u32);
    put64(&mut b, 48, next_ino);
    put64(&mut b, 64, created);
    let l = label.as_bytes();
    let n = l.len().min(32);
    b[88..88 + n].copy_from_slice(&l[..n]);
    for (i, c) in crcs.iter().enumerate() {
        put32(&mut b, 128 + i * 4, *c);
    }
    let c = crc32c(&b[..BS - 4]);
    put32(&mut b, BS - 4, c);
    b
}

struct Super {
    seq: u64,
    total: u64,
    root: u64,
    level: u8,
    nregions: u64,
    first: u64,
    bitmaps: u64,
    next_ino: u64,
    created: u64,
    label: String,
    crcs: Vec<u32>,
}

fn parse_super(b: &[u8]) -> Option<Super> {
    let version = le32(b, 8);
    if &b[0..8] != MAGIC || (version != VERSION && version != PLACED) || le32(b, BS - 4) != crc32c(&b[..BS - 4]) {
        return None;
    }
    let nregions = le32(b, 44) as u64;
    if nregions as usize > MAX_REGIONS {
        return None;
    }
    let (bitmaps, first) = if version == VERSION { (2, first_data(nregions)) } else { (le64(b, 56), le64(b, 72)) };
    let label_raw = &b[88..120];
    let end = label_raw.iter().position(|&c| c == 0).unwrap_or(32);
    Some(Super {
        seq: le64(b, 16),
        total: le64(b, 24),
        root: le64(b, 32),
        level: le32(b, 40) as u8,
        nregions,
        first,
        bitmaps,
        next_ino: le64(b, 48),
        created: le64(b, 64),
        label: String::from_utf8_lossy(&label_raw[..end]).into_owned(),
        crcs: (0..nregions as usize).map(|i| le32(b, 128 + i * 4)).collect(),
    })
}

fn placed(s: &Super) -> bool {
    let end = s.bitmaps.saturating_add(2 * s.nregions);
    s.first >= 2 && s.first <= s.total && s.bitmaps >= 2 && end <= s.total && (end <= s.first || s.bitmaps >= s.first)
}

pub fn mount(dev: Dev, read_only: bool) -> Result<Box<dyn FileSystem>, Error> {
    Ok(Box::new(Bfs::open(dev, read_only)?))
}

impl Bfs {
    pub fn open(dev: Dev, read_only: bool) -> Result<Bfs, Error> {
        let mut found: Vec<Super> = Vec::new();
        let mut b = vec![0u8; BS];
        for i in 0..2 {
            if dev.read(i, &mut b).is_ok()
                && let Some(s) = parse_super(&b)
            {
                found.push(s);
            }
        }
        found.sort_by_key(|s| core::cmp::Reverse(s.seq));
        let mut last = Error::Unsupported;
        for s in found {
            match Bfs::from_super(dev.clone(), s, read_only) {
                Ok(fs) => return Ok(fs),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn from_super(dev: Dev, s: Super, read_only: bool) -> Result<Bfs, Error> {
        if s.total > dev.blocks || s.nregions != s.total.div_ceil(REGION) || s.root >= s.total || !placed(&s) {
            return Err(Error::Io);
        }
        let words = s.total.div_ceil(64) as usize;
        let mut bits = vec![0u64; words];
        let copy = s.seq % 2;
        let mut blk = vec![0u8; BS];
        for r in 0..s.nregions {
            dev.read(s.bitmaps + copy * s.nregions + r, &mut blk)?;
            if crc32c(&blk) != s.crcs[r as usize] {
                return Err(Error::Io);
            }
            let first_word = (r * REGION / 64) as usize;
            for i in 0..BS / 8 {
                if let Some(w) = bits.get_mut(first_word + i) {
                    *w = le64(&blk, i * 8);
                }
            }
        }
        if let Some(last) = bits.last_mut() {
            let tail = s.total % 64;
            if tail != 0 {
                *last &= (1u64 << tail) - 1;
            }
        }
        let mut crc_other = vec![0u32; s.nregions as usize];
        crc_other.fill(0);
        let crcs = if copy == 0 { [s.crcs.clone(), crc_other] } else { [crc_other, s.crcs.clone()] };
        let mut fs = Bfs {
            dev,
            total: s.total,
            nregions: s.nregions,
            first: s.first,
            bitmaps: s.bitmaps,
            seq: s.seq,
            root: s.root,
            level: s.level,
            next_ino: s.next_ino,
            committed: bits.clone(),
            working: bits,
            dirty_regions: BTreeSet::new(),
            prev_regions: (0..s.nregions).collect(),
            region_crc: crcs,
            cache: BTreeMap::new(),
            data: BTreeMap::new(),
            tick: 0,
            dirty: false,
            dirty_nodes: 0,
            last_commit: timer::now(),
            cursor: s.first,
            failed: None,
            queued: Vec::new(),
            last_check: None,
            read_only,
            label: s.label,
            created: s.created,
            used_count: 0,
            busy: 0,
            kept: BTreeSet::new(),
            changed: BTreeSet::new(),
            flight: None,
            commits: 0,
            notes: Vec::new(),
        };
        fs.used_count = fs.working.iter().map(|w| w.count_ones() as u64).sum();
        fs.busy = fs.used_count;
        fs.load(fs.root)?;
        let lvl = fs.cache.get(&fs.root).map(|c| c.level).unwrap_or(0);
        if lvl != fs.level {
            return Err(Error::Io);
        }
        fs.inode(ROOT_INO)?;
        if !read_only && let Err(e) = fs.reap() {
            fs.failed = Some(format!("finishing earlier deletes failed ({})", e.text()));
        }
        Ok(fs)
    }

    fn used(&self, b: u64) -> bool {
        let (w, m) = ((b / 64) as usize, 1u64 << (b % 64));
        (self.committed[w] | self.working[w]) & m != 0
    }

    fn reserved(&self, b: u64) -> bool {
        b < self.first || b >= self.total || (b >= self.bitmaps && b < self.bitmaps + 2 * self.nregions)
    }

    fn is_committed(&self, b: u64) -> bool {
        self.committed[(b / 64) as usize] & (1 << (b % 64)) != 0
    }

    pub fn free_blocks(&self) -> u64 {
        self.total.saturating_sub(self.used_count)
    }

    pub fn blocks(&self) -> u64 {
        self.total
    }

    pub fn grow(&mut self, blocks: u64) -> Result<u64, Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        if self.failed.is_some() {
            return Err(Error::Io);
        }
        let total = blocks.min(self.dev.blocks).min(MAX_REGIONS as u64 * REGION);
        let nregions = total.div_ceil(REGION);
        let moved = nregions != self.nregions;
        if total <= self.total || (moved && total - self.total < 2 * nregions + RESERVE) {
            return Ok(self.total);
        }
        self.commit()?;
        let words = total.div_ceil(64) as usize;
        self.working.resize(words, 0);
        self.committed.resize(words, 0);
        let old = (self.bitmaps, self.nregions, self.total);
        self.total = total;
        self.nregions = nregions;
        if moved {
            self.bitmaps = old.2;
            for b in self.bitmaps..self.bitmaps + 2 * nregions {
                self.mark(b, true);
            }
            if old.0 >= self.first {
                for b in old.0..old.0 + 2 * old.1 {
                    self.mark(b, false);
                }
            }
        }
        self.region_crc = [vec![0; nregions as usize], vec![0; nregions as usize]];
        self.dirty_regions = (0..nregions).collect();
        self.prev_regions = (0..nregions).collect();
        self.dirty = true;
        self.commit()?;
        Ok(self.total)
    }

    fn note(&mut self, text: String) {
        if self.notes.len() < 16 {
            say(&text);
            self.notes.push(text);
        }
    }

    fn dirty_limit(&self) -> usize {
        ((self.total / 32) as usize).clamp(64, DIRTY_NODES)
    }

    fn allocatable(&self) -> u64 {
        self.total.saturating_sub(self.busy)
    }

    fn mark(&mut self, b: u64, on: bool) {
        let (w, m) = ((b / 64) as usize, 1u64 << (b % 64));
        let was = self.working[w] & m != 0;
        let held = self.committed[w] & m != 0;
        if on && !was {
            self.working[w] |= m;
            self.used_count += 1;
            if !held {
                self.busy += 1;
            }
        } else if !on && was {
            self.working[w] &= !m;
            self.used_count -= 1;
            if !held {
                self.busy -= 1;
            }
        }
        self.dirty_regions.insert(b / REGION);
        self.dirty = true;
    }

    fn alloc_run(&mut self, want: u64, meta: bool) -> Result<(u64, u64), Error> {
        if !meta && self.allocatable() <= RESERVE + want {
            return Err(Error::NoSpace);
        }
        let start = self.first;
        let span = self.total - start;
        let mut at = self.cursor.clamp(start, self.total - 1);
        let mut scanned = 0u64;
        while scanned < span {
            let w = (at / 64) as usize;
            let busy = self.committed[w] | self.working[w];
            if busy == u64::MAX && at.is_multiple_of(64) {
                at += 64;
                scanned += 64;
            } else if self.used(at) {
                at += 1;
                scanned += 1;
            } else {
                let mut n = 1;
                while n < want && at + n < self.total && !self.used(at + n) {
                    n += 1;
                }
                for b in at..at + n {
                    self.mark(b, true);
                }
                self.cursor = at + n;
                return Ok((at, n));
            }
            if at >= self.total {
                at = start;
            }
        }
        Err(Error::NoSpace)
    }

    fn alloc(&mut self, meta: bool) -> Result<u64, Error> {
        match self.alloc_run(1, meta) {
            Ok(r) => Ok(r.0),
            Err(e) => {
                if meta {
                    self.fail("the volume ran out of room for its own records");
                }
                Err(e)
            }
        }
    }

    fn fail(&mut self, why: &str) {
        if self.failed.is_none() {
            self.failed = Some(format!("{why}; changes since the last commit are not saved"));
            self.note(String::from(why));
        }
    }

    fn release(&mut self, b: u64) {
        if !self.reserved(b) {
            self.mark(b, false);
            self.data.remove(&b);
            if let Some(c) = self.cache.remove(&b)
                && c.dirty
            {
                self.dirty_nodes = self.dirty_nodes.saturating_sub(1);
            }
        }
    }

    fn write_data(&mut self, b: u64, buf: &[u8]) -> Result<(), Error> {
        if let Some(req) = self.dev.queue(b, buf) {
            self.queued.push(req);
            QUEUED_WRITES.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        DIRECT_WRITES.fetch_add(1, Ordering::Relaxed);
        self.dev.write(b, buf)
    }

    fn landed_writes(&mut self) -> bool {
        if self.queued.is_empty() {
            return false;
        }
        poll_queue();
        let mut failed = false;
        self.queued.retain(|&r| match landed(r) {
            Some(ok) => {
                failed |= !ok;
                false
            }
            None => true,
        });
        if failed {
            self.fail("writing file data failed");
        }
        !self.queued.is_empty()
    }

    fn settle(&mut self) -> Result<(), Error> {
        if self.queued.is_empty() {
            return Ok(());
        }
        self.dev.flush()?;
        let start = timer::now();
        while self.landed_writes() && timer::ticks_to_us(timer::now().saturating_sub(start)) < SETTLE_US {}
        if self.failed.is_some() || !self.queued.is_empty() {
            return Err(Error::Io);
        }
        Ok(())
    }

    fn begin(&mut self) -> Result<(), Error> {
        self.landed_writes();
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        if self.failed.is_some() {
            return Err(Error::Io);
        }
        self.checkpoint()?;
        if self.allocatable() < OP_ROOM {
            return Err(Error::NoSpace);
        }
        Ok(())
    }

    fn checkpoint(&mut self) -> Result<(), Error> {
        let tight = self.allocatable() < 2 * OP_ROOM + RESERVE && self.busy > self.used_count;
        if !tight && (self.dirty_nodes <= self.dirty_limit() || (self.dirty_nodes <= 2 * self.dirty_limit() && self.landed_writes())) {
            return Ok(());
        }
        PARTS[12].fetch_add(1, Ordering::Relaxed);
        self.commit()
    }

    fn load(&mut self, b: u64) -> Result<(), Error> {
        self.tick += 1;
        if let Some(c) = self.cache.get_mut(&b) {
            c.used = self.tick;
            return Ok(());
        }
        if self.reserved(b) {
            return Err(Error::Io);
        }
        let mut buf = vec![0u8; BS];
        self.dev.read(b, &mut buf)?;
        let (node, level) = match decode_node(&buf, b, self.seq) {
            Ok(x) => x,
            Err(e) => {
                self.note(format!("tree block {b} is damaged"));
                return Err(e);
            }
        };
        self.cache.insert(b, Cached { node, level, dirty: false, used: self.tick });
        self.trim_cache();
        Ok(())
    }

    fn trim_cache(&mut self) {
        if self.cache.len() <= CACHE_NODES {
            return;
        }
        let flying: &[u64] = self.flight.as_ref().map_or(&[], |f| &f.nodes);
        let mut clean: Vec<(u64, u64)> = self.cache.iter().filter(|(b, c)| !c.dirty && flying.binary_search(b).is_err()).map(|(b, c)| (c.used, *b)).collect();
        clean.sort_unstable();
        let drop = (self.cache.len() - CACHE_NODES / 2).min(clean.len());
        for (_, b) in clean.into_iter().take(drop) {
            if b != self.root {
                self.cache.remove(&b);
            }
        }
    }

    fn take(&mut self, b: u64) -> Result<Cached, Error> {
        self.load(b)?;
        self.cache.remove(&b).ok_or(Error::Io)
    }

    fn put(&mut self, b: u64, mut c: Cached) {
        if !c.dirty {
            self.dirty_nodes += 1;
        }
        c.dirty = true;
        self.dirty = true;
        self.cache.insert(b, c);
    }

    fn cow(&mut self, b: u64) -> Result<u64, Error> {
        self.load(b)?;
        if !self.is_committed(b) {
            return Ok(b);
        }
        let c = self.cache.remove(&b).ok_or(Error::Io)?;
        let nb = self.alloc(true)?;
        self.release(b);
        self.put(nb, Cached { node: c.node, level: c.level, dirty: false, used: self.tick });
        Ok(nb)
    }

    fn child_index(items: &[(Key, u64)], k: &Key) -> usize {
        items.partition_point(|(sep, _)| sep <= k).saturating_sub(1)
    }

    fn get(&mut self, k: Key) -> Result<Option<Vec<u8>>, Error> {
        self.peek(k, <[u8]>::to_vec)
    }

    fn peek<R>(&mut self, k: Key, f: impl FnOnce(&[u8]) -> R) -> Result<Option<R>, Error> {
        let mut b = self.root;
        for _ in 0..64 {
            self.load(b)?;
            let c = self.cache.get(&b).ok_or(Error::Io)?;
            match &c.node {
                Node::Leaf(items) => {
                    return Ok(items.binary_search_by(|(x, _)| x.cmp(&k)).ok().map(|i| f(&items[i].1)));
                }
                Node::Inner(items) => b = items[Self::child_index(items, &k)].1,
            }
        }
        Err(Error::Io)
    }

    fn range(&mut self, from: Key, to: Key) -> Result<Vec<(Key, Vec<u8>)>, Error> {
        self.range_limit(from, to, usize::MAX)
    }

    fn range_limit(&mut self, from: Key, to: Key, max: usize) -> Result<Vec<(Key, Vec<u8>)>, Error> {
        let mut out = Vec::new();
        let root = self.root;
        self.range_at(root, from, to, &mut out, max, 0)?;
        Ok(out)
    }

    fn range_at(&mut self, b: u64, from: Key, to: Key, out: &mut Vec<(Key, Vec<u8>)>, max: usize, depth: usize) -> Result<(), Error> {
        if depth > 32 {
            return Err(Error::Io);
        }
        self.load(b)?;
        let c = self.cache.get(&b).ok_or(Error::Io)?;
        match &c.node {
            Node::Leaf(items) => {
                let s = items.partition_point(|(x, _)| *x < from);
                for (k, v) in &items[s..] {
                    if *k > to || out.len() >= max {
                        break;
                    }
                    out.push((*k, v.clone()));
                }
                Ok(())
            }
            Node::Inner(items) => {
                let first = Self::child_index(items, &from);
                let kids: Vec<u64> = items[first..].iter().take_while(|(sep, _)| *sep <= to).map(|x| x.1).collect();
                let kids = if kids.is_empty() { vec![items[first].1] } else { kids };
                for k in kids {
                    if out.len() >= max {
                        break;
                    }
                    self.range_at(k, from, to, out, max, depth + 1)?;
                }
                Ok(())
            }
        }
    }

    fn insert(&mut self, k: Key, v: Vec<u8>) -> Result<(), Error> {
        if v.len() > MAX_VALUE {
            return Err(Error::TooBig);
        }
        self.changed.insert(k.obj);
        let r = self.insert_tree(k, v);
        if r.is_err() {
            self.fail("a tree update failed");
        }
        r
    }

    fn insert_tree(&mut self, k: Key, v: Vec<u8>) -> Result<(), Error> {
        let root = self.cow(self.root)?;
        self.root = root;
        if let Some((sep, right)) = self.insert_at(root, k, v, 0)? {
            let level = self.level + 1;
            let first = self.first_key(root)?;
            let nr = self.alloc(true)?;
            self.put(nr, Cached { node: Node::Inner(vec![(first, root), (sep, right)]), level, dirty: false, used: self.tick });
            self.root = nr;
            self.level = level;
        }
        self.dirty = true;
        Ok(())
    }

    fn first_key(&mut self, b: u64) -> Result<Key, Error> {
        self.load(b)?;
        match &self.cache.get(&b).ok_or(Error::Io)?.node {
            Node::Leaf(items) => Ok(items.first().map_or(key(0, 0, 0), |x| x.0)),
            Node::Inner(items) => Ok(items[0].0),
        }
    }

    fn insert_at(&mut self, b: u64, k: Key, v: Vec<u8>, depth: usize) -> Result<Option<(Key, u64)>, Error> {
        if depth > 32 {
            return Err(Error::Io);
        }
        let mut c = self.take(b)?;
        let level = c.level;
        let split = match &mut c.node {
            Node::Leaf(items) => {
                match items.binary_search_by(|(x, _)| x.cmp(&k)) {
                    Ok(i) => items[i].1 = v,
                    Err(i) => items.insert(i, (k, v)),
                }
                if leaf_size(items) > BS {
                    let half = leaf_size(items) / 2;
                    let mut acc = HDR;
                    let mut at = 0;
                    while at < items.len() - 1 && acc + LEAF_ITEM + items[at].1.len() <= half {
                        acc += LEAF_ITEM + items[at].1.len();
                        at += 1;
                    }
                    let at = at.max(1);
                    let right = items.split_off(at);
                    Some(Node::Leaf(right))
                } else {
                    None
                }
            }
            Node::Inner(items) => {
                let i = Self::child_index(items, &k);
                let child = items[i].1;
                let nc = match self.cow(child) {
                    Ok(x) => x,
                    Err(e) => {
                        self.cache.insert(b, c);
                        return Err(e);
                    }
                };
                items[i].1 = nc;
                match self.insert_at(nc, k, v, depth + 1) {
                    Ok(Some((sep, right))) => items.insert(i + 1, (sep, right)),
                    Ok(None) => {}
                    Err(e) => {
                        self.put(b, c);
                        return Err(e);
                    }
                }
                if inner_size(items.len()) > BS {
                    let right = items.split_off(items.len() / 2);
                    Some(Node::Inner(right))
                } else {
                    None
                }
            }
        };
        self.put(b, c);
        let Some(right) = split else { return Ok(None) };
        let sep = match &right {
            Node::Leaf(items) => items[0].0,
            Node::Inner(items) => items[0].0,
        };
        let nb = self.alloc(true)?;
        self.put(nb, Cached { node: right, level, dirty: false, used: self.tick });
        Ok(Some((sep, nb)))
    }

    fn remove(&mut self, k: Key) -> Result<bool, Error> {
        if self.get(k)?.is_none() {
            return Ok(false);
        }
        self.changed.insert(k.obj);
        let r = self.remove_tree(k);
        if r.is_err() {
            self.fail("a tree update failed");
        }
        r.map(|_| true)
    }

    fn remove_tree(&mut self, k: Key) -> Result<(), Error> {
        let root = self.cow(self.root)?;
        self.root = root;
        self.remove_at(root, k, 0)?;
        loop {
            let c = self.take(self.root)?;
            match &c.node {
                Node::Inner(items) if items.len() == 1 => {
                    let only = items[0].1;
                    let old = self.root;
                    if c.dirty {
                        self.dirty_nodes = self.dirty_nodes.saturating_sub(1);
                    }
                    self.mark(old, false);
                    self.root = only;
                    self.level = self.level.saturating_sub(1);
                }
                _ => {
                    self.cache.insert(self.root, c);
                    break;
                }
            }
        }
        self.dirty = true;
        Ok(())
    }

    fn remove_at(&mut self, b: u64, k: Key, depth: usize) -> Result<bool, Error> {
        if depth > 32 {
            return Err(Error::Io);
        }
        let mut c = self.take(b)?;
        let empty = match &mut c.node {
            Node::Leaf(items) => {
                if let Ok(i) = items.binary_search_by(|(x, _)| x.cmp(&k)) {
                    items.remove(i);
                }
                items.is_empty()
            }
            Node::Inner(items) => {
                let i = Self::child_index(items, &k);
                let child = items[i].1;
                let nc = match self.cow(child) {
                    Ok(x) => x,
                    Err(e) => {
                        self.cache.insert(b, c);
                        return Err(e);
                    }
                };
                items[i].1 = nc;
                let gone = match self.remove_at(nc, k, depth + 1) {
                    Ok(g) => g,
                    Err(e) => {
                        self.put(b, c);
                        return Err(e);
                    }
                };
                if gone && items.len() > 1 {
                    self.release(nc);
                    items.remove(i);
                }
                items.is_empty()
            }
        };
        self.put(b, c);
        Ok(empty)
    }

    pub fn commit(&mut self) -> Result<(), Error> {
        self.land_now()?;
        if !self.dirty || self.read_only {
            return Ok(());
        }
        if self.failed.is_some() {
            return Err(Error::Io);
        }
        let r = self.commit_inner();
        if let Err(e) = &r {
            self.failed = Some(format!("a commit failed ({}); changes since the last commit are not saved", e.text()));
            self.note(format!("commit {} failed: {}", self.seq + 1, e.text()));
        }
        r
    }

    fn land_now(&mut self) -> Result<(), Error> {
        let start = timer::now();
        while self.flight.is_some() {
            if !self.advance() && timer::ticks_to_us(timer::now().saturating_sub(start)) >= SETTLE_US
                && let Some(f) = self.flight.take()
            {
                self.lost(f);
            }
        }
        if self.failed.is_some() { Err(Error::Io) } else { Ok(()) }
    }

    fn send(&mut self, b: u64, buf: &[u8], reqs: &mut Vec<u64>, waiting: &mut Vec<(u64, Vec<u8>)>) -> Result<(), Error> {
        if waiting.is_empty()
            && let Some(r) = self.dev.queue(b, buf)
        {
            reqs.push(r);
            return Ok(());
        }
        if self.dev.queues() {
            COMMIT_WAITS.fetch_add(1, Ordering::Relaxed);
            waiting.push((b, buf.to_vec()));
            return Ok(());
        }
        COMMIT_DIRECT.fetch_add(1, Ordering::Relaxed);
        self.dev.write(b, buf)
    }

    fn launch(&mut self) -> Result<(), Error> {
        let r = self.launch_inner();
        if let Err(e) = &r {
            self.fail("a commit could not be sent");
            self.note(format!("commit {} failed: {}", self.seq + 1, e.text()));
        }
        r
    }

    fn launch_inner(&mut self) -> Result<(), Error> {
        let seq = self.seq + 1;
        let mut dirty: Vec<u64> = self.cache.iter().filter(|(_, c)| c.dirty).map(|(b, _)| *b).collect();
        dirty.sort_unstable();
        let mut reqs = Vec::new();
        let mut waiting = Vec::new();
        let mut i = 0;
        while i < dirty.len() {
            let mut j = i + 1;
            while j < dirty.len() && dirty[j] == dirty[j - 1] + 1 && j - i < MAX_RUN {
                j += 1;
            }
            let mut buf = Vec::with_capacity((j - i) * BS);
            for &b in &dirty[i..j] {
                let c = self.cache.get(&b).ok_or(Error::Io)?;
                buf.extend_from_slice(&encode_node(&c.node, c.level, seq, b));
            }
            if let Err(e) = self.send(dirty[i], &buf, &mut reqs, &mut waiting) {
                reqs.into_iter().for_each(abandon);
                return Err(e);
            }
            i = j;
        }
        let copy = seq % 2;
        let regions: BTreeSet<u64> = self.dirty_regions.union(&self.prev_regions).copied().collect();
        for &r in &regions {
            let blk = region_bytes(&self.working, r, self.total);
            self.region_crc[copy as usize][r as usize] = crc32c(&blk);
            if let Err(e) = self.send(self.bitmaps + copy * self.nregions + r, &blk, &mut reqs, &mut waiting) {
                reqs.into_iter().for_each(abandon);
                return Err(e);
            }
        }
        let crcs = self.region_crc[copy as usize].clone();
        let sb = superblock(seq, self.total, self.root, self.level, self.nregions, self.next_ino, self.created, &self.label, &crcs, (self.bitmaps, self.first));
        let snapshot = self.working.clone();
        for (c, w) in self.committed.iter_mut().zip(&self.working) {
            *c |= *w;
        }
        self.prev_regions = core::mem::take(&mut self.dirty_regions);
        for b in &dirty {
            if let Some(c) = self.cache.get_mut(b) {
                c.dirty = false;
            }
        }
        PARTS[7].fetch_add(dirty.len() as u64, Ordering::Relaxed);
        PARTS[9].fetch_add(regions.len() as u64, Ordering::Relaxed);
        self.dirty_nodes = 0;
        self.dirty = false;
        let changed = core::mem::take(&mut self.changed);
        self.flight = Some(Flight { seq, reqs, waiting, sb: Some(sb), sb_req: None, copy, snapshot, nodes: dirty, changed });
        Ok(())
    }

    fn advance(&mut self) -> bool {
        let Some(mut f) = self.flight.take() else { return false };
        poll_queue();
        let mut sent = 0;
        for (b, buf) in &f.waiting {
            match self.dev.queue(*b, buf) {
                Some(r) => {
                    f.reqs.push(r);
                    sent += 1;
                }
                None => break,
            }
        }
        f.waiting.drain(..sent);
        let mut bad = false;
        f.reqs.retain(|&r| match landed(r) {
            Some(ok) => {
                bad |= !ok;
                false
            }
            None => true,
        });
        if bad {
            return self.lost(f);
        }
        if !f.reqs.is_empty() || !f.waiting.is_empty() {
            self.flight = Some(f);
            return false;
        }
        if let Some(sb) = f.sb.take() {
            match self.dev.queue(f.copy, &sb) {
                Some(r) => {
                    f.sb_req = Some(r);
                    self.flight = Some(f);
                    return false;
                }
                None if self.dev.queues() => {
                    COMMIT_WAITS.fetch_add(1, Ordering::Relaxed);
                    f.sb = Some(sb);
                    self.flight = Some(f);
                    return false;
                }
                None => {
                    COMMIT_DIRECT.fetch_add(1, Ordering::Relaxed);
                    if self.dev.write(f.copy, &sb).is_err() {
                        return self.lost(f);
                    }
                }
            }
        }
        if let Some(r) = f.sb_req {
            match landed(r) {
                None => {
                    self.flight = Some(f);
                    return false;
                }
                Some(false) => {
                    f.sb_req = None;
                    return self.lost(f);
                }
                Some(true) => f.sb_req = None,
            }
        }
        self.seq = f.seq;
        let mut freed = 0u64;
        for ((c, s), w) in self.committed.iter_mut().zip(&f.snapshot).zip(&self.working) {
            freed += (*c & !*s & !*w).count_ones() as u64;
            *c = *s;
        }
        self.busy = self.busy.saturating_sub(freed);
        self.last_commit = timer::now();
        self.commits += 1;
        PARTS[10].fetch_add(1, Ordering::Relaxed);
        PARTS[13].fetch_add(1, Ordering::Relaxed);
        self.trim_cache();
        woke();
        true
    }

    fn lost(&mut self, f: Flight) -> bool {
        for r in f.reqs.iter().chain(f.sb_req.iter()) {
            abandon(*r);
        }
        self.fail("a commit failed");
        self.note(if cfg!(feature = "wyse") {
            format!("commit {} failed while the disk wrote it", f.seq)
        } else {
            format!("commit {} failed while the card wrote it", f.seq)
        });
        woke();
        true
    }

    fn commit_inner(&mut self) -> Result<(), Error> {
        let t = timer::now();
        self.settle()?;
        part(0, t);
        let seq = self.seq + 1;
        let mut dirty: Vec<u64> = self.cache.iter().filter(|(_, c)| c.dirty).map(|(b, _)| *b).collect();
        dirty.sort_unstable();
        let mut i = 0;
        while i < dirty.len() {
            let mut j = i + 1;
            while j < dirty.len() && dirty[j] == dirty[j - 1] + 1 && j - i < MAX_RUN {
                j += 1;
            }
            let e = timer::now();
            let mut buf = Vec::with_capacity((j - i) * BS);
            for &b in &dirty[i..j] {
                let c = self.cache.get(&b).ok_or(Error::Io)?;
                buf.extend_from_slice(&encode_node(&c.node, c.level, seq, b));
            }
            let w = part(1, e);
            self.dev.write(dirty[i], &buf)?;
            part(2, w);
            PARTS[8].fetch_add(1, Ordering::Relaxed);
            i = j;
        }
        let t = timer::now();
        let copy = seq % 2;
        let regions: BTreeSet<u64> = self.dirty_regions.union(&self.prev_regions).copied().collect();
        for &r in &regions {
            let blk = region_bytes(&self.working, r, self.total);
            self.region_crc[copy as usize][r as usize] = crc32c(&blk);
            self.dev.write(self.bitmaps + copy * self.nregions + r, &blk)?;
            PARTS[9].fetch_add(1, Ordering::Relaxed);
        }
        let t = part(3, t);
        self.dev.flush()?;
        let t = part(4, t);
        let crcs = self.region_crc[copy as usize].clone();
        let sb = superblock(seq, self.total, self.root, self.level, self.nregions, self.next_ino, self.created, &self.label, &crcs, (self.bitmaps, self.first));
        self.dev.write(copy, &sb)?;
        let t = part(5, t);
        self.dev.flush()?;
        part(6, t);
        PARTS[7].fetch_add(dirty.len() as u64, Ordering::Relaxed);
        PARTS[10].fetch_add(1, Ordering::Relaxed);
        self.seq = seq;
        self.committed.copy_from_slice(&self.working);
        self.busy = self.used_count;
        self.prev_regions = core::mem::take(&mut self.dirty_regions);
        for b in dirty {
            if let Some(c) = self.cache.get_mut(&b) {
                c.dirty = false;
            }
        }
        self.dirty_nodes = 0;
        self.dirty = false;
        self.changed.clear();
        self.last_commit = timer::now();
        self.commits += 1;
        self.trim_cache();
        Ok(())
    }

    fn inode(&mut self, ino: u64) -> Result<Inode, Error> {
        self.peek(key(ino, K_INODE, 0), Inode::decode)?.ok_or(Error::NotFound)?
    }

    fn set_inode(&mut self, ino: u64, n: &Inode) -> Result<(), Error> {
        self.insert(key(ino, K_INODE, 0), n.encode())
    }

    fn dir_inode(&mut self, ino: u64) -> Result<Inode, Error> {
        let n = self.inode(ino)?;
        if !n.is_dir() {
            return Err(Error::NotDirectory);
        }
        Ok(n)
    }

    fn find(&mut self, dir: u64, name: &str) -> Result<Option<(u64, u8)>, Error> {
        Ok(self.peek(key(dir, K_DIRENT, name_hash(name)), |v| dirent_find(v, name))?.flatten())
    }

    fn add_entry(&mut self, dir: u64, name: &str, ino: u64, t: u8) -> Result<(), Error> {
        let k = key(dir, K_DIRENT, name_hash(name));
        let mut list = self.get(k)?.map(|v| dirent_types(&v)).unwrap_or_default();
        if list.iter().any(|(n, _, _)| n == name) {
            return Err(Error::Exists);
        }
        list.push((String::from(name), ino, t));
        let v = encode_dirents(&list);
        if v.len() > MAX_VALUE {
            return Err(Error::NoSpace);
        }
        self.insert(k, v)
    }

    fn drop_entry(&mut self, dir: u64, name: &str) -> Result<(), Error> {
        let k = key(dir, K_DIRENT, name_hash(name));
        let mut list = self.get(k)?.map(|v| dirent_types(&v)).unwrap_or_default();
        let before = list.len();
        list.retain(|(n, _, _)| n != name);
        if list.len() == before {
            return Err(Error::NotFound);
        }
        if list.is_empty() { self.remove(k).map(|_| ()) } else { self.insert(k, encode_dirents(&list)) }
    }

    fn dir_empty(&mut self, dir: u64) -> Result<bool, Error> {
        Ok(self.range(key(dir, K_DIRENT, 0), key(dir, K_DIRENT, u64::MAX))?.is_empty())
    }

    fn type_of(mode: u32) -> u8 {
        ((mode & S_IFMT) >> 12) as u8
    }

    fn touch_dir(&mut self, dir: u64, nlink: i32) -> Result<(), Error> {
        let mut d = self.inode(dir)?;
        let t = now_ns();
        d.mtime = t;
        d.ctime = t;
        d.nlink = (d.nlink as i64 + nlink as i64).max(0) as u32;
        self.set_inode(dir, &d)
    }

    pub fn make(&mut self, dir: u64, name: &str, mode: u32, uid: u32, gid: u32) -> Result<u64, Error> {
        self.begin()?;
        if !valid_name(name) {
            return Err(Error::InvalidName);
        }
        self.dir_inode(dir)?;
        if self.find(dir, name)?.is_some() {
            return Err(Error::Exists);
        }
        if self.allocatable() <= RESERVE {
            return Err(Error::NoSpace);
        }
        let ino = self.next_ino;
        self.next_ino += 1;
        let mut n = Inode::new(mode, uid, gid, dir);
        if n.is_dir() {
            n.nlink = 2;
        }
        self.set_inode(ino, &n)?;
        self.add_entry(dir, name, ino, Self::type_of(mode))?;
        self.touch_dir(dir, if n.is_dir() { 1 } else { 0 })?;
        Ok(ino)
    }

    fn free_some(&mut self, ino: u64, from_block: u64, max: usize) -> Result<bool, Error> {
        let first_chunk = from_block / CHUNK;
        let mut items = self.range_limit(key(ino, K_DATA, first_chunk), key(ino, K_DATA, u64::MAX), max + 1)?;
        let more = items.len() > max;
        items.truncate(max);
        for (k, v) in items {
            let mut e = chunk_entries(&v);
            let base = k.off * CHUNK;
            let mut changed = false;
            for (i, x) in e.iter_mut().enumerate() {
                if base + i as u64 >= from_block && x.0 != 0 {
                    self.release(x.0);
                    *x = (0, 0);
                    changed = true;
                }
            }
            if !changed {
                continue;
            }
            if e.iter().all(|x| x.0 == 0) {
                self.remove(k)?;
            } else {
                self.insert(k, encode_chunk(&e))?;
            }
        }
        Ok(!more)
    }

    fn reap(&mut self) -> Result<(), Error> {
        let mut next = 0;
        loop {
            let list = self.range_limit(key(0, K_ORPHAN, next), key(0, K_ORPHAN, u64::MAX), 1)?;
            let Some((k, v)) = list.into_iter().next() else { return Ok(()) };
            let ino = k.off;
            if self.kept.contains(&ino) {
                if ino == u64::MAX {
                    return Ok(());
                }
                next = ino + 1;
                continue;
            }
            let target = if v.len() >= 8 { le64(&v, 0) } else { u64::MAX };
            let from = if target == u64::MAX { 0 } else { target.div_ceil(BSU) };
            if self.free_some(ino, from, BATCH)? {
                if target == u64::MAX {
                    self.remove(key(ino, K_INODE, 0))?;
                }
                self.remove(k)?;
            }
            self.checkpoint()?;
        }
    }

    fn reap_now(&mut self) -> Result<(), Error> {
        let r = self.reap();
        if let Err(e) = &r {
            let why = format!("finishing a delete failed ({})", e.text());
            self.fail(&why);
        }
        r
    }

    fn read_block(&mut self, phys: u64, crc: Option<u32>) -> Result<Vec<u8>, Error> {
        self.tick += 1;
        if let Some((b, used)) = self.data.get_mut(&phys) {
            *used = self.tick;
            return Ok(b.clone());
        }
        let mut b = vec![0u8; BS];
        self.dev.read(phys, &mut b)?;
        if crc.is_some_and(|c| crc32c(&b) != c) {
            self.dev.read(phys, &mut b)?;
            if crc.is_some_and(|c| crc32c(&b) != c) {
                self.note(format!("data block {phys} failed its checksum twice"));
                return Err(Error::Io);
            }
            self.note(format!("data block {phys} failed its checksum once and matched when read again"));
        }
        self.cache_data(phys, b.clone());
        Ok(b)
    }

    fn cache_data(&mut self, phys: u64, b: Vec<u8>) {
        self.tick += 1;
        self.data.insert(phys, (b, self.tick));
        if self.data.len() > CACHE_DATA {
            let mut ages: Vec<(u64, u64)> = self.data.iter().map(|(p, (_, u))| (*u, *p)).collect();
            ages.sort_unstable();
            for (_, p) in ages.into_iter().take(CACHE_DATA / 4) {
                self.data.remove(&p);
            }
        }
    }

    fn read_at(&mut self, ino: u64, off: u64, buf: &mut [u8]) -> Result<usize, Error> {
        let n = self.inode(ino)?;
        if n.is_dir() {
            return Err(Error::IsDirectory);
        }
        if off >= n.size {
            return Ok(0);
        }
        let len = (buf.len() as u64).min(n.size - off) as usize;
        let sums = n.mode & NOSUM == 0;
        let mut done = 0usize;
        let mut chunk_cache: Option<(u64, Vec<(u64, u32)>)> = None;
        while done < len {
            let pos = off + done as u64;
            let fb = pos / BSU;
            let in_block = (pos % BSU) as usize;
            let c = fb / CHUNK;
            if chunk_cache.as_ref().is_none_or(|x| x.0 != c) {
                let e = self.get(key(ino, K_DATA, c))?.map(|v| chunk_entries(&v)).unwrap_or_default();
                chunk_cache = Some((c, e));
            }
            let entries = &chunk_cache.as_ref().ok_or(Error::Io)?.1;
            let idx = (fb % CHUNK) as usize;
            let (phys, crc) = entries.get(idx).copied().unwrap_or((0, 0));
            if phys == 0 {
                let n = (BS - in_block).min(len - done);
                buf[done..done + n].fill(0);
                done += n;
                continue;
            }
            if in_block == 0 && len - done >= 2 * BS {
                let mut run = 1usize;
                while idx + run < entries.len() && entries[idx + run].0 == phys + run as u64 && (run + 1) * BS <= len - done && run < MAX_RUN {
                    run += 1;
                }
                if run > 1 {
                    let mut tmp = vec![0u8; run * BS];
                    self.dev.read(phys, &mut tmp)?;
                    if !sums || (0..run).all(|r| crc32c(&tmp[r * BS..(r + 1) * BS]) == entries[idx + r].1) {
                        buf[done..done + run * BS].copy_from_slice(&tmp);
                        done += run * BS;
                        continue;
                    }
                }
            }
            let blk = self.read_block(phys, sums.then_some(crc))?;
            let n = (BS - in_block).min(len - done);
            buf[done..done + n].copy_from_slice(&blk[in_block..in_block + n]);
            done += n;
        }
        Ok(len)
    }

    fn write_at(&mut self, ino: u64, off: u64, data: &[u8]) -> Result<usize, Error> {
        self.begin()?;
        let mut n = self.inode(ino)?;
        if n.is_dir() {
            return Err(Error::IsDirectory);
        }
        if data.is_empty() {
            return Ok(0);
        }
        let end = off.checked_add(data.len() as u64).ok_or(Error::TooBig)?;
        let mut done = 0usize;
        while done < data.len() {
            if done > 0 && self.checkpoint().is_err() {
                return Ok(done);
            }
            let pos = off + done as u64;
            let c = pos / BSU / CHUNK;
            let chunk_end = ((c + 1) * CHUNK * BSU).min(end);
            let piece = (chunk_end - pos) as usize;
            match self.write_chunk(ino, c, pos, &data[done..done + piece]) {
                Ok(()) => {
                    done += piece;
                    n.size = n.size.max(pos + piece as u64);
                    let t = now_ns();
                    n.mtime = t;
                    n.ctime = t;
                    self.set_inode(ino, &n)?;
                }
                Err(_) if done > 0 => return Ok(done),
                Err(e) => return Err(e),
            }
        }
        Ok(data.len())
    }

    fn write_chunk(&mut self, ino: u64, c: u64, pos: u64, data: &[u8]) -> Result<(), Error> {
        let sums = self.inode(ino)?.mode & NOSUM == 0;
        let k = key(ino, K_DATA, c);
        let mut e = self.get(k)?.map(|v| chunk_entries(&v)).unwrap_or_default();
        e.resize(CHUNK as usize, (0, 0));
        let first = (pos / BSU) % CHUNK;
        let last = ((pos + data.len() as u64 - 1) / BSU) % CHUNK;
        let mut need_new = 0u64;
        for i in first..=last {
            let (old, _) = e[i as usize];
            if old == 0 || self.is_committed(old) {
                need_new += 1;
            }
        }
        let mut fresh: Vec<u64> = Vec::with_capacity(need_new as usize);
        while (fresh.len() as u64) < need_new {
            match self.alloc_run(need_new - fresh.len() as u64, false) {
                Ok((at, got)) => fresh.extend(at..at + got),
                Err(err) => {
                    for b in fresh {
                        self.mark(b, false);
                    }
                    return Err(err);
                }
            }
        }
        let mut fresh = fresh.into_iter();
        let mut plan: Vec<Piece> = Vec::with_capacity((last - first + 1) as usize);
        for i in first..=last {
            let bstart = (c * CHUNK + i) * BSU;
            let from = pos.max(bstart);
            let to = (pos + data.len() as u64).min(bstart + BSU);
            let (old, crc) = e[i as usize];
            let base = if to - from == BSU || old == 0 {
                None
            } else {
                match self.read_block(old, sums.then_some(crc)) {
                    Ok(b) => Some(b),
                    Err(err) => {
                        for b in fresh {
                            self.mark(b, false);
                        }
                        return Err(err);
                    }
                }
            };
            let target = if old != 0 && !self.is_committed(old) {
                old
            } else {
                let nb = fresh.next().ok_or(Error::Io)?;
                if old != 0 {
                    self.release(old);
                }
                nb
            };
            plan.push((target, i, from, to, base));
        }
        plan.sort_by_key(|p| p.0);
        let mut at = 0;
        while at < plan.len() {
            let mut end = at + 1;
            while end < plan.len() && plan[end].0 == plan[end - 1].0 + 1 {
                end += 1;
            }
            let mut buf = Vec::with_capacity((end - at) * BS);
            for (target, i, from, to, base) in &mut plan[at..end] {
                let start = buf.len();
                let src = &data[(*from - pos) as usize..(*to - pos) as usize];
                if *to - *from == BSU {
                    buf.extend_from_slice(src);
                } else {
                    match base.take() {
                        Some(b) => buf.extend_from_slice(&b[..BS]),
                        None => buf.resize(start + BS, 0),
                    }
                    let off = start + (*from - (c * CHUNK + *i) * BSU) as usize;
                    buf[off..off + src.len()].copy_from_slice(src);
                }
                e[*i as usize] = (*target, crc32c(&buf[start..start + BS]));
            }
            if let Err(err) = self.write_data(plan[at].0, &buf) {
                self.fail("writing file data failed");
                return Err(err);
            }
            for (n, p) in plan[at..end].iter().enumerate() {
                if self.data.contains_key(&p.0) {
                    self.cache_data(p.0, buf[n * BS..(n + 1) * BS].to_vec());
                }
            }
            at = end;
        }
        self.insert(k, encode_chunk(&e))
    }

    fn truncate_to(&mut self, ino: u64, size: u64) -> Result<(), Error> {
        self.begin()?;
        let mut n = self.inode(ino)?;
        if n.is_dir() {
            return Err(Error::IsDirectory);
        }
        let shrink = size < n.size;
        if shrink && !size.is_multiple_of(BSU) {
            let fb = size / BSU;
            let c = fb / CHUNK;
            let e = self.get(key(ino, K_DATA, c))?.map(|v| chunk_entries(&v)).unwrap_or_default();
            if let Some(&(phys, _)) = e.get((fb % CHUNK) as usize)
                && phys != 0
            {
                let tail = vec![0u8; (BSU - size % BSU) as usize];
                self.write_chunk(ino, c, size, &tail)?;
            }
        }
        n.size = size;
        let t = now_ns();
        n.mtime = t;
        n.ctime = t;
        self.set_inode(ino, &n)?;
        if shrink {
            let from = size.div_ceil(BSU);
            let left = self.range_limit(key(ino, K_DATA, from / CHUNK), key(ino, K_DATA, u64::MAX), 1)?;
            if !left.is_empty() && self.kept.contains(&ino) {
                while !self.free_some(ino, from, BATCH)? {
                    self.checkpoint()?;
                }
            } else if !left.is_empty() {
                self.insert(key(0, K_ORPHAN, ino), size.to_le_bytes().to_vec())?;
                self.reap_now()?;
            }
        }
        Ok(())
    }

    fn unlink_entry(&mut self, dir: u64, name: &str) -> Result<(), Error> {
        let (ino, _) = self.find(dir, name)?.ok_or(Error::NotFound)?;
        let mut n = self.inode(ino)?;
        if n.is_dir() {
            if !self.dir_empty(ino)? {
                return Err(Error::NotEmpty);
            }
            self.drop_entry(dir, name)?;
            self.remove(key(ino, K_INODE, 0))?;
            return self.touch_dir(dir, -1);
        }
        self.drop_entry(dir, name)?;
        n.nlink = n.nlink.saturating_sub(1);
        n.ctime = now_ns();
        self.set_inode(ino, &n)?;
        if n.nlink == 0 {
            self.insert(key(0, K_ORPHAN, ino), u64::MAX.to_le_bytes().to_vec())?;
        }
        self.touch_dir(dir, 0)
    }

    fn unlink(&mut self, dir: u64, name: &str) -> Result<(), Error> {
        self.begin()?;
        self.unlink_entry(dir, name)?;
        self.reap_now()
    }

    fn unlink_keeping(&mut self, dir: u64, name: &str) -> Result<bool, Error> {
        self.begin()?;
        let (ino, _) = self.find(dir, name)?.ok_or(Error::NotFound)?;
        if self.inode(ino)?.is_dir() {
            return Err(Error::Unsupported);
        }
        self.unlink_entry(dir, name)?;
        let gone = self.inode(ino)?.nlink == 0;
        if gone {
            self.kept.insert(ino);
        }
        Ok(gone)
    }

    fn drop_keeping(&mut self, ino: u64) -> Result<(), Error> {
        if !self.kept.remove(&ino) {
            return Ok(());
        }
        self.begin()?;
        self.reap_now()
    }

    fn is_inside(&mut self, mut dir: u64, ancestor: u64) -> Result<bool, Error> {
        for _ in 0..4096 {
            if dir == ancestor {
                return Ok(true);
            }
            if dir == ROOT_INO {
                return Ok(false);
            }
            dir = self.inode(dir)?.parent;
        }
        Err(Error::Io)
    }

    fn rename_entry(&mut self, dir: u64, name: &str, to_dir: u64, to_name: &str) -> Result<(), Error> {
        self.begin()?;
        if !valid_name(to_name) {
            return Err(Error::InvalidName);
        }
        let (ino, t) = self.find(dir, name)?.ok_or(Error::NotFound)?;
        self.dir_inode(to_dir)?;
        let mut n = self.inode(ino)?;
        if n.is_dir() && to_dir != dir && self.is_inside(to_dir, ino)? {
            return Err(Error::InvalidName);
        }
        if let Some((other, _)) = self.find(to_dir, to_name)? {
            if other == ino {
                return Ok(());
            }
            let o = self.inode(other)?;
            match (n.is_dir(), o.is_dir()) {
                (true, false) => return Err(Error::NotDirectory),
                (false, true) => return Err(Error::IsDirectory),
                _ => {}
            }
            self.unlink_entry(to_dir, to_name)?;
        }
        self.drop_entry(dir, name)?;
        self.add_entry(to_dir, to_name, ino, t)?;
        if n.is_dir() && dir != to_dir {
            n.parent = to_dir;
            self.touch_dir(dir, -1)?;
            self.touch_dir(to_dir, 1)?;
        } else {
            self.touch_dir(dir, 0)?;
            if dir != to_dir {
                self.touch_dir(to_dir, 0)?;
            }
        }
        n.ctime = now_ns();
        self.set_inode(ino, &n)?;
        self.reap_now()
    }

    pub fn check(&mut self) -> Result<String, String> {
        let mut seen = vec![0u64; self.working.len()];
        let fd = self.first;
        for b in (0..fd).chain(self.bitmaps.max(fd)..(self.bitmaps + 2 * self.nregions).max(fd)) {
            seen[(b / 64) as usize] |= 1 << (b % 64);
        }
        let mut nodes = 0u64;
        let mut stack = vec![(self.root, self.level, None::<Key>, None::<Key>)];
        let mut inodes: BTreeMap<u64, Inode> = BTreeMap::new();
        let mut entries: Vec<(u64, String, u64, u8)> = Vec::new();
        let mut data_items = 0u64;
        let mut data_end: BTreeMap<u64, u64> = BTreeMap::new();
        let mut orphans: BTreeMap<u64, u64> = BTreeMap::new();
        let claim = |seen: &mut Vec<u64>, b: u64, what: &str| -> Result<(), String> {
            if b < fd || b >= self.total {
                return Err(format!("{what} points outside the volume ({b})"));
            }
            let (w, m) = ((b / 64) as usize, 1u64 << (b % 64));
            if seen[w] & m != 0 {
                return Err(format!("block {b} is used twice ({what})"));
            }
            seen[w] |= m;
            Ok(())
        };
        while let Some((b, level, lo, hi)) = stack.pop() {
            claim(&mut seen, b, "a tree node")?;
            nodes += 1;
            let (node, lvl) = match self.cache.get(&b) {
                Some(c) => (c.node.clone(), c.level),
                None => {
                    let mut buf = vec![0u8; BS];
                    self.dev.read(b, &mut buf).map_err(|e| format!("cannot read block {b}: {}", e.text()))?;
                    decode_node(&buf, b, self.seq).map_err(|_| format!("tree node {b} is damaged"))?
                }
            };
            if lvl != level {
                return Err(format!("tree node {b} has level {lvl}, expected {level}"));
            }
            match node {
                Node::Leaf(items) => {
                    for w in items.windows(2) {
                        if w[0].0 >= w[1].0 {
                            return Err(format!("keys out of order in node {b}"));
                        }
                    }
                    for (k, v) in items {
                        if lo.is_some_and(|l| k < l) || hi.is_some_and(|h| k >= h) {
                            return Err(format!("key {k:?} is in the wrong node {b}"));
                        }
                        match k.kind {
                            K_INODE => {
                                inodes.insert(k.obj, Inode::decode(&v).map_err(|_| format!("inode {} is damaged", k.obj))?);
                            }
                            K_DIRENT => {
                                for (name, ino, t) in dirent_types(&v) {
                                    if name_hash(&name) != k.off {
                                        return Err(format!("entry {name} in directory {} has the wrong hash", k.obj));
                                    }
                                    entries.push((k.obj, name, ino, t));
                                }
                            }
                            K_DATA => {
                                data_items += 1;
                                let e = chunk_entries(&v);
                                if e.iter().all(|x| x.0 == 0) {
                                    return Err(format!("inode {} has an empty data map", k.obj));
                                }
                                for (i, (phys, _)) in e.iter().enumerate() {
                                    if *phys != 0 {
                                        claim(&mut seen, *phys, "file data")?;
                                        let end = data_end.entry(k.obj).or_default();
                                        *end = (*end).max(k.off * CHUNK + i as u64 + 1);
                                    }
                                }
                            }
                            K_ORPHAN => {
                                orphans.insert(k.off, if v.len() >= 8 { le64(&v, 0) } else { u64::MAX });
                            }
                            other => return Err(format!("unknown item kind {other}")),
                        }
                    }
                }
                Node::Inner(items) => {
                    if level == 0 {
                        return Err(format!("inner node {b} at level 0"));
                    }
                    for (i, (sep, child)) in items.iter().enumerate() {
                        let clo = if i == 0 { lo } else { Some(*sep) };
                        let chi = items.get(i + 1).map(|x| x.0).or(hi);
                        stack.push((*child, level - 1, clo, chi));
                    }
                }
            }
        }
        for (i, (s, w)) in seen.iter().zip(&self.working).enumerate() {
            if s & !w != 0 {
                let bit = (s & !w).trailing_zeros() as u64;
                return Err(format!("block {} is in use but marked free", i as u64 * 64 + bit));
            }
        }
        let leaked: u64 = seen.iter().zip(&self.working).map(|(s, w)| (w & !s).count_ones() as u64).sum();
        if leaked > 0 {
            return Err(format!("{leaked} blocks are marked in use but nothing uses them"));
        }
        let mut links: BTreeMap<u64, u32> = BTreeMap::new();
        let mut subdirs: BTreeMap<u64, u32> = BTreeMap::new();
        for (dir, name, ino, t) in &entries {
            let d = inodes.get(dir).ok_or(format!("entry {name} is in a missing directory {dir}"))?;
            if !d.is_dir() {
                return Err(format!("entry {name} is inside a file ({dir})"));
            }
            let n = inodes.get(ino).ok_or(format!("entry {name} in directory {dir} points to a missing inode {ino}"))?;
            if Self::type_of(n.mode) != *t {
                return Err(format!("entry {name} has the wrong type"));
            }
            *links.entry(*ino).or_default() += 1;
            if n.is_dir() {
                if n.parent != *dir {
                    return Err(format!("directory {name} ({ino}) records parent {} but is in {dir}", n.parent));
                }
                *subdirs.entry(*dir).or_default() += 1;
            }
        }
        for (ino, end) in &data_end {
            let n = inodes.get(ino).ok_or(format!("file data belongs to a missing inode {ino}"))?;
            if n.is_dir() {
                return Err(format!("directory {ino} has file data"));
            }
            if *end > n.size.div_ceil(BSU) && !orphans.contains_key(ino) {
                return Err(format!("inode {ino} has data past its end"));
            }
        }
        for (ino, target) in &orphans {
            let n = inodes.get(ino).ok_or(format!("pending delete of a missing inode {ino}"))?;
            if *target == u64::MAX && n.nlink != 0 {
                return Err(format!("inode {ino} is pending delete but still linked"));
            }
        }
        for (ino, n) in &inodes {
            if *ino == ROOT_INO {
                continue;
            }
            let l = links.get(ino).copied().unwrap_or(0);
            if n.nlink == 0 {
                if l != 0 || orphans.get(ino) != Some(&u64::MAX) {
                    return Err(format!("inode {ino} has no links but is not pending delete"));
                }
                continue;
            }
            if l == 0 {
                return Err(format!("inode {ino} is not in any directory"));
            }
            let want = if n.is_dir() { 2 + subdirs.get(ino).copied().unwrap_or(0) } else { l };
            if n.is_dir() && l != 1 {
                return Err(format!("directory {ino} appears {l} times"));
            }
            if n.nlink != want {
                return Err(format!("inode {ino} has link count {} but {want} links", n.nlink));
            }
        }
        let root = inodes.get(&ROOT_INO).ok_or("the root directory is missing")?;
        if root.nlink != 2 + subdirs.get(&ROOT_INO).copied().unwrap_or(0) {
            return Err(format!("the root has link count {}", root.nlink));
        }
        if self.next_ino <= inodes.keys().last().copied().unwrap_or(0) {
            return Err(String::from("the next inode number is already in use"));
        }
        Ok(format!("{} inodes, {} tree nodes, {} data maps, {} blocks free", inodes.len(), nodes, data_items, self.free_blocks()))
    }

    fn posix(&self, ino: u64, n: &Inode) -> Posix {
        Posix { mode: n.mode & !NOSUM, uid: n.uid, gid: n.gid, nlink: n.nlink, ino, atime_ns: n.atime, mtime_ns: n.mtime, ctime_ns: n.ctime, rdev: n.rdev }
    }
}

impl FileSystem for Bfs {
    fn kind(&self) -> &'static str {
        "bramblefs"
    }

    fn label(&self) -> String {
        self.label.clone()
    }

    fn root(&self) -> Ino {
        ROOT_INO
    }

    fn read_only(&self) -> bool {
        self.read_only || self.failed.is_some()
    }

    fn meta(&mut self, ino: Ino) -> Result<Meta, Error> {
        let n = self.inode(ino)?;
        Ok(Meta { dir: n.is_dir(), size: if n.is_dir() { 0 } else { n.size }, mtime: n.mtime / 1_000_000_000, read_only: false, posix: Some(self.posix(ino, &n)) })
    }

    fn list(&mut self, dir: Ino) -> Result<Vec<(String, Ino)>, Error> {
        self.dir_inode(dir)?;
        let items = self.range(key(dir, K_DIRENT, 0), key(dir, K_DIRENT, u64::MAX))?;
        Ok(items.iter().flat_map(|(_, v)| dirents(v)).collect())
    }

    fn lookup(&mut self, dir: Ino, name: &str) -> Result<Ino, Error> {
        if let Some((ino, _)) = self.find(dir, name)? {
            return Ok(ino);
        }
        self.dir_inode(dir)?;
        Err(Error::NotFound)
    }

    fn read(&mut self, ino: Ino, offset: u64, buf: &mut [u8]) -> Result<usize, Error> {
        self.read_at(ino, offset, buf)
    }

    fn write(&mut self, ino: Ino, offset: u64, data: &[u8]) -> Result<usize, Error> {
        self.write_at(ino, offset, data)
    }

    fn truncate(&mut self, ino: Ino, size: u64) -> Result<(), Error> {
        self.truncate_to(ino, size)
    }

    fn create(&mut self, dir: Ino, name: &str, is_dir: bool) -> Result<Ino, Error> {
        self.make(dir, name, if is_dir { S_IFDIR | 0o755 } else { S_IFREG | 0o644 }, 0, 0)
    }

    fn create_node(&mut self, dir: Ino, name: &str, mode: u32, uid: u32, gid: u32) -> Result<Ino, Error> {
        let mode = if mode & S_IFMT == 0 { mode | S_IFREG } else { mode };
        self.make(dir, name, mode, uid, gid)
    }

    fn remove(&mut self, dir: Ino, name: &str) -> Result<(), Error> {
        self.unlink(dir, name)
    }

    fn unlink_kept(&mut self, dir: Ino, name: &str) -> Result<bool, Error> {
        self.unlink_keeping(dir, name)
    }

    fn drop_kept(&mut self, ino: Ino) -> Result<(), Error> {
        self.drop_keeping(ino)
    }

    fn rename(&mut self, dir: Ino, name: &str, to_dir: Ino, to_name: &str) -> Result<(), Error> {
        self.rename_entry(dir, name, to_dir, to_name)
    }

    fn set_mtime(&mut self, ino: Ino, secs: u64) -> Result<(), Error> {
        self.begin()?;
        let mut n = self.inode(ino)?;
        n.mtime = secs.saturating_mul(1_000_000_000);
        n.ctime = now_ns();
        self.set_inode(ino, &n)
    }

    fn set_mode(&mut self, ino: Ino, mode: u32) -> Result<(), Error> {
        self.begin()?;
        let mut n = self.inode(ino)?;
        n.mode = (n.mode & (S_IFMT | NOSUM)) | (mode & 0o7777);
        n.ctime = now_ns();
        self.set_inode(ino, &n)
    }

    fn set_owner(&mut self, ino: Ino, uid: u32, gid: u32) -> Result<(), Error> {
        self.begin()?;
        let mut n = self.inode(ino)?;
        n.uid = uid;
        n.gid = gid;
        n.ctime = now_ns();
        self.set_inode(ino, &n)
    }

    fn symlink(&mut self, dir: Ino, name: &str, target: &str, uid: u32, gid: u32) -> Result<Ino, Error> {
        if target.is_empty() || target.len() > MAX_LINK {
            return Err(Error::InvalidName);
        }
        let ino = self.make(dir, name, S_IFLNK | 0o777, uid, gid)?;
        if let Err(e) = self.write_at(ino, 0, target.as_bytes()) {
            let _ = self.unlink(dir, name);
            return Err(e);
        }
        Ok(ino)
    }

    fn readlink(&mut self, ino: Ino) -> Result<String, Error> {
        let n = self.inode(ino)?;
        if n.mode & S_IFMT != S_IFLNK {
            return Err(Error::InvalidName);
        }
        let mut b = vec![0u8; (n.size as usize).min(MAX_LINK)];
        let got = self.read_at(ino, 0, &mut b)?;
        b.truncate(got);
        String::from_utf8(b).map_err(|_| Error::Io)
    }

    fn link(&mut self, ino: Ino, dir: Ino, name: &str) -> Result<(), Error> {
        self.begin()?;
        if !valid_name(name) {
            return Err(Error::InvalidName);
        }
        if self.kept.contains(&ino) {
            return Err(Error::NotFound);
        }
        let mut n = self.inode(ino)?;
        if n.is_dir() {
            return Err(Error::IsDirectory);
        }
        self.dir_inode(dir)?;
        self.add_entry(dir, name, ino, Self::type_of(n.mode))?;
        n.nlink += 1;
        n.ctime = now_ns();
        self.set_inode(ino, &n)?;
        self.touch_dir(dir, 0)
    }

    fn usage(&mut self) -> Result<(u64, u64), Error> {
        Ok((self.total * BSU, self.free_blocks().saturating_sub(RESERVE) * BSU))
    }

    fn sync(&mut self) -> Result<(), Error> {
        self.commit()
    }

    fn extents(&mut self, ino: u64) -> Result<Vec<(u64, u64)>, Error> {
        let n = self.inode(ino)?;
        if n.is_dir() {
            return Err(Error::IsDirectory);
        }
        let blocks = n.size.div_ceil(BSU);
        let mut out: Vec<(u64, u64)> = Vec::new();
        let mut fb = 0;
        while fb < blocks {
            let e = self.get(key(ino, K_DATA, fb / CHUNK))?.map(|v| chunk_entries(&v)).unwrap_or_default();
            let (phys, _) = e.get((fb % CHUNK) as usize).copied().unwrap_or((0, 0));
            if phys == 0 {
                return Err(Error::Unsupported);
            }
            let (lba, _) = self.dev.piece(phys)?;
            match out.last_mut() {
                Some(last) if last.0 + last.1 == lba => last.1 += self.dev.spb,
                _ => out.push((lba, self.dev.spb)),
            }
            fb += 1;
        }
        if n.mode & NOSUM == 0 {
            self.begin()?;
            let mut m = self.inode(ino)?;
            m.mode |= NOSUM;
            self.set_inode(ino, &m)?;
            self.commit()?;
        }
        Ok(out)
    }

    fn background(&mut self, _budget_us: u64) -> bool {
        self.advance();
        let waiting = self.landed_writes();
        let age = timer::ticks_to_us(timer::now().saturating_sub(self.last_commit));
        if self.flight.is_none() && self.dirty && self.failed.is_none() && !self.read_only && age >= COMMIT_US && !waiting {
            PARTS[11].fetch_add(1, Ordering::Relaxed);
            let _ = if self.dev.queues() { self.launch() } else { self.commit() };
        }
        false
    }

    fn queued(&mut self) -> Option<u64> {
        self.advance();
        let data = self.landed_writes().then(|| self.queued.iter().map(|&r| due(r)).max().unwrap_or(0));
        let flight = self.flight.as_ref().map(|f| {
            let later = (!f.waiting.is_empty()).then(soon);
            f.reqs.iter().chain(f.sb_req.iter()).map(|&r| due(r)).max().max(later).unwrap_or_else(timer::now)
        });
        data.max(flight)
    }

    fn settled(&mut self, ino: Ino) -> Result<bool, Error> {
        if self.failed.is_some() {
            return Err(Error::Io);
        }
        Ok(self.read_only || (!self.changed.contains(&ino) && !self.flight.as_ref().is_some_and(|f| f.changed.contains(&ino))))
    }

    fn room(&mut self) -> Option<usize> {
        (self.dev.queues() && !self.read_only).then(|| self.dev.room().saturating_sub(self.dev.depth() / 4))
    }

    fn ticket(&mut self, ino: Ino) -> Option<u64> {
        let later = self.flight.is_some() && (self.changed.contains(&ino) || self.flight.as_ref().is_some_and(|f| !f.changed.contains(&ino)));
        Some(self.seq + 1 + later as u64)
    }

    fn durable(&mut self) -> Result<u64, Error> {
        if self.failed.is_some() {
            return Err(Error::Io);
        }
        let idle = self.flight.is_none() && !self.dirty && self.queued.is_empty();
        Ok(if idle { u64::MAX } else { self.seq })
    }

    fn start_sync(&mut self) -> Result<super::Started, Error> {
        if self.failed.is_some() {
            return Err(Error::Io);
        }
        self.advance();
        if self.flight.is_some() || self.landed_writes() {
            return Ok(super::Started::Later);
        }
        if !self.dirty || self.read_only {
            return Ok(super::Started::Done);
        }
        if !self.dev.queues() {
            return self.commit().map(|_| super::Started::Done);
        }
        self.launch().map(|_| super::Started::Flying)
    }

    fn block_map(&mut self, ino: Ino, offset: u64, len: usize) -> Option<Map> {
        let n = self.inode(ino).ok()?;
        if n.is_dir() || n.mode & NOSUM != 0 || offset >= n.size || !offset.is_multiple_of(BSU) || len == 0 {
            return None;
        }
        let len = (len as u64).min(n.size - offset);
        let mut runs: Vec<(u64, u64)> = Vec::new();
        let mut chunk = (u64::MAX, Vec::new());
        for fb in offset / BSU..=(offset + len - 1) / BSU {
            if chunk.0 != fb / CHUNK {
                chunk = (fb / CHUNK, self.get(key(ino, K_DATA, fb / CHUNK)).ok()?.map(|v| chunk_entries(&v)).unwrap_or_default());
            }
            let (phys, _) = chunk.1.get((fb % CHUNK) as usize).copied().unwrap_or((0, 0));
            if phys == 0 {
                return None;
            }
            let (lba, _) = self.dev.piece(phys).ok()?;
            match runs.last_mut() {
                Some(last) if last.0 + last.1 == lba => last.1 += self.dev.spb,
                _ => runs.push((lba, self.dev.spb)),
            }
        }
        Some(Map { dev: self.dev.h.clone(), runs, skip: 0, len: len as usize })
    }

    fn verify(&mut self, ino: Ino, offset: u64, data: &[u8]) -> bool {
        if !offset.is_multiple_of(BSU) || !data.len().is_multiple_of(BS) {
            return false;
        }
        let mut chunk = (u64::MAX, Vec::new());
        for (k, block) in data.chunks(BS).enumerate() {
            let fb = offset / BSU + k as u64;
            if chunk.0 != fb / CHUNK {
                let Ok(v) = self.get(key(ino, K_DATA, fb / CHUNK)) else { return false };
                chunk = (fb / CHUNK, v.map(|v| chunk_entries(&v)).unwrap_or_default());
            }
            match chunk.1.get((fb % CHUNK) as usize) {
                Some(&(phys, crc)) if phys != 0 && crc32c(block) == crc => {}
                _ => return false,
            }
        }
        true
    }

    fn health(&self) -> Option<String> {
        self.failed.clone()
    }

    fn first_aid(&mut self) -> Result<String, String> {
        if let Some(f) = &self.failed {
            return Err(f.clone());
        }
        if self.dirty && !self.read_only {
            self.commit().map_err(|e| format!("saving before the check failed: {}", e.text()))?;
        }
        let r = self.check().map(|s| format!("no problems found; {s}"));
        self.last_check = Some(match &r {
            Ok(s) => s.clone(),
            Err(e) => format!("damaged: {e}"),
        });
        if let Err(e) = &r {
            self.fail(&format!("First Aid found damage: {e}"));
        }
        r
    }

    fn checked(&self) -> Option<String> {
        self.last_check.clone()
    }
}

#[cfg(not(target_os = "none"))]
impl Bfs {
    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn take_notes(&mut self) -> Vec<String> {
        core::mem::take(&mut self.notes)
    }
}
