use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::map::Run;
use super::{Error, Ext4, crc32c, now_ns};

const JMAGIC: u32 = 0xC03B_3998;
const T_DESC: u32 = 1;
const T_COMMIT: u32 = 2;
const T_SB2: u32 = 4;
const T_REVOKE: u32 = 5;
const C_CHECKSUM: u32 = 0x1;
const I_REVOKE: u32 = 0x1;
const I_64BIT: u32 = 0x2;
const I_ASYNC: u32 = 0x4;
const I_CSUM2: u32 = 0x8;
const I_CSUM3: u32 = 0x10;
const I_FAST: u32 = 0x20;
const F_ESCAPE: u32 = 1;
const F_SAME: u32 = 2;
const F_LAST: u32 = 8;

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn be16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}

fn pbe32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_be_bytes());
}

fn pbe16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_be_bytes());
}

fn newer(a: u32, b: u32) -> bool {
    a.wrapping_sub(b) as i32 >= 0
}

struct Tag {
    target: u64,
    at: u64,
    flags: u32,
    csum: u32,
}

pub(super) struct Journal {
    runs: Vec<(u64, u64, u64)>,
    first: u64,
    end: u64,
    seq: u32,
    start: u32,
    sb: Vec<u8>,
    compat: u32,
    incompat: u32,
    seed: u32,
    v2: bool,
}

impl Journal {
    pub(super) fn open(fs: &mut Ext4, ino: u64) -> Result<Journal, String> {
        let n = fs.inode(ino).map_err(|e| format!("its journal inode cannot be read ({})", e.text()))?;
        let blocks = n.size() / fs.bsu;
        if blocks < 8 {
            return Err(String::from("its journal is too small"));
        }
        let mut runs = Vec::new();
        let mut l = 0;
        while l < blocks {
            match fs.lookup_blk(ino, &n, l).map_err(|e| format!("its journal cannot be mapped ({})", e.text()))? {
                Run::Data(p, c) => {
                    let c = c.min(blocks - l);
                    runs.push((l, p, c));
                    l += c;
                }
                _ => return Err(String::from("its journal has holes")),
            }
        }
        let mut sb = vec![0u8; fs.bs];
        fs.dev_read(runs[0].1, &mut sb).map_err(|e| format!("its journal cannot be read ({})", e.text()))?;
        let kind = be32(&sb, 4);
        if be32(&sb, 0) != JMAGIC || !(kind == 3 || kind == T_SB2) {
            return Err(String::from("its journal superblock is damaged"));
        }
        if be32(&sb, 0x0C) as usize != fs.bs {
            return Err(String::from("its journal block size does not match"));
        }
        let maxlen = be32(&sb, 0x10) as u64;
        let first = be32(&sb, 0x14) as u64;
        if maxlen > blocks || first == 0 || first + 4 >= maxlen {
            return Err(String::from("its journal superblock is damaged"));
        }
        let v2 = kind == T_SB2;
        let (compat, incompat) = if v2 { (be32(&sb, 0x24), be32(&sb, 0x28)) } else { (0, 0) };
        if incompat & !(I_REVOKE | I_64BIT | I_ASYNC | I_CSUM2 | I_CSUM3 | I_FAST) != 0 {
            return Err(String::from("its journal uses features Bramble does not know"));
        }
        let fc = if incompat & I_FAST != 0 {
            match be32(&sb, 0x54) {
                0 => 256,
                n => n as u64,
            }
        } else {
            0
        };
        if fc + first + 4 >= maxlen {
            return Err(String::from("its journal superblock is damaged"));
        }
        if v2 && be32(&sb, 0x20) != 0 {
            return Err(String::from("its journal recorded an error; check it with e2fsck"));
        }
        let seed = crc32c(!0, &sb[0x30..0x40]);
        Ok(Journal { runs, first, end: maxlen - fc, seq: be32(&sb, 0x18), start: be32(&sb, 0x1C), sb, compat, incompat, seed, v2 })
    }

