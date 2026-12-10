use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::check::{MAX_CLUSTERS, STEP, Scan, clock_us, join};
use super::fat::{CACHE_BYTES, DIRECT, Disk, MAX_DIRS, MAX_IO, dos_to_unix, le16, le32, le64, sane, unix_to_dos, utf16};
use super::{Error, FileSystem, Ino, Meta};
use crate::{block, clock};

const ROOT: Ino = 1;
const MAX_DIR: u64 = 64 << 20;
const FCH: u64 = 32 << 10;
const EOC: u32 = 0xFFFF_FFFF;
const RO: u16 = 0x01;
const DIR: u16 = 0x10;
const ARCH: u16 = 0x20;
const MAX_BITMAP: u64 = 16 << 20;
const MAX_UPCASE: u64 = 256 << 10;
const FILE: u8 = 0x85;
const STREAM: u8 = 0xC0;
const NAME: u8 = 0xC1;
const PAD: u8 = 0x41;

pub fn probe(b: &[u8]) -> bool {
    b.len() >= 512 && &b[3..11] == b"EXFAT   "
}

pub fn mount(dev: block::Handle, start: u64, blocks: u64, read_only: bool) -> Result<Box<dyn FileSystem>, Error> {
    Ok(Box::new(Exfat::open(dev, start, blocks, read_only)?))
}

#[derive(Clone, Copy)]
struct Run {
    idx: u32,
    at: u32,
    len: u32,
}

#[derive(Clone)]
struct Ent {
    name: String,
    up: Vec<u16>,
    n: u32,
    attr: u16,
    first: u32,
    size: u64,
    valid: u64,
    contig: bool,
    mtime: u64,
    locked: bool,
}

struct Node {
    parent: Ino,
    dir: u32,
    off: u64,
    ent: Ent,
    chain: Option<Vec<Run>>,
}

struct Dir {
    runs: Vec<Run>,
    len: u64,
    ents: BTreeMap<u64, Ent>,
    end: u64,
    holes: u32,
    miss: u32,
    junk: u32,
    strange: bool,
    tick: u64,
}

struct Chunk {
    buf: Vec<u8>,
    dirty: u64,
    tick: u64,
}

struct Sys {
    bitmaps: Vec<(u8, u32, u64)>,
    upcase: Option<(u32, u32, u64)>,
}

enum Phase {
    Walk,
    Fix,
    Sweep(u32),
    Finish,
}

struct Chain {
    c: u32,
    n: u32,
    need: u32,
    contig: bool,
    dir: bool,
    at: Option<(u32, u64)>,
    first: u32,
    parent: u32,
    path: String,
}

struct Cut {
    key: u32,
    off: u64,
    first: u32,
    keep: u32,
    last: u32,
}

struct Fsck {
    s: Scan,
    phase: Phase,
    chain: Option<Chain>,
    cuts: Vec<Cut>,
    junk: BTreeSet<u32>,
    torn: Vec<(u32, u64)>,
    owners: BTreeMap<u32, (u32, (u32, u64))>,
}

pub struct Exfat {
    disk: Disk,
    ro: bool,
    why: Option<&'static str>,
    sec: u64,
    cs: u64,
    fat_off: u64,
    fat_need: u64,
    heap: u64,
    count: u32,
    root_key: u32,
    boot: Vec<u8>,
    label: String,
    bm_len: u64,
    bm_runs: Vec<Run>,
    up_runs: Vec<Run>,
    bits: Option<Vec<u8>>,
    bdirty: BTreeSet<u64>,
    free: u32,
    hint: u32,
    up: Vec<u16>,
    cache: BTreeMap<u64, Chunk>,
    bytes: usize,
    tick: u64,
    nodes: BTreeMap<Ino, Node>,
    locs: BTreeMap<(u32, u64), Ino>,
    dirs: BTreeMap<u32, Dir>,
    owner: BTreeMap<u32, Ino>,
    cross: BTreeSet<u32>,
    next: Ino,
    unclean: bool,
    marked: bool,
    broken: bool,
    counted: bool,
    zero: Vec<u8>,
    sys: Option<Sys>,
    check: Option<Box<Fsck>>,
    problem: Option<String>,
}

fn boot_sum(b: &[u8]) -> u32 {
    b.iter().enumerate().filter(|&(i, _)| i != 106 && i != 107 && i != 112).fold(0u32, |s, (_, &x)| s.rotate_right(1).wrapping_add(x as u32))
}

fn set_sum(b: &[u8]) -> u16 {
    b.iter().enumerate().filter(|&(i, _)| i != 2 && i != 3).fold(0u16, |s, (_, &x)| s.rotate_right(1).wrapping_add(x as u16))
}

fn name_hash(up: &[u16]) -> u16 {
    let mut h = 0u16;
    for &u in up {
        h = h.rotate_right(1).wrapping_add(u & 0xFF);
        h = h.rotate_right(1).wrapping_add(u >> 8);
    }
    h
}

fn stamp(ts: u32, inc: u8, utc: u8) -> u64 {
    let t = dos_to_unix((ts >> 16) as u16, ts as u16) + (inc.min(199) / 100) as u64;
    if utc & 0x80 == 0 {
        return t;
    }
    let off = ((utc << 1) as i8 >> 1) as i64 * 15 * 60;
    (t as i64 - off).max(0) as u64
}

fn now_stamp(t: u64) -> (u32, u8) {
    let (d, tm, h) = unix_to_dos(t);
    ((d as u32) << 16 | tm as u32, h)
}

fn total(runs: &[Run]) -> u32 {
    runs.last().map_or(0, |r| r.idx + r.len)
}

fn locate(runs: &[Run], idx: u32) -> Option<(u32, u32)> {
    let i = runs.partition_point(|r| r.idx + r.len <= idx);
    let r = runs.get(i)?;
    if idx < r.idx {
        return None;
    }
    Some((r.at + (idx - r.idx), r.len - (idx - r.idx)))
}

fn push(runs: &mut Vec<Run>, at: u32, len: u32) {
    let idx = total(runs);
    match runs.last_mut() {
        Some(r) if r.at + r.len == at => r.len += len,
        _ => runs.push(Run { idx, at, len }),
    }
}

fn cut(runs: &mut Vec<Run>, keep: u32) -> Vec<Run> {
    let mut gone = Vec::new();
    while let Some(r) = runs.last_mut() {
        if r.idx >= keep {
            gone.push(runs.pop().unwrap_or(Run { idx: 0, at: 0, len: 0 }));
        } else {
            if r.idx + r.len > keep {
                let k = keep - r.idx;
                gone.push(Run { idx: keep, at: r.at + k, len: r.len - k });
                r.len = k;
            }
            break;
        }
    }
    gone
}

fn rebase(mut runs: Vec<Run>) -> Vec<Run> {
    runs.sort_by_key(|r| r.idx);
    let mut out = Vec::new();
    for r in runs {
        push(&mut out, r.at, r.len);
    }
    out
}

fn clusters(runs: &[Run]) -> Vec<u32> {
    runs.iter().flat_map(|r| r.at..r.at + r.len).collect()
}

fn valid(name: &str) -> Result<Vec<u16>, Error> {
    if name.is_empty() || name == "." || name == ".." || name.ends_with(['.', ' ']) {
        return Err(Error::InvalidName);
    }
    if name.chars().any(|c| (c as u32) < 0x20 || c == '\u{7f}' || "\"*/:<>?\\|".contains(c)) {
        return Err(Error::InvalidName);
    }
    let units: Vec<u16> = name.encode_utf16().collect();
    if units.len() > 255 {
        return Err(Error::InvalidName);
    }
    Ok(units)
}

fn unpack(raw: &[u8]) -> Vec<u16> {
    let mut up: Vec<u16> = (0..=0xFFFFu32).map(|u| u as u16).collect();
    let mut i = 0usize;
    let mut k = 0usize;
    while k + 1 < raw.len() && i < 0x10000 {
        let v = le16(raw, k);
        k += 2;
        if v == 0xFFFF && k + 1 < raw.len() {
            i += le16(raw, k) as usize;
            k += 2;
        } else {
            up[i] = v;
            i += 1;
        }
    }
    up
}

