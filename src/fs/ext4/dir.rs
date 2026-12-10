use alloc::collections::BTreeSet;
use alloc::format;
use alloc::vec;
use alloc::vec::Vec;

use super::super::fat::{le16, le32};
use super::map::Run;
use super::{Error, Ext4, FL_INDEX, FL_INLINE, IN_FILETYPE, Inode, S_IFBLK, S_IFCHR, S_IFDIR, S_IFIFO, S_IFLNK, S_IFMT, S_IFREG, S_IFSOCK, crc32c, put16, put32};

const XATTR_MAGIC: u32 = 0xEA02_0000;

pub(super) fn ftype(mode: u32) -> u8 {
    match mode & S_IFMT {
        S_IFREG => 1,
        S_IFDIR => 2,
        S_IFCHR => 3,
        S_IFBLK => 4,
        S_IFIFO => 5,
        S_IFSOCK => 6,
        S_IFLNK => 7,
        _ => 0,
    }
}

fn rec_size(len: usize) -> usize {
    (8 + len + 3) & !3
}

pub(super) struct Ent {
    pub(super) off: usize,
    pub(super) rec: usize,
    pub(super) ino: u32,
    pub(super) nlen: usize,
    pub(super) ft: u8,
}

pub(super) fn parse(b: &[u8], len: usize, ft: bool) -> Option<Vec<Ent>> {
    let mut out = Vec::new();
    let mut off = 0;
    while off < len {
        if off + 8 > len {
            return None;
        }
        let ino = le32(b, off);
        let mut rec = le16(b, off + 4) as usize;
        if len == 65536 && (rec == 0 || rec == 65535) {
            rec = 65536;
        }
        let nlen = if ft { b[off + 6] as usize } else { le16(b, off + 6) as usize };
        let t = if ft { b[off + 7] } else { 0 };
        if rec < 8 || !rec.is_multiple_of(4) || off + rec > len || ino != 0 && (8 + nlen > rec || nlen == 0) {
            return None;
        }
        out.push(Ent { off, rec, ino, nlen, ft: t });
        off += rec;
    }
    Some(out)
}

pub(super) fn has_tail(b: &[u8], bs: usize) -> bool {
    le32(b, bs - 12) == 0 && le16(b, bs - 8) == 12 && b[bs - 6] == 0 && b[bs - 5] == 0xDE
}

fn put_ent(d: &mut [u8], off: usize, ino: u64, rec: usize, name: &[u8], ft: u8) {
    put32(d, off, ino as u32);
    put16(d, off + 4, if rec == 65536 { 0 } else { rec as u16 });
    d[off + 6] = name.len() as u8;
    d[off + 7] = ft;
    d[off + 8..off + 8 + name.len()].copy_from_slice(name);
    let pad = (off + rec_size(name.len())).min(off + rec);
    d[off + 8 + name.len()..pad].fill(0);
}

fn put_tail(d: &mut [u8], bs: usize, seed: u32) {
    put32(d, bs - 12, 0);
    put16(d, bs - 8, 12);
    d[bs - 6] = 0;
    d[bs - 5] = 0xDE;
    let c = crc32c(seed, &d[..bs - 12]);
    put32(d, bs - 4, c);
}

fn inline_xattr(n: &Inode) -> Option<Vec<u8>> {
    let raw = &n.raw;
    let start = 128 + n.extra();
    if start + 4 > raw.len() || le32(raw, start) != XATTR_MAGIC {
        return None;
    }
    let base = start + 4;
    let mut o = base;
    while o + 16 <= raw.len() {
        if le32(raw, o) == 0 {
            break;
        }
        let nlen = raw[o] as usize;
        let idx = raw[o + 1];
        let voff = le16(raw, o + 2) as usize;
        let vinum = le32(raw, o + 4);
        let vsize = le32(raw, o + 8) as usize;
        if o + 16 + nlen > raw.len() {
            break;
        }
        if idx == 7 && &raw[o + 16..o + 16 + nlen] == b"data" && vinum == 0 {
            return raw.get(base + voff..base + voff + vsize).map(<[u8]>::to_vec);
        }
        o += (16 + nlen + 3) & !3;
    }
    None
}

impl Ext4 {
    fn ft(&self) -> bool {
        self.incompat & IN_FILETYPE != 0
    }