    fn csum(&self) -> bool {
        self.incompat & (I_CSUM2 | I_CSUM3) != 0
    }

    fn v3(&self) -> bool {
        self.incompat & I_CSUM3 != 0
    }

    fn b64(&self) -> bool {
        self.incompat & I_64BIT != 0
    }

    pub(super) fn busy(&self) -> bool {
        self.start != 0
    }

    pub(super) fn can_write(&self) -> bool {
        self.v2 || self.end - self.first >= 16
    }

    fn tag_size(&self) -> usize {
        if self.v3() {
            16
        } else if self.b64() {
            12
        } else {
            8
        }
    }

    fn locate(&self, j: u64) -> Option<u64> {
        let i = self.runs.partition_point(|r| r.0 <= j).checked_sub(1)?;
        let (l, p, c) = self.runs[i];
        (j < l + c).then_some(p + (j - l))
    }

    fn next(&self, p: u64) -> u64 {
        if p + 1 >= self.end { self.first } else { p + 1 }
    }

    pub(super) fn capacity(&self, fs: &Ext4) -> usize {
        let space = fs.bs - 12 - if self.csum() { 4 } else { 0 };
        let per = 1 + (space - self.tag_size() - 16) / self.tag_size();
        let room = (self.end - self.first).saturating_sub(2) as usize;
        room * per / (per + 1)
    }

    pub(super) fn fits(&self, fs: &Ext4, n: usize) -> bool {
        n <= self.capacity(fs)
    }

    fn read(&self, fs: &Ext4, j: u64, buf: &mut [u8]) -> Result<(), String> {
        let p = self.locate(j).ok_or_else(|| String::from("a journal block is outside the journal"))?;
        fs.dev_read(p, buf).map_err(|e| format!("a journal block cannot be read ({})", e.text()))
    }

    fn tail_ok(&self, b: &[u8]) -> bool {
        if !self.csum() {
            return true;
        }
        let n = b.len();
        let mut z = b.to_vec();
        z[n - 4..].fill(0);
        be32(b, n - 4) == crc32c(self.seed, &z)
    }