impl Exfat {
    fn open(dev: block::Handle, start: u64, blocks: u64, read_only: bool) -> Result<Self, Error> {
        let ro = read_only || dev.info.read_only;
        let mut disk = Disk::new(dev, start, blocks)?;
        let mut b = vec![0u8; 512];
        disk.read(0, &mut b)?;
        if !probe(&b) {
            return Err(Error::Unsupported);
        }
        let shift = b[108];
        if !(9..=12).contains(&shift) || b[109] > 25 - shift {
            return Err(Error::Io);
        }
        let sec = 1u64 << shift;
        let mut region = vec![0u8; 12 * sec as usize];
        let mut good = None;
        for (i, at) in [0, 12 * sec].into_iter().enumerate() {
            if disk.read(at, &mut region).is_err() || !probe(&region) {
                continue;
            }
            let sum = boot_sum(&region[..11 * sec as usize]);
            if region[11 * sec as usize..].chunks(4).all(|c| le32(c, 0) == sum) && region[11..64].iter().all(|&x| x == 0) && region[108] == shift {
                good = Some(i == 0);
                break;
            }
        }
        let Some(main) = good else { return Err(Error::Io) };
        let boot = region[..sec as usize].to_vec();
        let b = &boot[..512];
        let cs = sec << b[109];
        let nfats = b[110];
        let fat_len = le32(b, 84) as u64 * sec;
        let fat_off = le32(b, 80) as u64 * sec;
        let heap = le32(b, 88) as u64 * sec;
        let vol = le64(b, 72).saturating_mul(sec).min(disk.len);
        if !(1..=2).contains(&nfats) || fat_off == 0 || fat_off + fat_len * nfats as u64 > heap || heap >= vol {
            return Err(Error::Io);
        }
        let flags = le16(b, 106);
        let active = if nfats == 2 && flags & 1 == 1 { fat_len } else { 0 };
        let field = le32(b, 92) as u64;
        let count = field.min((vol - heap) / cs).min((fat_len / 4).saturating_sub(2)).min(0xFFFF_FFF5) as u32;
        let root = le32(b, 96);
        if count == 0 || root < 2 || root >= count + 2 {
            return Err(Error::Io);
        }
        let mut why = None;
        let mut no = |w: &'static str| {
            if why.is_none() {
                why = Some(w);
            }
        };
        if !main {
            no("boot sector checksum is bad");
        }
        if b[105] != 1 {
            no("unknown exFAT version");
        }
        if nfats != 1 {
            no("TexFAT volume");
        }
        if flags & !0x000E != 0 {
            no("unknown volume flags");
        }
        if flags & 4 != 0 {
            no("media failure flagged");
        }
        if field != count as u64 {
            no("cluster count does not fit the volume");
        }
        let fat_need = ((count as u64 + 2) * 4).div_ceil(sec) * sec;
        let mut fs = Exfat {
            disk,
            ro: ro || why.is_some(),
            why,
            sec,
            cs,
            fat_off: fat_off + active,
            fat_need,
            heap,
            count,
            root_key: root,
            boot,
            label: String::new(),
            bm_len: 0,
            bm_runs: Vec::new(),
            up_runs: Vec::new(),
            bits: None,
            bdirty: BTreeSet::new(),
            free: 0,
            hint: 2,
            up: Vec::new(),
            cache: BTreeMap::new(),
            bytes: 0,
            tick: 0,
            nodes: BTreeMap::new(),
            locs: BTreeMap::new(),
            dirs: BTreeMap::new(),
            owner: BTreeMap::new(),
            cross: BTreeSet::new(),
            next: ROOT + 1,
            unclean: flags & 2 != 0,
            marked: false,
            broken: false,
            counted: false,
            zero: Vec::new(),
            sys: Some(Sys { bitmaps: Vec::new(), upcase: None }),
            check: None,
            problem: None,
        };
        let ent = Ent { name: String::new(), up: Vec::new(), n: 0, attr: DIR, first: root, size: 0, valid: 0, contig: false, mtime: 0, locked: false };
        fs.nodes.insert(ROOT, Node { parent: ROOT, dir: 0, off: 0, ent, chain: None });
        fs.owner.insert(root, ROOT);
        fs.dir(root)?;
        let sys = fs.sys.take().unwrap_or(Sys { bitmaps: Vec::new(), upcase: None });
        match sys.bitmaps.as_slice() {
            [(f, first, len)] if f & 1 == 0 => {
                fs.bm_len = *len;
                match fs.sys_runs(*first, *len) {
                    Ok(r) if *len >= (count as u64).div_ceil(8) => fs.bm_runs = r,
                    _ => fs.refuse("allocation bitmap is damaged"),
                }
                if *len > MAX_BITMAP {
                    fs.refuse("volume too large to write");
                }
            }
            [] => fs.refuse("no allocation bitmap"),
            _ => fs.refuse("TexFAT volume"),
        }
        match sys.upcase {
            Some((sum, first, len)) if (2..=MAX_UPCASE).contains(&len) => match fs.load_upcase(sum, first, len) {
                Ok(()) => {}
                Err(_) => fs.refuse("up-case table is damaged"),
            },
            _ => fs.refuse("no up-case table"),
        }
        fs.dirs.clear();
        fs.dir(root)?;
        if fs.dirs.get(&root).is_some_and(|d| d.strange) {
            fs.refuse("unknown critical entries in the root folder");
        }
        if fs.unclean && !fs.ro {
            if count > MAX_CLUSTERS {
                fs.problem = Some(String::from("not safely removed; too large to check"));
            } else {
                fs.check = Some(Box::new(Fsck { s: Scan::new(count + 2), phase: Phase::Walk, chain: None, cuts: Vec::new(), junk: BTreeSet::new(), torn: Vec::new(), owners: BTreeMap::new() }));
                if fs.seed().is_err() {
                    fs.give_up(String::from("system files are damaged"));
                }
            }
        }
        Ok(fs)
    }

    fn refuse(&mut self, why: &'static str) {
        if self.why.is_none() {
            self.why = Some(why);
        }
        self.ro = true;
    }

    fn sys_runs(&mut self, first: u32, len: u64) -> Result<Vec<Run>, Error> {
        let need = u32::try_from(len.div_ceil(self.cs)).map_err(|_| Error::Io)?;
        match self.runs(first, false, need) {
            Ok(r) => Ok(r),
            Err(_) => self.runs(first, true, need),
        }
    }

    fn load_upcase(&mut self, sum: u32, first: u32, len: u64) -> Result<(), Error> {
        let runs = self.sys_runs(first, len)?;
        let mut raw = vec![0u8; len as usize];
        let mut done = 0u64;
        for r in &runs {
            let n = (r.len as u64 * self.cs).min(len - done);
            self.disk.read(self.at(r.at), &mut raw[done as usize..(done + n) as usize])?;
            done += n;
        }
        let got = raw.iter().fold(0u32, |s, &x| s.rotate_right(1).wrapping_add(x as u32));
        if got != sum {
            return Err(Error::Io);
        }
        self.up = unpack(&raw);
        self.up_runs = runs;
        Ok(())
    }

    fn upcase(&self, units: &[u16]) -> Vec<u16> {
        units
            .iter()
            .map(|&u| match self.up.get(u as usize) {
                Some(&v) => v,
                None if (0x61..=0x7A).contains(&u) => u - 0x20,
                None => u,
            })
            .collect()
    }

    fn at(&self, c: u32) -> u64 {
        self.heap + (c as u64 - 2) * self.cs
    }

    fn load(&mut self, key: u64, len: usize) -> Result<&mut Chunk, Error> {
        self.tick += 1;
        let tick = self.tick;
        if !self.cache.contains_key(&key) {
            let mut buf = vec![0u8; len];
            self.disk.read(key, &mut buf)?;
            self.bytes += len;
            self.cache.insert(key, Chunk { buf, dirty: 0, tick });
        }
        let c = self.cache.get_mut(&key).ok_or(Error::Io)?;
        c.tick = tick;
        Ok(c)
    }

    fn drop_chunk(&mut self, key: u64) {
        if let Some(old) = self.cache.remove(&key) {
            self.bytes -= old.buf.len();
        }
    }

    fn trim(&mut self) {
        if self.bytes > CACHE_BYTES {
            let mut v: Vec<(u64, u64)> = self.cache.iter().filter(|(_, c)| c.dirty == 0).map(|(&k, c)| (c.tick, k)).collect();
            v.sort_unstable();
            for (_, k) in v {
                if self.bytes <= CACHE_BYTES * 3 / 4 {
                    break;
                }
                self.drop_chunk(k);
            }
        }
        while self.dirs.len() > MAX_DIRS {
            match self.dirs.iter().min_by_key(|(_, d)| d.tick).map(|(&k, _)| k) {
                Some(k) => self.dirs.remove(&k),
                None => break,
            };
        }
    }

    fn fat_pos(&self, c: u32) -> (u64, usize, usize) {
        let o = c as u64 * 4;
        let k = o / FCH * FCH;
        (self.fat_off + k, FCH.min(self.fat_need - k) as usize, (o - k) as usize)
    }

    fn get(&mut self, c: u32) -> Result<u32, Error> {
        if c >= self.count + 2 {
            return Err(Error::Io);
        }
        let (key, len, i) = self.fat_pos(c);
        let b = &self.load(key, len)?.buf;
        if i + 4 > b.len() {
            return Err(Error::Io);
        }
        Ok(le32(b, i))
    }

    fn set(&mut self, c: u32, v: u32) -> Result<(), Error> {
        if c < 2 || c >= self.count + 2 {
            return Err(Error::Io);
        }
        let (key, len, i) = self.fat_pos(c);
        let sec = self.sec as usize;
        let ch = self.load(key, len)?;
        ch.buf.get_mut(i..i + 4).ok_or(Error::Io)?.copy_from_slice(&v.to_le_bytes());
        ch.dirty |= 1u64 << (i / sec);
        Ok(())
    }

    fn runs(&mut self, first: u32, contig: bool, need: u32) -> Result<Vec<Run>, Error> {
        let mut runs: Vec<Run> = Vec::new();
        if need == 0 {
            return Ok(runs);
        }
        if first < 2 || first >= self.count + 2 {
            return Err(Error::Io);
        }
        if contig {
            if first as u64 + need as u64 > self.count as u64 + 2 {
                return Err(Error::Io);
            }
            runs.push(Run { idx: 0, at: first, len: need });
            return Ok(runs);
        }
        let mut c = first;
        for n in 1..=need {
            if c < 2 || c >= self.count + 2 {
                return Err(Error::Io);
            }
            push(&mut runs, c, 1);
            if n == need {
                return Ok(runs);
            }
            c = self.get(c)?;
        }
        Err(Error::Io)
    }

    fn root_runs(&mut self) -> Result<Vec<Run>, Error> {
        let mut runs = Vec::new();
        let mut c = self.root_key;
        let cap = (MAX_DIR / self.cs).max(1) as u32;
        for _ in 0..cap {
            if c < 2 || c >= self.count + 2 {
                return Err(Error::Io);
            }
            push(&mut runs, c, 1);
            c = self.get(c)?;
            if c == EOC {
                return Ok(runs);
            }
        }
        Err(Error::Io)
    }

    fn dir(&mut self, key: u32) -> Result<(), Error> {
        self.tick += 1;
        if let Some(d) = self.dirs.get_mut(&key) {
            d.tick = self.tick;
            return Ok(());
        }
        let (runs, len) = if key == self.root_key {
            let r = self.root_runs()?;
            let len = total(&r) as u64 * self.cs;
            (r, len)
        } else {
            let ino = *self.owner.get(&key).ok_or(Error::Io)?;
            let e = &self.nodes.get(&ino).ok_or(Error::Io)?.ent;
            if e.size > MAX_DIR || e.attr & DIR == 0 {
                return Err(Error::Io);
            }
            let (first, contig, need) = (e.first, e.contig, e.size.div_ceil(self.cs) as u32);
            let r = self.runs(first, contig, need)?;
            (r, need as u64 * self.cs)
        };
        self.dirs.insert(key, Dir { runs, len, ents: BTreeMap::new(), end: len, holes: 0, miss: u32::MAX, junk: 0, strange: false, tick: self.tick });
        match self.parse(key, len) {
            Ok(()) => Ok(()),
            Err(e) => {
                self.dirs.remove(&key);
                Err(e)
            }
        }
    }

    fn spot(&self, key: u32, off: u64) -> Result<(u64, usize, usize), Error> {
        let d = self.dirs.get(&key).ok_or(Error::Io)?;
        if off + 32 > d.len {
            return Err(Error::Io);
        }
        let (c, _) = locate(&d.runs, (off / self.cs) as u32).ok_or(Error::Io)?;
        let dev = self.at(c) + off % self.cs;
        let ch = self.cs.min(4096);
        let k = dev - (dev - self.heap) % ch;
        Ok((k, ch as usize, (dev - k) as usize))
    }

    fn entry(&mut self, key: u32, off: u64) -> Result<[u8; 32], Error> {
        let (k, len, i) = self.spot(key, off)?;
        let ch = self.load(k, len)?;
        let mut e = [0u8; 32];
        e.copy_from_slice(ch.buf.get(i..i + 32).ok_or(Error::Io)?);
        Ok(e)
    }

    fn put(&mut self, key: u32, off: u64, e: &[u8]) -> Result<(), Error> {
        let (k, len, i) = self.spot(key, off)?;
        let sec = self.sec as usize;
        let ch = self.load(k, len)?;
        ch.buf.get_mut(i..i + 32).ok_or(Error::Io)?.copy_from_slice(&e[..32]);
        ch.dirty |= 1u64 << (i / sec);
        Ok(())
    }

    fn read_set(&mut self, key: u32, off: u64, n: u32) -> Result<Vec<u8>, Error> {
        let mut set = vec![0u8; n as usize * 32];
        for i in 0..n as usize {
            let e = self.entry(key, off + i as u64 * 32)?;
            set[i * 32..i * 32 + 32].copy_from_slice(&e);
        }
        Ok(set)
    }

    fn write_set(&mut self, key: u32, off: u64, set: &[u8]) -> Result<(), Error> {
        for (i, e) in set.chunks(32).enumerate() {
            self.put(key, off + i as u64 * 32, e)?;
        }
        Ok(())
    }

    fn parse(&mut self, key: u32, len: u64) -> Result<(), Error> {
        let root = key == self.root_key;
        let mut ents = BTreeMap::new();
        let (mut end, mut holes, mut junk, mut strange) = (len, 0u32, 0u32, false);
        let mut off = 0u64;
        while off + 32 <= len {
            let e = self.entry(key, off)?;
            match e[0] {
                0 => {
                    end = off;
                    break;
                }
                t if t & 0x80 == 0 => holes += 1,
                FILE => {
                    let n = e[1] as u64 + 1;
                    if (3..=19).contains(&n) && off + n * 32 <= len {
                        let set = self.read_set(key, off, n as u32)?;
                        if let Some(ent) = self.entry_set(&set) {
                            ents.insert(off, ent);
                            off += n * 32;
                            continue;
                        }
                    }
                    junk += 1;
                }
                0x81 if root => {
                    if let Some(s) = self.sys.as_mut() {
                        s.bitmaps.push((e[1], le32(&e, 20), le64(&e, 24)));
                    }
                }
                0x82 if root => {
                    if let Some(s) = self.sys.as_mut() {
                        s.upcase = if s.upcase.is_none() { Some((le32(&e, 4), le32(&e, 20), le64(&e, 24))) } else { Some((0, 0, 0)) };
                    }
                }
                0x83 if root => {
                    let n = (e[1] as usize).min(11);
                    let units: Vec<u16> = (0..n).map(|k| le16(&e, 2 + k * 2)).collect();
                    self.label = utf16(&units);
                }
                0xA0..=0xBF => {
                    off += e[1] as u64 * 32;
                }
                0xC0..=0xFF => junk += 1,
                _ => strange = true,
            }
            off += 32;
        }
        let d = self.dirs.get_mut(&key).ok_or(Error::Io)?;
        d.ents = ents;
        d.end = end;
        d.holes = holes;
        d.junk = junk;
        d.strange = strange;
        Ok(())
    }

    fn entry_set(&self, set: &[u8]) -> Option<Ent> {
        let n = set.len() / 32;
        if set_sum(set) != le16(set, 2) {
            return None;
        }
        self.decode(set, n)
    }

    fn decode(&self, set: &[u8], n: usize) -> Option<Ent> {
        let s = &set[32..64];
        if s[0] != STREAM {
            return None;
        }
        let nl = s[3] as usize;
        let names = nl.div_ceil(15);
        if nl == 0 || names > n - 2 {
            return None;
        }
        let mut units = Vec::with_capacity(nl);
        for k in 0..names {
            let f = &set[64 + k * 32..96 + k * 32];
            if f[0] != NAME {
                return None;
            }
            for j in 0..15 {
                if units.len() < nl {
                    units.push(le16(f, 2 + j * 2));
                }
            }
        }
        let mut locked = false;
        for k in 2 + names..n {
            match set[k * 32] {
                0xE0 => {}
                0xE1..=0xFF => locked = true,
                0xC2..=0xDF => locked = true,
                _ => return None,
            }
        }
        let name: String = char::decode_utf16(units.iter().copied()).map(|r| r.unwrap_or('\u{FFFD}')).collect();
        if !sane(&name) {
            return None;
        }
        let alloc = s[1] & 1 != 0;
        let size = le64(s, 24);
        let valid = le64(s, 8);
        let first = if alloc { le32(s, 20) } else { 0 };
        Some(Ent {
            up: self.upcase(&units),
            name,
            n: n as u32,
            attr: le16(set, 4),
            first,
            size,
            valid,
            contig: s[1] & 2 != 0 && first != 0,
            mtime: stamp(le32(set, 12), set[21], set[23]),
            locked: locked || (!alloc && size != 0),
        })
    }

    fn node(&self, ino: Ino) -> Result<&Node, Error> {
        self.nodes.get(&ino).ok_or(Error::NotFound)
    }

    fn node_mut(&mut self, ino: Ino) -> Result<&mut Node, Error> {
        self.nodes.get_mut(&ino).ok_or(Error::NotFound)
    }

    fn dir_key(&mut self, ino: Ino) -> Result<u32, Error> {
        let n = self.node(ino)?;
        if n.ent.attr & DIR == 0 {
            return Err(Error::NotDirectory);
        }
        let key = n.ent.first;
        if key < 2 || key >= self.count + 2 || (self.owner.get(&key) != Some(&ino) && !self.cross.contains(&key)) {
            return Err(Error::Io);
        }
        self.dir(key)?;
        Ok(key)
    }

    fn dir_rw(&mut self, ino: Ino) -> Result<u32, Error> {
        let key = self.dir_key(ino)?;
        if self.dirs.get(&key).is_some_and(|d| d.strange || (d.junk > 0 && self.check.is_none())) {
            return Err(Error::ReadOnly);
        }
        if self.cross.contains(&key) {
            return Err(Error::Io);
        }
        Ok(key)
    }

    fn find(&self, key: u32, up: &[u16]) -> Option<u64> {
        self.dirs.get(&key)?.ents.iter().find(|(_, e)| e.up == up).map(|(&o, _)| o)
    }

    fn adopt(&mut self, parent: Ino, key: u32, off: u64) -> Result<Ino, Error> {
        if let Some(&ino) = self.locs.get(&(key, off)) {
            return Ok(ino);
        }
        let e = self.dirs.get(&key).and_then(|d| d.ents.get(&off)).ok_or(Error::Io)?.clone();
        let ino = self.next;
        self.next += 1;
        if e.first >= 2 && e.first < self.count + 2 && *self.owner.entry(e.first).or_insert(ino) != ino {
            self.cross.insert(e.first);
        }
        self.locs.insert((key, off), ino);
        self.nodes.insert(ino, Node { parent, dir: key, off, ent: e, chain: None });
        Ok(ino)
    }

    fn shared(&self, ino: Ino) -> bool {
        self.nodes.get(&ino).is_some_and(|n| n.ent.first != 0 && (self.cross.contains(&n.ent.first) || self.owner.get(&n.ent.first).is_some_and(|&o| o != ino)))
    }

    fn writable(&mut self) -> Result<(), Error> {
        if self.ro {
            Err(Error::ReadOnly)
        } else if self.broken {
            Err(Error::Io)
        } else {
            self.bitmap().map(|_| ())
        }
    }

    fn fail(&mut self) {
        self.broken = true;
        self.cache.retain(|_, c| c.dirty == 0);
        self.bytes = self.cache.values().map(|c| c.buf.len()).sum();
        self.dirs.clear();
        self.bits = None;
        self.bdirty.clear();
        for n in self.nodes.values_mut() {
            n.chain = None;
        }
    }

    fn done<T>(&mut self, r: Result<T, Error>) -> Result<T, Error> {
        if r.is_err() && (self.cache.values().any(|c| c.dirty != 0) || !self.bdirty.is_empty()) {
            self.fail();
        }
        self.trim();
        r
    }

    fn bitmap(&mut self) -> Result<&mut Vec<u8>, Error> {
        if self.bits.is_none() {
            let len = (self.count as u64).div_ceil(8);
            if self.bm_runs.is_empty() || len > MAX_BITMAP {
                return Err(Error::Io);
            }
            let mut raw = vec![0u8; len as usize];
            let mut done = 0u64;
            let runs = self.bm_runs.clone();
            for r in &runs {
                if done >= len {
                    break;
                }
                let n = (r.len as u64 * self.cs).min(len - done);
                self.disk.read(self.at(r.at), &mut raw[done as usize..(done + n) as usize])?;
                done += n;
            }
            let tail = self.count % 8;
            let mut used: u32 = raw.iter().map(|b| b.count_ones()).sum();
            if tail != 0 {
                used -= (raw[raw.len() - 1] & !((1u8 << tail) - 1)).count_ones();
            }
            self.free = self.count.saturating_sub(used);
            self.bits = Some(raw);
        }
        self.bits.as_mut().ok_or(Error::Io)
    }

    fn count_free(&mut self) -> Result<u32, Error> {
        let bytes = (self.count as u64).div_ceil(8);
        if self.bm_runs.is_empty() || self.bm_len < bytes {
            return Err(Error::Io);
        }
        let runs = self.bm_runs.clone();
        let mut used = 0u32;
        let mut done = 0u64;
        let mut buf = vec![0u8; MAX_IO];
        for r in &runs {
            let mut pos = 0u64;
            let span = r.len as u64 * self.cs;
            while pos < span && done < bytes {
                let n = (span - pos).min(MAX_IO as u64).min(bytes - done) as usize;
                self.disk.read(self.at(r.at) + pos, &mut buf[..n])?;
                for (j, &x) in buf[..n].iter().enumerate() {
                    let base = (done + j as u64) * 8;
                    let x = if base + 8 > self.count as u64 { x & ((1u16 << (self.count as u64 - base)) - 1) as u8 } else { x };
                    used += x.count_ones();
                }
                pos += n as u64;
                done += n as u64;
            }
        }
        Ok(self.count.saturating_sub(used))
    }

    fn used(&self, c: u32) -> bool {
        let i = (c - 2) as usize;
        self.bits.as_ref().is_some_and(|b| b.get(i / 8).is_some_and(|x| x >> (i % 8) & 1 != 0))
    }

    fn set_bit(&mut self, c: u32, on: bool) {
        let i = (c - 2) as usize;
        let sec = self.sec as usize;
        if let Some(b) = self.bits.as_mut()
            && let Some(x) = b.get_mut(i / 8)
        {
            let was = *x >> (i % 8) & 1 != 0;
            if was == on {
                return;
            }
            if on {
                *x |= 1 << (i % 8);
                self.free = self.free.saturating_sub(1);
            } else {
                *x &= !(1 << (i % 8));
                self.free += 1;
            }
            self.bdirty.insert((i / 8 / sec) as u64);
        }
    }

    fn next_free(&self, from: u32, to: u32) -> Option<u32> {
        let b = self.bits.as_ref()?;
        let mut c = from;
        while c < to {
            let i = (c - 2) as usize;
            if i.is_multiple_of(8) && b.get(i / 8) == Some(&0xFF) {
                c += 8;
                continue;
            }
            if !self.used(c) {
                return Some(c);
            }
            c += 1;
        }
        None
    }

    fn free_run(&self, c: u32, max: u32) -> u32 {
        let hi = self.count + 2;
        let mut n = 0;
        while n < max && c + n < hi && !self.used(c + n) {
            n += 1;
        }
        n
    }

    fn flip(&mut self, at: u32, len: u32, on: bool) {
        if let Some(b) = self.bits.as_mut() {
            for c in at..at + len {
                let i = (c - 2) as usize;
                if let Some(x) = b.get_mut(i / 8) {
                    if on {
                        *x |= 1 << (i % 8);
                    } else {
                        *x &= !(1 << (i % 8));
                    }
                }
            }
        }
    }

    fn alloc(&mut self, n: u32, near: u32) -> Result<Vec<Run>, Error> {
        let mut got = Vec::new();
        if n == 0 {
            return Ok(got);
        }
        self.bitmap()?;
        if self.free == 0 {
            return Ok(got);
        }
        let hi = self.count + 2;
        let mut left = n;
        if near >= 2 && near < hi {
            let k = self.free_run(near, left);
            if k > 0 {
                push(&mut got, near, k);
                self.flip(near, k, true);
                left -= k;
            }
        }
        let start = if (2..hi).contains(&self.hint) { self.hint } else { 2 };
        if left > 0 {
            'fit: for (a, b) in [(start, hi), (2, start)] {
                let mut c = a;
                while let Some(f) = self.next_free(c, b) {
                    let k = self.free_run(f, left);
                    if k >= left {
                        push(&mut got, f, left);
                        self.flip(f, left, true);
                        left = 0;
                        break 'fit;
                    }
                    c = f + k.max(1);
                }
            }
        }
        for (a, b) in [(start, hi), (2, start)] {
            let mut c = a;
            while left > 0
                && let Some(f) = self.next_free(c, b)
            {
                let k = self.free_run(f, left.min(b - f)).max(1);
                push(&mut got, f, k);
                self.flip(f, k, true);
                left -= k;
                c = f + k;
            }
        }
        for r in got.clone() {
            self.flip(r.at, r.len, false);
        }
        Ok(got)
    }

    fn claim(&mut self, runs: &[Run], at: (u32, u64)) {
        for r in runs {
            for c in r.at..r.at + r.len {
                self.set_bit(c, true);
                if let Some(ck) = self.check.as_mut() {
                    ck.s.fresh.set(c);
                }
            }
            if let Some(ck) = self.check.as_mut() {
                ck.owners.insert(r.at, (r.len, at));
            }
            self.hint = if r.at + r.len < self.count + 2 { r.at + r.len } else { 2 };
        }
    }

    fn release(&mut self, list: &[u32], at: (u32, u64)) {
        let ch = self.cs.min(4096);
        for &c in list {
            let base = self.at(c);
            let mut k = base;
            while k < base + self.cs {
                self.drop_chunk(k);
                k += ch;
            }
        }
        if let Some(ck) = self.check.as_mut() {
            let walked = ck.s.walked(at.0, at.1);
            if let Err(why) = ck.s.hold(list, walked, "removed file") {
                self.give_up(why);
            }
            return;
        }
        if self.unclean {
            return;
        }
        for &c in list {
            self.set_bit(c, false);
        }
    }

    fn link(&mut self, runs: &[Run]) -> Result<(), Error> {
        let all = clusters(runs);
        for w in all.windows(2) {
            self.set(w[0], w[1])?;
        }
        if let Some(&l) = all.last() {
            self.set(l, EOC)?;
        }
        Ok(())
    }

    fn mark(&mut self) -> Result<(), Error> {
        if self.unclean || self.marked || self.ro {
            return Ok(());
        }
        self.boot[106] |= 2;
        let b = self.boot.clone();
        let r = self.disk.write(0, &b).and_then(|_| self.disk.flush());
        if r.is_err() {
            self.fail();
        }
        self.marked = true;
        r
    }

    fn commit(&mut self, last: u32) -> Result<(), Error> {
        let mut fat = Vec::new();
        let mut dir = Vec::new();
        let mut dsecs = 0;
        for (&k, c) in &self.cache {
            if c.dirty != 0 {
                if k < self.heap {
                    fat.push(k);
                } else {
                    dsecs += c.dirty.count_ones();
                    dir.push(k);
                }
            }
        }
        if fat.is_empty() && dir.is_empty() && self.bdirty.is_empty() {
            return Ok(());
        }
        let r = self.write_out(&fat, &dir, last, dsecs);
        if r.is_err() {
            self.fail();
        }
        r
    }

    fn write_out(&mut self, fat: &[u64], dir: &[u64], last: u32, dsecs: u32) -> Result<(), Error> {
        if !fat.is_empty() || !self.bdirty.is_empty() || dsecs > 1 {
            self.mark()?;
        }
        let sec = self.sec as usize;
        let (lk, lbit) = if last >= 2 {
            let (k, _, i) = self.fat_pos(last);
            (k, 1u64 << (i / sec))
        } else {
            (u64::MAX, 0)
        };
        let dirty: Vec<u64> = core::mem::take(&mut self.bdirty).into_iter().collect();
        for s in dirty {
            let a = s * self.sec;
            let b = ((s + 1) * self.sec).min(self.bits.as_ref().map_or(0, |b| b.len() as u64));
            if a >= b {
                continue;
            }
            let (c, _) = locate(&self.bm_runs, (a / self.cs) as u32).ok_or(Error::Io)?;
            let dev = self.at(c) + a % self.cs;
            let bits = self.bits.take().ok_or(Error::Io)?;
            let r = self.disk.write(dev, &bits[a as usize..b as usize]);
            self.bits = Some(bits);
            r?;
        }
        for pass in 0..2 {
            for &k in fat {
                let Some(ch) = self.cache.get(&k) else { continue };
                let mask = match (pass, k == lk) {
                    (0, true) => ch.dirty & !lbit,
                    (0, false) => ch.dirty,
                    (_, true) => ch.dirty & lbit,
                    (_, false) => 0,
                };
                write_mask(&mut self.disk, &ch.buf, mask, sec, k)?;
            }
        }
        for &k in fat {
            if let Some(ch) = self.cache.get_mut(&k) {
                ch.dirty = 0;
            }
        }
        for &k in dir {
            if let Some(ch) = self.cache.get_mut(&k) {
                write_mask(&mut self.disk, &ch.buf, ch.dirty, sec, k)?;
                ch.dirty = 0;
            }
        }
        Ok(())
    }

    fn sync_all(&mut self) -> Result<(), Error> {
        self.commit(0)?;
        self.disk.flush()?;
        if self.marked {
            self.boot[106] &= !2;
            if self.bits.is_some() && self.boot[112] <= 100 {
                let used = (self.count - self.free.min(self.count)) as u64;
                self.boot[112] = (used * 100 / self.count as u64) as u8;
            }
            let b = self.boot.clone();
            self.disk.write(0, &b)?;
            self.disk.flush()?;
            self.marked = false;
        }
        Ok(())
    }

    fn data_write(&mut self, dev: u64, buf: &[u8]) -> Result<(), Error> {
        let ch = self.cs.min(4096);
        let lo = dev.saturating_sub(ch - 1).max(self.heap);
        let hi = dev + buf.len() as u64;
        if lo < hi {
            let stale: Vec<u64> = self.cache.range(lo..hi).map(|(&k, _)| k).collect();
            for k in stale {
                self.drop_chunk(k);
            }
        }
        self.disk.write(dev, buf)
    }

    fn zero_clusters(&mut self, runs: &[Run]) -> Result<(), Error> {
        if self.zero.is_empty() {
            self.zero = vec![0; MAX_IO];
        }
        for r in runs {
            let mut dev = self.at(r.at);
            let end = dev + r.len as u64 * self.cs;
            while dev < end {
                let n = (end - dev).min(MAX_IO as u64) as usize;
                let z = core::mem::take(&mut self.zero);
                let w = self.data_write(dev, &z[..n]);
                self.zero = z;
                w?;
                dev += n as u64;
            }
        }
        Ok(())
    }

    fn file(&self, ino: Ino) -> Result<&Node, Error> {
        let n = self.node(ino)?;
        if n.ent.attr & DIR != 0 {
            return Err(Error::IsDirectory);
        }
        Ok(n)
    }

    fn chain(&mut self, ino: Ino) -> Result<(), Error> {
        let n = self.node(ino)?;
        if n.chain.is_some() {
            return Ok(());
        }
        let (first, contig, size) = (n.ent.first, n.ent.contig, n.ent.size);
        let need = u32::try_from(size.div_ceil(self.cs)).map_err(|_| Error::Io)?;
        if need > 0 && first == 0 {
            return Err(Error::Io);
        }
        let runs = self.runs(first, contig, need)?;
        self.node_mut(ino)?.chain = Some(runs);
        Ok(())
    }

    fn map(&self, ino: Ino, pos: u64) -> Result<(u64, u64), Error> {
        let runs = self.nodes.get(&ino).and_then(|n| n.chain.as_ref()).ok_or(Error::Io)?;
        let (c, left) = locate(runs, (pos / self.cs) as u32).ok_or(Error::Io)?;
        Ok((self.at(c) + pos % self.cs, left as u64 * self.cs - pos % self.cs))
    }

    fn put_data(&mut self, ino: Ino, off: u64, data: Option<&[u8]>, len: u64) -> Result<(), Error> {
        if data.is_none() && self.zero.is_empty() {
            self.zero = vec![0; MAX_IO];
        }
        let mut done = 0u64;
        while done < len {
            let (dev, avail) = self.map(ino, off + done)?;
            let n = (len - done).min(avail).min(MAX_IO as u64) as usize;
            match data {
                Some(d) => self.data_write(dev, &d[done as usize..done as usize + n])?,
                None => {
                    let z = core::mem::take(&mut self.zero);
                    let r = self.data_write(dev, &z[..n]);
                    self.zero = z;
                    r?
                }
            }
            done += n as u64;
        }
        Ok(())
    }

    fn update(&mut self, ino: Ino, f: impl FnOnce(&mut [u8])) -> Result<(), Error> {
        let n = self.node(ino)?;
        if ino == ROOT {
            return Ok(());
        }
        let (key, off, cnt) = (n.dir, n.off, n.ent.n);
        self.dir(key)?;
        let mut set = self.read_set(key, off, cnt)?;
        if set[0] != FILE || set[1] as u32 + 1 != cnt || set_sum(&set) != le16(&set, 2) {
            return Err(Error::Io);
        }
        f(&mut set);
        let sum = set_sum(&set);
        set[2..4].copy_from_slice(&sum.to_le_bytes());
        self.write_set(key, off, &set)?;
        let e = self.decode(&set, cnt as usize).ok_or(Error::Io)?;
        if let Some(d) = self.dirs.get_mut(&key) {
            d.ents.insert(off, e.clone());
        }
        if let Some(n) = self.nodes.get_mut(&ino) {
            n.ent = e;
        }
        Ok(())
    }

    fn grow(&mut self, ino: Ino, off: u64, data: Option<&[u8]>, len: u64) -> Result<u64, Error> {
        if self.shared(ino) || self.file(ino)?.ent.locked {
            return Err(Error::Io);
        }
        let first = self.file(ino)?.ent.first;
        self.touch(first);
        self.chain(ino)?;
        let n = self.file(ino)?;
        let (size, valid, contig) = (n.ent.size, n.ent.valid, n.ent.contig);
        let runs = n.chain.clone().unwrap_or_default();
        let cs = self.cs;
        let have = total(&runs);
        let last = runs.last().map_or(0, |r| r.at + r.len - 1);
        let mut len = len;
        let mut end = off + len;
        let need = u32::try_from(size.max(end).div_ceil(cs)).map_err(|_| Error::TooBig)?;
        let mut got = Vec::new();
        if need > have {
            got = self.alloc(need - have, if last != 0 { last + 1 } else { 0 })?;
            let k = total(&got);
            if k < need - have {
                let cap = (have as u64 + k as u64) * cs;
                if cap <= off || (data.is_none() && cap < end) {
                    return Err(Error::NoSpace);
                }
                len = cap - off;
                end = cap;
            }
        }
        let new_size = size.max(end);
        let mut all = runs.clone();
        for r in &got {
            push(&mut all, r.at, r.len);
        }
        let keep_contig = got.is_empty() && (contig || first == 0) || (all.len() == 1 && (contig || first == 0));
        self.node_mut(ino)?.chain = Some(all.clone());
        let wrote = (|| {
            if data.is_some() && off > valid {
                self.put_data(ino, valid, None, off - valid)?;
            }
            self.put_data(ino, off, data, if data.is_some() { len } else { 0 })?;
            let tail = end.next_multiple_of(self.sec) - end;
            if data.is_some() && end > valid && tail > 0 {
                self.put_data(ino, end, None, tail)?;
            }
            Ok(())
        })();
        if let Err(e) = wrote {
            if let Ok(n) = self.node_mut(ino) {
                n.chain = Some(runs);
            }
            return Err(e);
        }
        let new_first = all.first().map_or(0, |r| r.at);
        let new_valid = if data.is_some() { valid.max(end) } else { valid };
        let r = self.grow_meta(ino, &got, &runs, last, keep_contig, contig, new_first, new_size, new_valid);
        if r.is_err() {
            self.fail();
        }
        r.map(|_| len)
    }

    #[allow(clippy::too_many_arguments)]
    fn grow_meta(&mut self, ino: Ino, got: &[Run], old: &[Run], last: u32, keep: bool, was: bool, first: u32, size: u64, valid: u64) -> Result<(), Error> {
        let mut link = 0;
        if !got.is_empty() {
            let n = self.node(ino)?;
            let at = (n.dir, n.off);
            self.claim(got, at);
            if !keep {
                if was || last == 0 {
                    let mut all = old.to_vec();
                    for r in got {
                        push(&mut all, r.at, r.len);
                    }
                    self.link(&all)?;
                } else {
                    self.link(got)?;
                    self.set(last, got[0].at)?;
                    link = last;
                }
            }
            self.commit(link)?;
        }
        let (ts, ms) = now_stamp(clock::now());
        self.update(ino, |set| {
            let a = le16(set, 4) | ARCH;
            set[4..6].copy_from_slice(&a.to_le_bytes());
            set[12..16].copy_from_slice(&ts.to_le_bytes());
            set[16..20].copy_from_slice(&ts.to_le_bytes());
            set[21] = ms;
            set[23] = 0x80;
            set[24] = 0x80;
            let s = &mut set[32..64];
            s[1] = if first == 0 { 1 } else if keep { 3 } else { 1 };
            s[8..16].copy_from_slice(&valid.to_le_bytes());
            s[20..24].copy_from_slice(&first.to_le_bytes());
            s[24..32].copy_from_slice(&size.to_le_bytes());
        })?;
        self.commit(0)?;
        if first != 0 && *self.owner.entry(first).or_insert(ino) != ino {
            self.cross.insert(first);
        }
        Ok(())
    }

    fn shrink(&mut self, ino: Ino, size: u64) -> Result<(), Error> {
        if self.shared(ino) || self.file(ino)?.ent.locked {
            return Err(Error::Io);
        }
        let first = self.file(ino)?.ent.first;
        self.touch(first);
        self.chain(ino)?;
        let n = self.file(ino)?;
        let (valid, contig, off, key) = (n.ent.valid, n.ent.contig, n.off, n.dir);
        let mut runs = n.chain.clone().unwrap_or_default();
        let keep = size.div_ceil(self.cs) as u32;
        let gone = cut(&mut runs, keep);
        let tail = runs.last().map(|r| r.at + r.len - 1);
        let new_first = if keep == 0 { 0 } else { first };
        if !gone.is_empty() {
            self.mark()?;
        }
        let r = (|| {
            let (ts, ms) = now_stamp(clock::now());
            self.update(ino, |set| {
                let a = le16(set, 4) | ARCH;
                set[4..6].copy_from_slice(&a.to_le_bytes());
                set[12..16].copy_from_slice(&ts.to_le_bytes());
                set[16..20].copy_from_slice(&ts.to_le_bytes());
                set[21] = ms;
                set[23] = 0x80;
                set[24] = 0x80;
                let s = &mut set[32..64];
                s[1] = if new_first == 0 { 1 } else if contig { 3 } else { 1 };
                s[8..16].copy_from_slice(&valid.min(size).to_le_bytes());
                s[20..24].copy_from_slice(&new_first.to_le_bytes());
                s[24..32].copy_from_slice(&size.to_le_bytes());
            })?;
            self.commit(0)?;
            let pad = size.next_multiple_of(self.sec) - size;
            if size < valid && pad > 0 {
                self.put_data(ino, size, None, pad)?;
            }
            if !gone.is_empty() {
                if let Some(t) = tail
                    && !contig
                {
                    self.set(t, EOC)?;
                    self.commit(0)?;
                }
                let list = clusters(&gone);
                self.release(&list, (key, off));
                self.commit(0)?;
            }
            Ok(())
        })();
        if r.is_err() {
            self.fail();
            return r;
        }
        if new_first == 0 && self.owner.get(&first) == Some(&ino) {
            self.owner.remove(&first);
        }
        if let Ok(n) = self.node_mut(ino) {
            n.chain = Some(runs);
        }
        Ok(())
    }

    fn slots(&mut self, key: u32, n: u32) -> Result<(u64, u32, u64), Error> {
        let d = self.dirs.get(&key).ok_or(Error::Io)?;
        let (len, end, holes, miss) = (d.len, d.end, d.holes, d.miss);
        let sec = self.sec;
        let span = n as u64 * 32;
        let fits = |at: u64| span > sec || at % sec + span <= sec;
        if holes >= n && n < miss {
            let mut run = 0;
            let mut at = 0;
            let mut off = 0;
            while off < end {
                if span <= sec && off % sec == 0 {
                    run = 0;
                }
                let t = self.entry(key, off)?[0];
                if t & 0x80 == 0 && t != 0 {
                    if run == 0 {
                        at = off;
                    }
                    run += 1;
                    if run == n && fits(at) {
                        return Ok((at, 0, at));
                    }
                } else {
                    run = 0;
                }
                off += 32;
            }
            if let Some(d) = self.dirs.get_mut(&key) {
                d.miss = n;
            }
        }
        let mut at = end;
        if !fits(at) {
            at = (at / sec + 1) * sec;
        }
        if at + span <= len {
            return Ok((at, 0, end));
        }
        if at > len {
            at = len;
        }
        let grow = (at + span - len).div_ceil(self.cs) as u32;
        if len + grow as u64 * self.cs > MAX_DIR {
            return Err(Error::NoSpace);
        }
        Ok((at, grow, end))
    }

    fn place(&mut self, key: u32, at: u64, pad: u64, set: &[u8]) -> Result<(), Error> {
        let d = self.dirs.get(&key).ok_or(Error::Io)?;
        let (end, len) = (d.end, d.len);
        let after = at + set.len() as u64;
        if at >= end {
            let mut p = [0u8; 32];
            p[0] = PAD;
            let mut o = pad;
            while o < at {
                self.put(key, o, &p)?;
                o += 32;
            }
            if after < len && self.entry(key, after)?[0] != 0 {
                self.put(key, after, &[0u8; 32])?;
            }
            self.commit(0)?;
            if let Some(d) = self.dirs.get_mut(&key) {
                let p = ((at - pad) / 32) as u32;
                d.holes += p;
                if p >= d.miss {
                    d.miss = p + 1;
                }
                d.end = after;
            }
        } else if let Some(d) = self.dirs.get_mut(&key) {
            d.holes = d.holes.saturating_sub(set.len() as u32 / 32);
        }
        let head = ((self.sec - at % self.sec) as usize).min(set.len());
        if head < set.len() {
            self.write_set(key, at + head as u64, &set[head..])?;
            self.commit(0)?;
        }
        self.write_set(key, at, &set[..head])?;
        self.commit(0)
    }

    fn erase(&mut self, key: u32, off: u64, n: u32) -> Result<(), Error> {
        let sec = self.sec;
        let split = off / sec != (off + n as u64 * 32 - 1) / sec;
        for i in 0..n as u64 {
            let o = off + i * 32;
            if split && o / sec != off / sec {
                self.commit(0)?;
            }
            let mut e = self.entry(key, o)?;
            e[0] &= 0x7F;
            self.put(key, o, &e)?;
        }
        self.commit(0)?;
        if let Some(d) = self.dirs.get_mut(&key) {
            d.holes += n;
            d.miss = u32::MAX;
            d.ents.remove(&off);
        }
        Ok(())
    }

    fn extend_dir(&mut self, dir: Ino, key: u32, got: &[Run]) -> Result<(), Error> {
        let d = self.dirs.get(&key).ok_or(Error::Io)?;
        let old = d.runs.clone();
        let last = old.last().map_or(0, |r| r.at + r.len - 1);
        let k = total(got) as u64;
        self.zero_clusters(got)?;
        let at = if dir == ROOT { (0, 0) } else { self.node(dir).map(|n| (n.dir, n.off))? };
        self.claim(got, at);
        let mut all = old.clone();
        for r in got {
            push(&mut all, r.at, r.len);
        }
        let n = self.node(dir)?;
        let contig = n.ent.contig && key != self.root_key;
        let keep = contig && all.len() == 1;
        let mut link = 0;
        if !keep {
            if contig {
                self.link(&all)?;
            } else {
                self.link(got)?;
                self.set(last, got[0].at)?;
                link = last;
            }
        }
        self.commit(link)?;
        if key != self.root_key {
            let size = self.node(dir)?.ent.size + k * self.cs;
            self.update(dir, |set| {
                let s = &mut set[32..64];
                s[1] = if keep { 3 } else { 1 };
                s[8..16].copy_from_slice(&size.to_le_bytes());
                s[24..32].copy_from_slice(&size.to_le_bytes());
            })?;
            self.commit(0)?;
        }
        let cs = self.cs;
        if let Some(d) = self.dirs.get_mut(&key) {
            d.runs = all;
            d.len += k * cs;
        }
        Ok(())
    }

    fn build(&self, units: &[u16], up: &[u16], head: &[u8], stream: &[u8], extra: &[u8]) -> Vec<u8> {
        let names = units.len().div_ceil(15);
        let n = 2 + names + extra.len() / 32;
        let mut set = vec![0u8; n * 32];
        set[..32].copy_from_slice(&head[..32]);
        set[0] = FILE;
        set[1] = (n - 1) as u8;
        set[32..64].copy_from_slice(&stream[..32]);
        set[32] = STREAM;
        set[35] = units.len() as u8;
        set[36..38].copy_from_slice(&name_hash(up).to_le_bytes());
        for k in 0..names {
            let e = &mut set[64 + k * 32..96 + k * 32];
            e[0] = NAME;
            for j in 0..15 {
                let u = units.get(k * 15 + j).copied().unwrap_or(0);
                e[2 + j * 2..4 + j * 2].copy_from_slice(&u.to_le_bytes());
            }
        }
        set[(2 + names) * 32..].copy_from_slice(extra);
        let sum = set_sum(&set);
        set[2..4].copy_from_slice(&sum.to_le_bytes());
        set
    }

    fn create_at(&mut self, dir: Ino, name: &str, is_dir: bool) -> Result<Ino, Error> {
        self.writable()?;
        let key = self.dir_rw(dir)?;
        let units = valid(name)?;
        let up = self.upcase(&units);
        if self.find(key, &up).is_some() {
            return Err(Error::Exists);
        }
        let n = 2 + units.len().div_ceil(15) as u32;
        let (at, grow, pad) = self.slots(key, n)?;
        let last = self.dirs.get(&key).and_then(|d| d.runs.last()).map_or(0, |r| r.at + r.len);
        let need = grow + is_dir as u32;
        let mut g1 = self.alloc(need, last)?;
        if total(&g1) < need {
            return Err(Error::NoSpace);
        }
        let g2 = rebase(cut(&mut g1, grow));
        let (ts, ms) = now_stamp(clock::now());
        let mut head = [0u8; 32];
        head[4..6].copy_from_slice(&(if is_dir { DIR } else { ARCH }).to_le_bytes());
        for o in [8, 12, 16] {
            head[o..o + 4].copy_from_slice(&ts.to_le_bytes());
        }
        head[20] = ms;
        head[21] = ms;
        head[22] = 0x80;
        head[23] = 0x80;
        head[24] = 0x80;
        let mut stream = [0u8; 32];
        let first = g2.first().map_or(0, |r| r.at);
        if is_dir {
            stream[1] = 3;
            stream[8..16].copy_from_slice(&self.cs.to_le_bytes());
            stream[20..24].copy_from_slice(&first.to_le_bytes());
            stream[24..32].copy_from_slice(&self.cs.to_le_bytes());
        } else {
            stream[1] = 1;
        }
        let set = self.build(&units, &up, &head, &stream, &[]);
        self.mark()?;
        let r = (|| {
            if !g2.is_empty() {
                self.zero_clusters(&g2)?;
                self.claim(&g2, (key, at));
                self.commit(0)?;
            }
            if !g1.is_empty() {
                self.extend_dir(dir, key, &g1)?;
            }
            self.place(key, at, pad, &set)
        })();
        if r.is_err() {
            self.fail();
            r?;
        }
        let ent = self.decode(&set, set.len() / 32).ok_or(Error::Io)?;
        if let Some(d) = self.dirs.get_mut(&key) {
            d.ents.insert(at, ent);
        }
        self.adopt(dir, key, at)
    }

    fn remove_at(&mut self, dir: Ino, name: &str) -> Result<(), Error> {
        self.writable()?;
        let key = self.dir_rw(dir)?;
        let units: Vec<u16> = name.encode_utf16().collect();
        let up = self.upcase(&units);
        let off = self.find(key, &up).ok_or(Error::NotFound)?;
        let ino = self.adopt(dir, key, off)?;
        let n = self.node(ino)?;
        let (first, cnt, is_dir, locked) = (n.ent.first, n.ent.n, n.ent.attr & DIR != 0, n.ent.locked);
        if locked {
            return Err(Error::ReadOnly);
        }
        self.touch(first);
        let shared = self.shared(ino);
        if is_dir {
            if shared {
                return Err(Error::Io);
            }
            self.dir(first)?;
            if self.dirs.get(&first).is_some_and(|d| !d.ents.is_empty() || d.junk > 0 || d.strange) {
                return Err(Error::NotEmpty);
            }
        }
        let list = if shared {
            Vec::new()
        } else {
            let n = self.node(ino)?;
            let (f, c, s) = (n.ent.first, n.ent.contig, n.ent.size);
            let need = u32::try_from(s.div_ceil(self.cs)).map_err(|_| Error::Io)?;
            if need > 0 && f == 0 {
                return Err(Error::Io);
            }
            clusters(&self.runs(f, c, need)?)
        };
        self.mark()?;
        let r = (|| {
            self.erase(key, off, cnt)?;
            if !list.is_empty() {
                self.release(&list, (key, off));
                self.commit(0)?;
            }
            Ok(())
        })();
        if r.is_err() {
            self.fail();
            return r;
        }
        self.locs.remove(&(key, off));
        self.nodes.remove(&ino);
        if self.owner.get(&first) == Some(&ino) {
            self.owner.remove(&first);
        }
        if is_dir {
            self.dirs.remove(&first);
        }
        Ok(())
    }

    fn rename_at(&mut self, dir: Ino, name: &str, to_dir: Ino, to_name: &str) -> Result<(), Error> {
        self.writable()?;
        let to = self.dir_rw(to_dir)?;
        let key = self.dir_rw(dir)?;
        self.dir(to)?;
        let src: Vec<u16> = name.encode_utf16().collect();
        let sup = self.upcase(&src);
        let off = self.find(key, &sup).ok_or(Error::NotFound)?;
        let ino = self.adopt(dir, key, off)?;
        let units = valid(to_name)?;
        let up = self.upcase(&units);
        if let Some(j) = self.find(to, &up)
            && self.adopt(to_dir, to, j)? != ino
        {
            return Err(Error::Exists);
        }
        let n = self.node(ino)?;
        let (first, cnt, is_dir, locked) = (n.ent.first, n.ent.n, n.ent.attr & DIR != 0, n.ent.locked);
        if key == to && n.ent.name == to_name {
            return Ok(());
        }
        if locked {
            return Err(Error::ReadOnly);
        }
        if is_dir && to_dir != dir {
            let mut p = to_dir;
            for _ in 0..=self.nodes.len() {
                if p == ino {
                    return Err(Error::InvalidName);
                }
                if p == ROOT {
                    break;
                }
                p = self.node(p)?.parent;
            }
            if self.shared(ino) {
                return Err(Error::Io);
            }
        }
        let old = self.read_set(key, off, cnt)?;
        if old[0] != FILE || old[1] as u32 + 1 != cnt || set_sum(&old) != le16(&old, 2) {
            return Err(Error::Io);
        }
        let names = (old[35] as usize).div_ceil(15);
        let extra = old[(2 + names) * 32..].to_vec();
        let set = self.build(&units, &up, &old[..32], &old[32..64], &extra);
        let k = set.len() as u32 / 32;
        let sec = self.sec;
        let inside = off / sec == (off + cnt as u64 * 32 - 1) / sec;
        let new_off = if key == to && k <= cnt && inside {
            let r = (|| {
                self.write_set(key, off, &set)?;
                let mut p = [0u8; 32];
                p[0] = PAD;
                for i in k..cnt {
                    self.put(key, off + i as u64 * 32, &p)?;
                }
                self.commit(0)
            })();
            if r.is_err() {
                self.fail();
                return r;
            }
            if let Some(d) = self.dirs.get_mut(&key) {
                d.holes += cnt - k;
                d.miss = u32::MAX;
            }
            off
        } else {
            let (at, grow, pad) = self.slots(to, k)?;
            let last = self.dirs.get(&to).and_then(|d| d.runs.last()).map_or(0, |r| r.at + r.len);
            let got = self.alloc(grow, last)?;
            if total(&got) < grow {
                return Err(Error::NoSpace);
            }
            self.mark()?;
            let r = (|| {
                if !got.is_empty() {
                    self.extend_dir(to_dir, to, &got)?;
                }
                self.place(to, at, pad, &set)?;
                self.erase(key, off, cnt)
            })();
            if r.is_err() {
                self.fail();
                return r;
            }
            at
        };
        let ent = self.decode(&set, k as usize).ok_or(Error::Io)?;
        if let Some(d) = self.dirs.get_mut(&key) {
            d.ents.remove(&off);
        }
        if let Some(d) = self.dirs.get_mut(&to) {
            d.ents.insert(new_off, ent.clone());
        }
        self.locs.remove(&(key, off));
        self.locs.insert((to, new_off), ino);
        let node = self.node_mut(ino)?;
        node.parent = to_dir;
        node.dir = to;
        node.off = new_off;
        node.ent = Ent { first, ..ent };
        self.restart();
        Ok(())
    }

    fn stamp_at(&mut self, ino: Ino, secs: u64) -> Result<(), Error> {
        self.writable()?;
        if ino == ROOT {
            self.node(ino)?;
            return Ok(());
        }
        if self.node(ino)?.ent.locked {
            return Err(Error::ReadOnly);
        }
        let (ts, ms) = now_stamp(secs);
        self.update(ino, |set| {
            set[12..16].copy_from_slice(&ts.to_le_bytes());
            set[21] = ms;
            set[23] = 0x80;
        })?;
        self.commit(0)
    }

    fn read_at(&mut self, ino: Ino, off: u64, buf: &mut [u8]) -> Result<usize, Error> {
        let n = self.file(ino)?;
        let (size, valid) = (n.ent.size, n.ent.valid);
        if valid > size {
            return Err(Error::Io);
        }
        if off >= size || buf.is_empty() {
            return Ok(0);
        }
        let len = (buf.len() as u64).min(size - off) as usize;
        self.chain(ino)?;
        let mut done = 0;
        while done < len {
            let pos = off + done as u64;
            if pos >= valid {
                buf[done..len].fill(0);
                break;
            }
            let (dev, avail) = self.map(ino, pos)?;
            let k = ((len - done) as u64).min(avail).min(valid - pos) as usize;
            if k >= DIRECT {
                self.disk.read(dev, &mut buf[done..done + k])?;
            } else {
                self.disk.read_ahead(dev, &mut buf[done..done + k], dev + avail.min(MAX_IO as u64))?;
            }
            done += k;
        }
        Ok(len)
    }
}