    fn tail(&self) -> usize {
        if self.csum { 12 } else { 0 }
    }

    pub(super) fn inline_data(&mut self, _ino: u64, n: &Inode) -> Result<Vec<u8>, Error> {
        let mut v = n.iblock().to_vec();
        if let Some(x) = inline_xattr(n) {
            v.extend_from_slice(&x);
        }
        Ok(v)
    }

    fn inline_entries(&mut self, ino: u64, n: &Inode) -> Result<Vec<(Vec<u8>, u64, u8)>, Error> {
        let ft = self.ft();
        let mut out = vec![(b".".to_vec(), ino, 2), (b"..".to_vec(), le32(n.iblock(), 0) as u64, 2)];
        let mut areas = vec![n.iblock()[4..].to_vec()];
        if let Some(x) = inline_xattr(n)
            && !x.is_empty()
        {
            areas.push(x);
        }
        for a in areas {
            let ents = parse(&a, a.len(), ft).ok_or(Error::Io)?;
            for e in ents.iter().filter(|e| e.ino != 0) {
                out.push((a[e.off + 8..e.off + 8 + e.nlen].to_vec(), e.ino as u64, e.ft));
            }
        }
        Ok(out)
    }

    fn dir_block(&mut self, ino: u64, n: &Inode, lblk: u64) -> Result<Option<u64>, Error> {
        match self.lookup_blk(ino, n, lblk)? {
            Run::Data(p, _) => Ok(Some(p)),
            _ => Ok(None),
        }
    }

    fn dir_checked(&mut self, p: u64, seed: u32) -> Result<&[u8], Error> {
        let bs = self.bs;
        let csum = self.csum;
        match self.checked(p, |d| !csum || !has_tail(d, bs) || le32(d, bs - 4) == crc32c(seed, &d[..bs - 12])) {
            Ok(_) => {}
            Err(e) => {
                self.damage(format!("the checksum of folder block {p} is wrong"));
                return Err(e);
            }
        }
        self.get(p)
    }

    pub(super) fn entries(&mut self, ino: u64, n: &Inode) -> Result<Vec<(Vec<u8>, u64, u8)>, Error> {
        if n.flags() & FL_INLINE != 0 {
            return self.inline_entries(ino, n);
        }
        let ft = self.ft();
        let bs = self.bs;
        let seed = self.iseed(ino, n.generation());
        let mut out = Vec::new();
        for l in 0..n.size() / self.bsu {
            let Some(p) = self.dir_block(ino, n, l)? else { continue };
            let d = self.dir_checked(p, seed)?;
            let Some(ents) = parse(d, bs, ft) else {
                self.damage(format!("folder block {p} of inode {ino} is damaged"));
                continue;
            };
            for e in ents.iter().filter(|e| e.ino != 0) {
                out.push((d[e.off + 8..e.off + 8 + e.nlen].to_vec(), e.ino as u64, e.ft));
            }
        }
        Ok(out)
    }

    pub(super) fn find(&mut self, ino: u64, n: &Inode, name: &[u8]) -> Result<Option<(u64, u8)>, Error> {
        if n.flags() & FL_INLINE != 0 {
            return Ok(self.inline_entries(ino, n)?.into_iter().find(|e| e.0 == name).map(|e| (e.1, e.2)));
        }
        let ft = self.ft();
        let bs = self.bs;
        let seed = self.iseed(ino, n.generation());
        for l in 0..n.size() / self.bsu {
            let Some(p) = self.dir_block(ino, n, l)? else { continue };
            let d = self.dir_checked(p, seed)?;
            let Some(ents) = parse(d, bs, ft) else { continue };
            if let Some(e) = ents.iter().find(|e| e.ino != 0 && &d[e.off + 8..e.off + 8 + e.nlen] == name) {
                return Ok(Some((e.ino as u64, e.ft)));
            }
        }
        Ok(None)
    }

    pub(super) fn dir_empty(&mut self, ino: u64, n: &Inode) -> Result<bool, Error> {
        Ok(self.entries(ino, n)?.iter().all(|e| e.0 == b"." || e.0 == b".."))
    }