    pub(super) fn replay(&mut self, fs: &Ext4) -> Result<(BTreeMap<u64, Vec<u8>>, u32), String> {
        let mut out = BTreeMap::new();
        if self.start == 0 {
            return Ok((out, self.seq));
        }
        if self.incompat & I_FAST != 0 {
            return Err(String::from("it uses fast commits"));
        }
        let start = self.start as u64;
        if start < self.first || start >= self.end {
            return Err(String::from("the journal start is outside the log"));
        }
        let bs = fs.bs;
        let ts = self.tag_size();
        let space = bs - if self.csum() { 4 } else { 0 };
        let mut seq = self.seq;
        let mut pos = start;
        let mut done: Vec<(u32, Vec<Tag>)> = Vec::new();
        let mut revoked: BTreeMap<u64, u32> = BTreeMap::new();
        let mut cur: Vec<Tag> = Vec::new();
        let mut cur_rev: Vec<u64> = Vec::new();
        let mut b = vec![0u8; bs];
        let mut steps = 0;
        let limit = self.end - self.first + 1;
        while steps < limit {
            self.read(fs, pos, &mut b)?;
            if be32(&b, 0) != JMAGIC || be32(&b, 8) != seq {
                break;
            }
            match be32(&b, 4) {
                T_DESC => {
                    if !self.tail_ok(&b) {
                        break;
                    }
                    let mut o = 12;
                    let mut at = self.next(pos);
                    steps += 1;
                    while o + ts <= space {
                        let lo = be32(&b, o) as u64;
                        let (flags, hi, csum) = if self.v3() {
                            (be32(&b, o + 4), be32(&b, o + 8) as u64, be32(&b, o + 12))
                        } else {
                            (be16(&b, o + 6) as u32, if self.b64() { be32(&b, o + 8) as u64 } else { 0 }, be16(&b, o + 4) as u32)
                        };
                        let hi = if self.b64() { hi } else { 0 };
                        cur.push(Tag { target: hi << 32 | lo, at, flags, csum });
                        at = self.next(at);
                        steps += 1;
                        o += ts;
                        if flags & F_SAME == 0 {
                            o += 16;
                        }
                        if flags & F_LAST != 0 {
                            break;
                        }
                    }
                    pos = at;
                    continue;
                }
                T_COMMIT => {
                    if self.csum() {
                        let mut z = b.clone();
                        z[0x10..0x14].fill(0);
                        if be32(&b, 0x10) != crc32c(self.seed, &z) {
                            break;
                        }
                    }
                    for r in cur_rev.drain(..) {
                        let e = revoked.entry(r).or_insert(seq);
                        if newer(seq, *e) {
                            *e = seq;
                        }
                    }
                    done.push((seq, core::mem::take(&mut cur)));
                    seq = seq.wrapping_add(1);
                }
                T_REVOKE => {
                    if !self.tail_ok(&b) {
                        break;
                    }
                    let count = (be32(&b, 12) as usize).min(space);
                    let w = if self.b64() { 8 } else { 4 };
                    let mut o = 16;
                    while o + w <= count {
                        let r = if w == 8 { (be32(&b, o) as u64) << 32 | be32(&b, o + 4) as u64 } else { be32(&b, o) as u64 };
                        cur_rev.push(r);
                        o += w;
                    }
                }
                _ => break,
            }
            pos = self.next(pos);
            steps += 1;
        }
        let mut data = vec![0u8; bs];
        let mut bad = 0;
        for (tseq, tags) in &done {
            for t in tags {
                if revoked.get(&t.target).is_some_and(|&r| newer(r, *tseq)) {
                    continue;
                }
                self.read(fs, t.at, &mut data)?;
                if self.csum() {
                    let s = crc32c(self.seed, &tseq.to_be_bytes());
                    let ok = |d: &[u8]| {
                        let c = crc32c(s, d);
                        if self.v3() { c == t.csum } else { c & 0xFFFF == t.csum }
                    };
                    let mut un = data.clone();
                    if t.flags & F_ESCAPE != 0 {
                        pbe32(&mut un, 0, JMAGIC);
                    }
                    if !ok(&data) && !ok(&un) {
                        bad += 1;
                        continue;
                    }
                }
                if t.flags & F_ESCAPE != 0 {
                    pbe32(&mut data, 0, JMAGIC);
                }
                if t.target < fs.total {
                    out.insert(t.target, data.clone());
                }
            }
        }
        if bad > 0 {
            super::say(format!("ext4: skipped {bad} journal blocks with wrong checksums"));
        }
        Ok((out, seq))
    }

    pub(super) fn reset(&mut self, fs: &Ext4, next: u32) -> Result<(), Error> {
        self.seq = next;
        self.start = 0;
        self.store(fs)
    }

    fn store(&mut self, fs: &Ext4) -> Result<(), Error> {
        pbe32(&mut self.sb, 0x18, self.seq);
        pbe32(&mut self.sb, 0x1C, self.start);
        if self.v2 {
            pbe32(&mut self.sb, 0x24, self.compat);
            pbe32(&mut self.sb, 0x28, self.incompat);
            if self.csum() {
                pbe32(&mut self.sb, 0xFC, 0);
                let c = crc32c(!0, &self.sb[..1024]);
                pbe32(&mut self.sb, 0xFC, c);
            }
        }
        let p = self.locate(0).ok_or(Error::Io)?;
        fs.dev_write(p, &self.sb)
    }

    pub(super) fn mark(&mut self, fs: &Ext4, live: bool) -> Result<(), Error> {
        if live {
            self.start = self.first as u32;
        } else {
            self.start = 0;
            self.seq = self.seq.wrapping_add(1);
        }
        self.store(fs)
    }