fn write_mask(disk: &mut Disk, buf: &[u8], mask: u64, sec: usize, dest: u64) -> Result<(), Error> {
    let n = buf.len() / sec;
    let mut s = 0;
    while s < n {
        if mask & (1u64 << s) == 0 {
            s += 1;
            continue;
        }
        let a = s;
        while s < n && mask & (1u64 << s) != 0 {
            s += 1;
        }
        disk.write(dest + (a * sec) as u64, &buf[a * sec..s * sec])?;
    }
    Ok(())
}

impl FileSystem for Exfat {
    fn kind(&self) -> &'static str {
        "exfat"
    }

    fn label(&self) -> String {
        self.label.clone()
    }

    fn root(&self) -> Ino {
        ROOT
    }

    fn read_only(&self) -> bool {
        self.ro
    }

    fn meta(&mut self, ino: Ino) -> Result<Meta, Error> {
        let n = self.node(ino)?;
        let dir = n.ent.attr & DIR != 0;
        Ok(Meta { dir, size: if dir { 0 } else { n.ent.size }, mtime: n.ent.mtime, read_only: n.ent.attr & RO != 0, posix: None })
    }

    fn list(&mut self, dir: Ino) -> Result<Vec<(String, Ino)>, Error> {
        let key = self.dir_key(dir)?;
        let offs: Vec<u64> = self.dirs.get(&key).map(|d| d.ents.keys().copied().collect()).unwrap_or_default();
        let mut out = Vec::with_capacity(offs.len());
        for off in offs {
            let ino = self.adopt(dir, key, off)?;
            out.push((self.node(ino)?.ent.name.clone(), ino));
        }
        self.trim();
        Ok(out)
    }

    fn lookup(&mut self, dir: Ino, name: &str) -> Result<Ino, Error> {
        let key = self.dir_key(dir)?;
        let r = match name {
            "." => Ok(dir),
            ".." => Ok(self.node(dir)?.parent),
            _ => {
                let units: Vec<u16> = name.encode_utf16().collect();
                let up = self.upcase(&units);
                match self.find(key, &up) {
                    Some(off) => self.adopt(dir, key, off),
                    None => Err(Error::NotFound),
                }
            }
        };
        self.trim();
        r
    }

    fn read(&mut self, ino: Ino, offset: u64, buf: &mut [u8]) -> Result<usize, Error> {
        let r = self.read_at(ino, offset, buf);
        self.trim();
        r
    }

    fn write(&mut self, ino: Ino, offset: u64, data: &[u8]) -> Result<usize, Error> {
        self.writable()?;
        self.file(ino)?;
        if data.is_empty() {
            return Ok(0);
        }
        let r = self.grow(ino, offset, Some(data), data.len() as u64).map(|n| n as usize);
        self.done(r)
    }

    fn truncate(&mut self, ino: Ino, size: u64) -> Result<(), Error> {
        self.writable()?;
        let cur = self.file(ino)?.ent.size;
        let r = if size > cur {
            self.grow(ino, size, None, 0).map(|_| ())
        } else if size < cur {
            self.shrink(ino, size)
        } else {
            Ok(())
        };
        self.done(r)
    }

    fn create(&mut self, dir: Ino, name: &str, is_dir: bool) -> Result<Ino, Error> {
        let r = self.create_at(dir, name, is_dir);
        self.done(r)
    }

    fn remove(&mut self, dir: Ino, name: &str) -> Result<(), Error> {
        let r = self.remove_at(dir, name);
        self.done(r)
    }

    fn rename(&mut self, dir: Ino, name: &str, to_dir: Ino, to_name: &str) -> Result<(), Error> {
        let r = self.rename_at(dir, name, to_dir, to_name);
        self.done(r)
    }

    fn set_mtime(&mut self, ino: Ino, secs: u64) -> Result<(), Error> {
        let r = self.stamp_at(ino, secs);
        self.done(r)
    }

    fn usage(&mut self) -> Result<(u64, u64), Error> {
        if self.ro && self.bits.is_none() {
            if !self.counted {
                self.free = self.count_free()?;
                self.counted = true;
            }
        } else {
            self.bitmap()?;
        }
        Ok((self.count as u64 * self.cs, self.free as u64 * self.cs))
    }

    fn extents(&mut self, ino: Ino) -> Result<Vec<(u64, u64)>, Error> {
        self.chain(ino)?;
        let runs = self.file(ino)?.chain.clone().ok_or(Error::Io)?;
        let bs = self.disk.bs();
        let mut out: Vec<(u64, u64)> = Vec::new();
        for r in runs {
            let start = (self.disk.base() + self.at(r.at)) / bs;
            let count = r.len as u64 * self.cs / bs;
            match out.last_mut() {
                Some(last) if last.0 + last.1 == start => last.1 += count,
                _ => out.push((start, count)),
            }
        }
        Ok(out)
    }

    fn sync(&mut self) -> Result<(), Error> {
        if self.ro {
            return Ok(());
        }
        if self.broken {
            return Err(Error::Io);
        }
        let r = self.sync_all();
        if r.is_err() {
            self.fail();
        }
        r
    }

    fn background(&mut self, budget_us: u64) -> bool {
        if self.check.is_none() || self.broken || self.ro {
            return false;
        }
        let t0 = clock_us();
        loop {
            match self.step() {
                Ok(true) => {}
                Ok(false) => break,
                Err(_) => {
                    self.give_up(String::from("read error while checking"));
                    if self.cache.values().any(|c| c.dirty != 0) || !self.bdirty.is_empty() {
                        self.fail();
                    }
                    break;
                }
            }
            if clock_us().wrapping_sub(t0) >= budget_us {
                self.trim();
                return self.check.is_some();
            }
        }
        self.trim();
        false
    }

    fn health(&self) -> Option<String> {
        if let Some(p) = &self.problem {
            return Some(p.clone());
        }
        if let Some(ck) = &self.check {
            let pct = match ck.phase {
                Phase::Walk => {
                    let used = self.count.saturating_sub(self.free) as u64;
                    (ck.s.marked * 90).checked_div(used).unwrap_or(0).min(90)
                }
                Phase::Fix => 90,
                Phase::Sweep(c) => 90 + c as u64 * 9 / (self.count as u64 + 2),
                Phase::Finish => 99,
            };
            return Some(format!("checking… {pct}%"));
        }
        if let Some(w) = self.why {
            return Some(format!("read-only: {w}"));
        }
        if self.unclean {
            return Some(String::from("not safely removed"));
        }
        None
    }
}