    pub(super) fn dir_init(&mut self, ino: u64, n: &mut Inode, parent: u64) -> Result<(), Error> {
        let bs = self.bs;
        let tail = self.tail();
        let goal = self.group_first((ino - 1) / self.ipg);
        let (p, _) = self.alloc(goal, 1)?;
        let ft = if self.ft() { 2 } else { 0 };
        let mut blk = vec![0u8; bs];
        put_ent(&mut blk, 0, ino, 12, b".", ft);
        put_ent(&mut blk, 12, parent, bs - 12 - tail, b"..", ft);
        if self.csum {
            put_tail(&mut blk, bs, self.iseed(ino, n.generation()));
        }
        self.fresh(p, blk);
        self.map_add(ino, n, 0, p, 1)?;
        n.set_size(self.bsu);
        Ok(())
    }

    pub(super) fn dir_add(&mut self, dir: u64, dn: &mut Inode, name: &[u8], ino: u64, ft: u8) -> Result<(), Error> {
        if dn.flags() & FL_INLINE != 0 {
            return Err(Error::Unsupported);
        }
        if name.is_empty() || name.len() > 255 {
            return Err(Error::InvalidName);
        }
        if dn.flags() & FL_INDEX != 0 {
            self.dx_drop(dir, dn)?;
        }
        let ftf = self.ft();
        let t = if ftf { ft } else { 0 };
        let bs = self.bs;
        let tail = self.tail();
        let csum = self.csum;
        let seed = self.iseed(dir, dn.generation());
        let need = rec_size(name.len());
        let blocks = dn.size() / self.bsu;
        let mut last = None;
        for l in 0..blocks {
            let Some(p) = self.dir_block(dir, dn, l)? else { continue };
            last = Some(p);
            let slot = {
                let d = self.dir_checked(p, seed)?;
                let tailed = csum && has_tail(d, bs);
                let Some(ents) = parse(d, bs, ftf) else { return Err(Error::Io) };
                ents.iter().filter(|e| !(tailed && e.off == bs - 12)).find_map(|e| {
                    if e.ino == 0 && e.rec >= need {
                        return Some((e.off, e.rec, 0));
                    }
                    let used = if e.ino == 0 { 0 } else { rec_size(e.nlen) };
                    (e.ino != 0 && e.rec >= used + need).then_some((e.off, e.rec, used))
                })
            };
            if let Some((off, rec, used)) = slot {
                self.put(p, |d| {
                    if used == 0 {
                        put_ent(d, off, ino, rec, name, t);
                    } else {
                        put16(d, off + 4, used as u16);
                        put_ent(d, off + used, ino, rec - used, name, t);
                    }
                    if csum && has_tail(d, bs) {
                        put_tail(d, bs, seed);
                    }
                })?;
                return Ok(());
            }
        }
        let goal = match last {
            Some(p) => p + 1,
            None => self.group_first((dir - 1) / self.ipg),
        };
        let (p, _) = self.alloc(goal, 1)?;
        let mut blk = vec![0u8; bs];
        put_ent(&mut blk, 0, ino, bs - tail, name, t);
        if csum {
            put_tail(&mut blk, bs, seed);
        }
        self.fresh(p, blk);
        self.map_add(dir, dn, blocks, p, 1)?;
        dn.set_size((blocks + 1) * self.bsu);
        Ok(())
    }

    pub(super) fn dir_del(&mut self, dir: u64, dn: &mut Inode, name: &[u8]) -> Result<(u64, u8), Error> {
        if dn.flags() & FL_INLINE != 0 {
            return Err(Error::Unsupported);
        }
        let ftf = self.ft();
        let bs = self.bs;
        let csum = self.csum;
        let seed = self.iseed(dir, dn.generation());
        for l in 0..dn.size() / self.bsu {
            let Some(p) = self.dir_block(dir, dn, l)? else { continue };
            let hit = {
                let d = self.dir_checked(p, seed)?;
                let Some(ents) = parse(d, bs, ftf) else { continue };
                ents.iter().position(|e| e.ino != 0 && &d[e.off + 8..e.off + 8 + e.nlen] == name).map(|i| {
                    let prev = (i > 0).then(|| (ents[i - 1].off, ents[i - 1].rec));
                    (ents[i].off, ents[i].rec, ents[i].ino as u64, ents[i].ft, prev)
                })
            };
            let Some((off, rec, ino, ft, prev)) = hit else { continue };
            self.put(p, |d| {
                match prev {
                    Some((po, pr)) => put16(d, po + 4, (pr + rec) as u16),
                    None => put32(d, off, 0),
                }
                if csum && has_tail(d, bs) {
                    put_tail(d, bs, seed);
                }
            })?;
            return Ok((ino, ft));
        }
        Err(Error::NotFound)
    }