    pub(super) fn write(&mut self, fs: &Ext4, dirty: &[u64]) -> Result<(), Error> {
        if self.v2 {
            self.compat &= !C_CHECKSUM;
            self.incompat &= !I_ASYNC;
            if fs.total > u32::MAX as u64 {
                self.incompat |= I_64BIT;
            }
        }
        let bs = fs.bs;
        let ts = self.tag_size();
        let tid = self.seq;
        let csum = self.csum();
        let v3 = self.v3();
        let b64 = self.b64();
        let space = bs - if csum { 4 } else { 0 };
        let mut log: Vec<u8> = Vec::new();
        let mut i = 0;
        while i < dirty.len() {
            let mut desc = vec![0u8; bs];
            pbe32(&mut desc, 0, JMAGIC);
            pbe32(&mut desc, 4, T_DESC);
            pbe32(&mut desc, 8, tid);
            let mut o = 12;
            let mut last = 0;
            let mut datas: Vec<Vec<u8>> = Vec::new();
            while i < dirty.len() {
                let first = datas.is_empty();
                if o + ts + if first { 16 } else { 0 } > space {
                    break;
                }
                let b = dirty[i];
                let mut data = fs.cache.get(&b).map(|e| e.data.clone()).ok_or(Error::Io)?;
                let mut flags = if first { 0 } else { F_SAME };
                if be32(&data, 0) == JMAGIC {
                    data[..4].fill(0);
                    flags |= F_ESCAPE;
                }
                let c = if csum { crc32c(crc32c(self.seed, &tid.to_be_bytes()), &data) } else { 0 };
                pbe32(&mut desc, o, b as u32);
                if v3 {
                    pbe32(&mut desc, o + 4, flags);
                    pbe32(&mut desc, o + 8, (b >> 32) as u32);
                    pbe32(&mut desc, o + 12, c);
                } else {
                    pbe16(&mut desc, o + 4, c as u16);
                    pbe16(&mut desc, o + 6, flags as u16);
                    if b64 {
                        pbe32(&mut desc, o + 8, (b >> 32) as u32);
                    }
                }
                last = o;
                o += ts;
                if first {
                    desc[o..o + 16].copy_from_slice(&self.sb[0x30..0x40]);
                    o += 16;
                }
                datas.push(data);
                i += 1;
            }
            if datas.is_empty() {
                return Err(Error::Io);
            }
            if v3 {
                let f = be32(&desc, last + 4) | F_LAST;
                pbe32(&mut desc, last + 4, f);
            } else {
                let f = be16(&desc, last + 6) | F_LAST as u16;
                pbe16(&mut desc, last + 6, f);
            }
            if csum {
                let c = crc32c(self.seed, &desc);
                pbe32(&mut desc, bs - 4, c);
            }
            log.extend_from_slice(&desc);
            for d in datas {
                log.extend_from_slice(&d);
            }
        }
        let mut commit = vec![0u8; bs];
        pbe32(&mut commit, 0, JMAGIC);
        pbe32(&mut commit, 4, T_COMMIT);
        pbe32(&mut commit, 8, tid);
        let now = now_ns();
        commit[0x30..0x38].copy_from_slice(&(now / 1_000_000_000).to_be_bytes());
        pbe32(&mut commit, 0x38, (now % 1_000_000_000) as u32);
        if csum {
            let c = crc32c(self.seed, &commit);
            pbe32(&mut commit, 0x10, c);
        }
        log.extend_from_slice(&commit);
        let nb = (log.len() / bs) as u64;
        if self.first + nb > self.end {
            return Err(Error::Io);
        }
        let mut j = 0u64;
        while j < nb {
            let p = self.locate(self.first + j).ok_or(Error::Io)?;
            let mut k = 1;
            while j + k < nb && self.locate(self.first + j + k) == Some(p + k) && (k as usize) * bs < 1 << 20 {
                k += 1;
            }
            fs.dev_write(p, &log[j as usize * bs..(j + k) as usize * bs])?;
            j += k;
        }
        Ok(())
    }
}