impl Exfat {
    fn give_up(&mut self, why: String) {
        self.check = None;
        self.problem = Some(why);
    }

    fn restart(&mut self) {
        if let Some(ck) = self.check.as_mut() {
            ck.s.reset();
            if self.seed().is_err() {
                self.give_up(String::from("system files are damaged"));
            }
        }
    }

    fn touch(&mut self, first: u32) {
        if first != 0 && self.check.as_ref().is_some_and(|ck| ck.chain.as_ref().is_some_and(|c| c.first == first)) {
            self.restart();
        }
    }

    fn seed(&mut self) -> Result<(), Error> {
        self.bitmap()?;
        let root = self.root_runs()?;
        let mut sys = self.bm_runs.clone();
        sys.extend_from_slice(&self.up_runs);
        sys.extend_from_slice(&root);
        let ck = self.check.as_mut().ok_or(Error::Io)?;
        ck.phase = Phase::Walk;
        ck.chain = None;
        ck.cuts.clear();
        ck.junk.clear();
        ck.torn.clear();
        ck.owners.clear();
        for &c in &clusters(&sys) {
            if !ck.s.mark(c) {
                return Err(Error::Io);
            }
        }
        ck.s.stack.push((self.root_key, 0, String::new()));
        for c in clusters(&sys) {
            self.set_bit(c, true);
        }
        self.commit(0)
    }