    pub(super) fn dir_set(&mut self, dir: u64, dn: &mut Inode, name: &[u8], to: u64) -> Result<(), Error> {
        if dn.flags() & FL_INLINE != 0 {
            return Err(Error::Unsupported);
        }
        if dn.flags() & FL_INDEX != 0 {
            self.dx_drop(dir, dn)?;
        }
        let ftf = self.ft();
        let bs = self.bs;
        let csum = self.csum;
        let seed = self.iseed(dir, dn.generation());
        for l in 0..dn.size() / self.bsu {
            let Some(p) = self.dir_block(dir, dn, l)? else { continue };
            let hit = {
                let d = self.dir_checked(p, seed)?;
                let Some(ents) = parse(d, bs, ftf) else { continue };
                ents.iter().find(|e| e.ino != 0 && &d[e.off + 8..e.off + 8 + e.nlen] == name).map(|e| e.off)
            };
            let Some(off) = hit else { continue };
            self.put(p, |d| {
                put32(d, off, to as u32);
                if csum && has_tail(d, bs) {
                    put_tail(d, bs, seed);
                }
            })?;
            return Ok(());
        }
        Err(Error::NotFound)
    }

    fn dx_children(&mut self, b: &[u8], at: usize, out: &mut Vec<u64>) {
        if at + 8 > b.len() {
            return;
        }
        let count = le16(b, at + 2) as usize;
        let limit = le16(b, at) as usize;
        if count == 0 || count > limit || at + count * 8 > b.len() {
            return;
        }
        out.push(le32(b, at + 4) as u64 & 0x0FFF_FFFF);
        for i in 1..count {
            out.push(le32(b, at + i * 8 + 4) as u64 & 0x0FFF_FFFF);
        }
    }

    pub(super) fn dx_drop(&mut self, dir: u64, dn: &mut Inode) -> Result<(), Error> {
        let bs = self.bs;
        let tail = self.tail();
        let seed = self.iseed(dir, dn.generation());
        let blocks = dn.size() / self.bsu;
        let Some(p0) = self.dir_block(dir, dn, 0)? else { return Err(Error::Io) };
        let root = self.get(p0)?.to_vec();
        let parent = le32(&root, 12) as u64;
        let mut inner = BTreeSet::new();
        let levels = root[30] as usize;
        if levels > 0 {
            let mut frontier = Vec::new();
            self.dx_children(&root, 24 + root[29] as usize, &mut frontier);
            for _ in 0..levels.min(3) {
                let mut next = Vec::new();
                for l in frontier {
                    if l == 0 || l >= blocks || !inner.insert(l) {
                        continue;
                    }
                    if let Some(p) = self.dir_block(dir, dn, l)? {
                        let node = self.get(p)?.to_vec();
                        self.dx_children(&node, 8, &mut next);
                    }
                }
                frontier = next;
            }
        }
        let ft = if self.ft() { 2 } else { 0 };
        let mut blk = vec![0u8; bs];
        put_ent(&mut blk, 0, dir, 12, b".", ft);
        put_ent(&mut blk, 12, parent, bs - 12 - tail, b"..", ft);
        if self.csum {
            put_tail(&mut blk, bs, seed);
        }
        self.fresh(p0, blk);
        for l in 1..blocks {
            let Some(p) = self.dir_block(dir, dn, l)? else { continue };
            let fake = {
                let d = self.get(p)?;
                le32(d, 0) == 0 && le16(d, 4) as usize == bs % 65536
            };
            if inner.contains(&l) || fake {
                let mut blk = vec![0u8; bs];
                put_ent(&mut blk, 0, 0, bs - tail, b"", 0);
                if self.csum {
                    put_tail(&mut blk, bs, seed);
                }
                self.fresh(p, blk);
            }
        }
        dn.set_flags(dn.flags() & !FL_INDEX);
        Ok(())
    }
}