    fn step(&mut self) -> Result<bool, Error> {
        let Some(ck) = self.check.as_ref() else { return Ok(false) };
        match ck.phase {
            Phase::Walk => self.walk_step(),
            Phase::Fix => self.fix_step(),
            Phase::Sweep(c) => self.sweep_step(c),
            Phase::Finish => self.finish(),
        }
    }

    fn walk_step(&mut self) -> Result<bool, Error> {
        if self.check.as_ref().is_some_and(|ck| ck.chain.is_some()) {
            return self.chain_step();
        }
        let ck = self.check.as_mut().ok_or(Error::Io)?;
        if ck.s.cur.is_none() {
            let Some((key, parent, path)) = ck.s.stack.pop() else {
                ck.phase = Phase::Fix;
                return Ok(true);
            };
            ck.s.cur = Some((key, parent, 0, path));
        }
        let (key, _, start, path) = ck.s.cur.clone().ok_or(Error::Io)?;
        if self.dir(key).is_err() {
            self.give_up(format!("unreadable folder {}", shown(&path)));
            return Ok(false);
        }
        let len = self.dirs.get(&key).map_or(0, |d| d.len);
        let mut off = start;
        let mut end = false;
        for _ in 0..64 {
            if off + 32 > len {
                end = true;
                break;
            }
            let e = self.entry(key, off)?;
            let t = e[0];
            if t == 0 {
                end = true;
                break;
            }
            if t & 0x80 == 0 {
                off += 32;
                continue;
            }
            match t {
                FILE => {
                    let n = e[1] as u64 + 1;
                    let set = if (3..=19).contains(&n) && off + n * 32 <= len { Some(self.read_set(key, off, n as u32)?) } else { None };
                    let good = set.as_ref().and_then(|s| self.entry_set(s));
                    let torn = good.is_none() && set.as_ref().is_some_and(|s| self.repairable(s, off));
                    let ent = match (good, torn) {
                        (Some(e), _) => e,
                        (None, true) => match set.as_ref().and_then(|s| self.decode(s, s.len() / 32)) {
                            Some(e) => {
                                if let Some(ck) = self.check.as_mut() {
                                    ck.torn.push((key, off));
                                }
                                e
                            }
                            None => {
                                self.give_up(format!("damaged entry in {}", shown(&path)));
                                return Ok(false);
                            }
                        },
                        (None, false) => {
                            self.give_up(format!("damaged entry in {}", shown(&path)));
                            return Ok(false);
                        }
                    };
                    if ent.locked {
                        self.give_up(format!("unsupported entries: {}", shown(&join(&path, &ent.name))));
                        return Ok(false);
                    }
                    let name = join(&path, &ent.name);
                    let at = off;
                    off += n * 32;
                    if let Some(why) = self.walk_ent(key, at, &ent, name) {
                        self.give_up(why);
                        return Ok(false);
                    }
                    if self.check.as_ref().is_some_and(|ck| ck.chain.is_some()) {
                        break;
                    }
                }
                0x81..=0x83 => off += 32,
                0xA0..=0xBF => off += (e[1] as u64 + 1) * 32,
                0xC0..=0xFF => {
                    if let Some(ck) = self.check.as_mut() {
                        ck.junk.insert(key);
                    }
                    off += 32;
                }
                _ => {
                    self.give_up(format!("unknown entries in {}", shown(&path)));
                    return Ok(false);
                }
            }
        }
        let ck = self.check.as_mut().ok_or(Error::Io)?;
        if end {
            ck.s.done.insert(key);
            ck.s.cur = None;
        } else if let Some(c) = ck.s.cur.as_mut() {
            c.2 = off;
        }
        Ok(true)
    }

    fn repairable(&self, set: &[u8], off: u64) -> bool {
        let n = set.len() as u64 / 32;
        let sec = self.sec;
        if off / sec == (off + n * 32 - 1) / sec {
            return false;
        }
        let Some(e) = self.decode(set, n as usize) else { return false };
        name_hash(&e.up) == le16(set, 36)
    }

    fn walk_ent(&mut self, key: u32, off: u64, e: &Ent, name: String) -> Option<String> {
        let dir = e.attr & DIR != 0;
        let cs = self.cs;
        if e.valid > e.size || (dir && (e.size == 0 || !e.size.is_multiple_of(cs) || e.valid != e.size)) {
            return Some(format!("bad sizes: {}", shown(&name)));
        }
        let need = e.size.div_ceil(cs);
        if need == 0 {
            return None;
        }
        if e.first < 2 || e.first >= self.count + 2 || need > self.count as u64 {
            return Some(format!("bad cluster chain: {}", shown(&name)));
        }
        if dir && e.size > MAX_DIR {
            return Some(format!("folder too large: {}", shown(&name)));
        }
        if dir {
            let Some(&pino) = self.owner.get(&key) else { return Some(format!("damaged folder: {}", shown(&name))) };
            if self.adopt(pino, key, off).is_err() || !self.owner.contains_key(&e.first) {
                return Some(format!("damaged folder: {}", shown(&name)));
            }
        }
        let ck = self.check.as_mut()?;
        ck.chain = Some(Chain { c: e.first, n: 0, need: need as u32, contig: e.contig, dir, at: Some((key, off)), first: e.first, parent: key, path: name });
        None
    }

    fn chain_step(&mut self) -> Result<bool, Error> {
        let count = self.count;
        let mut ch = self.check.as_mut().and_then(|ck| ck.chain.take()).ok_or(Error::Io)?;
        let mut fixed = false;
        for _ in 0..STEP {
            let c = ch.c;
            if c < 2 || c >= count + 2 {
                self.give_up(format!("bad cluster chain: {}", shown(&ch.path)));
                return Ok(false);
            }
            let ck = self.check.as_mut().ok_or(Error::Io)?;
            let theirs = ck.s.fresh.get(c) && ck.owners.range(..=c).next_back().is_none_or(|(&a, &(n, at))| c >= a + n || Some(at) != ch.at);
            if theirs || !ck.s.mark(c) {
                self.give_up(format!("cross-linked clusters: {}", shown(&ch.path)));
                return Ok(false);
            }
            if !self.used(c) {
                self.set_bit(c, true);
                fixed = true;
            }
            ch.n += 1;
            let v = if ch.contig { c + 1 } else { self.get(c)? };
            if ch.n == ch.need {
                if !ch.contig && v != EOC
                    && let Some((key, off)) = ch.at
                    && let Some(ck) = self.check.as_mut()
                {
                    ck.cuts.push(Cut { key, off, first: ch.first, keep: ch.need, last: c });
                }
                if fixed {
                    self.commit(0)?;
                }
                if ch.dir
                    && let Some(ck) = self.check.as_mut()
                {
                    ck.s.stack.push((ch.first, ch.parent, ch.path));
                }
                return Ok(true);
            }
            ch.c = v;
        }
        if fixed {
            self.commit(0)?;
        }
        if let Some(ck) = self.check.as_mut() {
            ck.chain = Some(ch);
        }
        Ok(true)
    }

    fn fix_step(&mut self) -> Result<bool, Error> {
        let ck = self.check.as_mut().ok_or(Error::Io)?;
        if let Some(c) = ck.cuts.pop() {
            self.apply_cut(c)?;
            return Ok(true);
        }
        if let Some((key, off)) = ck.torn.pop() {
            self.fix_torn(key, off)?;
            return Ok(true);
        }
        if let Some(key) = ck.junk.pop_first() {
            self.fix_junk(key)?;
            return Ok(true);
        }
        ck.phase = Phase::Sweep(2);
        Ok(true)
    }

    fn apply_cut(&mut self, c: Cut) -> Result<(), Error> {
        if self.dir(c.key).is_err() {
            return Ok(());
        }
        let Some(e) = self.dirs.get(&c.key).and_then(|d| d.ents.get(&c.off)) else { return Ok(()) };
        if e.first != c.first || e.contig || e.size.div_ceil(self.cs) != c.keep as u64 {
            return Ok(());
        }
        self.set(c.last, EOC)?;
        self.commit(0)
    }

    fn fix_torn(&mut self, key: u32, off: u64) -> Result<(), Error> {
        if self.dir(key).is_err() {
            return Ok(());
        }
        let e = self.entry(key, off)?;
        let n = e[1] as u64 + 1;
        if e[0] != FILE || !(3..=19).contains(&n) {
            return Ok(());
        }
        let mut set = self.read_set(key, off, n as u32)?;
        if self.entry_set(&set).is_some() || !self.repairable(&set, off) {
            return Ok(());
        }
        let sum = set_sum(&set);
        set[2..4].copy_from_slice(&sum.to_le_bytes());
        self.put(key, off, &set[..32])?;
        self.commit(0)?;
        self.dirs.remove(&key);
        Ok(())
    }

    fn fix_junk(&mut self, key: u32) -> Result<(), Error> {
        if self.dir(key).is_err() {
            return Ok(());
        }
        let len = self.dirs.get(&key).map_or(0, |d| d.len);
        let mut off = 0;
        let mut bad = Vec::new();
        while off + 32 <= len {
            let e = self.entry(key, off)?;
            match e[0] {
                0 => break,
                FILE => {
                    let n = e[1] as u64 + 1;
                    if (3..=19).contains(&n) {
                        off += n * 32;
                        continue;
                    }
                }
                0xA0..=0xBF => off += e[1] as u64 * 32,
                0xC0..=0xFF => bad.push(off),
                _ => {}
            }
            off += 32;
        }
        if bad.is_empty() {
            return Ok(());
        }
        for o in bad {
            let mut e = self.entry(key, o)?;
            e[0] &= 0x7F;
            self.put(key, o, &e)?;
        }
        self.commit(0)?;
        self.dirs.remove(&key);
        Ok(())
    }

    fn sweep_step(&mut self, from: u32) -> Result<bool, Error> {
        let end = (from + 16 * STEP).min(self.count + 2);
        for c in from..end {
            if !self.used(c) {
                continue;
            }
            let ck = self.check.as_ref().ok_or(Error::Io)?;
            if !ck.s.seen.get(c) && !ck.s.fresh.get(c) {
                self.set_bit(c, false);
            }
        }
        self.commit(0)?;
        let ck = self.check.as_mut().ok_or(Error::Io)?;
        ck.phase = if end >= self.count + 2 { Phase::Finish } else { Phase::Sweep(end) };
        Ok(true)
    }

    fn finish(&mut self) -> Result<bool, Error> {
        let ck = self.check.take().ok_or(Error::Io)?;
        for &c in &ck.s.deferred {
            if (2..self.count + 2).contains(&c) {
                self.set_bit(c, false);
            }
        }
        self.commit(0)?;
        self.unclean = false;
        self.marked = true;
        self.sync_all()?;
        Ok(false)
    }
}

fn shown(path: &str) -> &str {
    if path.is_empty() { "/" } else { path }
}
