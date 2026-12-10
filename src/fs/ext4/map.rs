use alloc::format;
use alloc::vec;
use alloc::vec::Vec;

use super::super::fat::{le16, le32};
use super::{Error, Ext4, FL_EXTENTS, Inode, crc32c, put16, put32};

const EXT_MAGIC: u16 = 0xF30A;
const INIT_MAX: u64 = 32768;
const UNINIT_MAX: u64 = 32767;
const MAX_DEPTH: u16 = 5;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Run {
    Hole(u64),
    Data(u64, u64),
    Zero(u64, u64),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Ext {
    pub(super) lblk: u64,
    pub(super) len: u64,
    pub(super) pblk: u64,
    pub(super) unwritten: bool,
}

pub(super) type Loaded = (Vec<Ext>, Vec<u64>, Vec<u64>);

pub(super) fn empty_root(ib: &mut [u8]) {
    ib.fill(0);
    put16(ib, 0, EXT_MAGIC);
    put16(ib, 4, 4);
}

pub(super) fn ind_limit(bsu: u64) -> u64 {
    let p = bsu / 4;
    12 + p + p * p + p * p * p
}

fn header(b: &[u8]) -> Option<(usize, usize, u16)> {
    if b.len() < 12 || le16(b, 0) != EXT_MAGIC {
        return None;
    }
    let (n, max, depth) = (le16(b, 2) as usize, le16(b, 4) as usize, le16(b, 6));
    if n > max || 12 + max * 12 > b.len() || depth > MAX_DEPTH {
        return None;
    }
    Some((n, max, depth))
}

fn leaf(b: &[u8], i: usize) -> Ext {
    let o = 12 + i * 12;
    let raw = le16(b, o + 4) as u64;
    let unwritten = raw > INIT_MAX;
    Ext { lblk: le32(b, o) as u64, len: if unwritten { raw - INIT_MAX } else { raw }, pblk: le32(b, o + 8) as u64 | (le16(b, o + 6) as u64) << 32, unwritten }
}

fn index(b: &[u8], i: usize) -> (u64, u64) {
    let o = 12 + i * 12;
    (le32(b, o) as u64, le32(b, o + 4) as u64 | (le16(b, o + 8) as u64) << 32)
}

fn put_header(b: &mut [u8], n: usize, max: usize, depth: u16) {
    put16(b, 0, EXT_MAGIC);
    put16(b, 2, n as u16);
    put16(b, 4, max as u16);
    put16(b, 6, depth);
    put32(b, 8, 0);
}

fn put_leaf(b: &mut [u8], i: usize, e: &Ext) {
    let o = 12 + i * 12;
    put32(b, o, e.lblk as u32);
    put16(b, o + 4, if e.unwritten { (e.len + INIT_MAX) as u16 } else { e.len as u16 });
    put16(b, o + 6, (e.pblk >> 32) as u16);
    put32(b, o + 8, e.pblk as u32);
}

fn put_index(b: &mut [u8], i: usize, lblk: u64, child: u64) {
    let o = 12 + i * 12;
    put32(b, o, lblk as u32);
    put32(b, o + 4, child as u32);
    put16(b, o + 8, (child >> 32) as u16);
    put16(b, o + 10, 0);
}

enum Step {
    Done(Run),
    Child(u64, u16),
}

fn walk(node: &[u8], lblk: u64, bound: &mut u64) -> Result<Step, Error> {
    let (n, _, depth) = header(node).ok_or(Error::Io)?;
    if depth == 0 {
        let at = (0..n).take_while(|&i| leaf(node, i).lblk <= lblk).count();
        if at == 0 {
            let next = if n > 0 { leaf(node, 0).lblk.min(*bound) } else { *bound };
            return Ok(Step::Done(Run::Hole(next.saturating_sub(lblk).max(1))));
        }
        let e = leaf(node, at - 1);
        if lblk < e.lblk + e.len {
            let off = lblk - e.lblk;
            let (p, c) = (e.pblk + off, e.len - off);
            return Ok(Step::Done(if e.unwritten { Run::Zero(p, c) } else { Run::Data(p, c) }));
        }
        let next = if at < n { leaf(node, at).lblk.min(*bound) } else { *bound };
        return Ok(Step::Done(Run::Hole(next.saturating_sub(lblk).max(1))));
    }
    if n == 0 {
        return Ok(Step::Done(Run::Hole(bound.saturating_sub(lblk).max(1))));
    }
    let at = (0..n).take_while(|&i| index(node, i).0 <= lblk).count();
    if at == 0 {
        let next = index(node, 0).0.min(*bound);
        return Ok(Step::Done(Run::Hole(next.saturating_sub(lblk).max(1))));
    }
    if at < n {
        *bound = (*bound).min(index(node, at).0);
    }
    Ok(Step::Child(index(node, at - 1).1, depth - 1))
}

fn merge(v: &mut Vec<Ext>) {
    v.sort_by_key(|e| e.lblk);
    let mut out: Vec<Ext> = Vec::with_capacity(v.len());
    for mut e in v.drain(..) {
        if e.len == 0 {
            continue;
        }
        if let Some(l) = out.last_mut() {
            let cap = if e.unwritten { UNINIT_MAX } else { INIT_MAX };
            if l.unwritten == e.unwritten && l.lblk + l.len == e.lblk && l.pblk + l.len == e.pblk && l.len < cap {
                let take = (cap - l.len).min(e.len);
                l.len += take;
                e.lblk += take;
                e.pblk += take;
                e.len -= take;
                if e.len == 0 {
                    continue;
                }
            }
        }
        out.push(e);
    }
    *v = out;
}

impl Ext4 {
    fn ext_node(&mut self, b: u64, seed: u32) -> Result<Vec<u8>, Error> {
        if b < self.first_data || b >= self.total {
            self.damage(format!("an extent points outside the volume ({b})"));
            return Err(Error::Io);
        }
        let csum = self.csum;
        let r = self.checked(b, |d| {
            let Some((_, max, _)) = header(d) else { return false };
            if !csum {
                return true;
            }
            let t = 12 + max * 12;
            t + 4 <= d.len() && le32(d, t) == crc32c(seed, &d[..t])
        });
        match r {
            Ok(d) => Ok(d.to_vec()),
            Err(e) => {
                self.damage(format!("extent block {b} is damaged"));
                Err(e)
            }
        }
    }

    pub(super) fn lookup_blk(&mut self, ino: u64, n: &Inode, lblk: u64) -> Result<Run, Error> {
        if n.flags() & FL_EXTENTS == 0 {
            return self.ind_lookup(n, lblk);
        }
        let seed = self.iseed(ino, n.generation());
        let mut bound = u64::MAX;
        let mut step = walk(n.iblock(), lblk, &mut bound)?;
        for _ in 0..=MAX_DEPTH {
            match step {
                Step::Done(r) => return Ok(r),
                Step::Child(b, depth) => {
                    let node = self.ext_node(b, seed)?;
                    if header(&node).is_none_or(|h| h.2 != depth) {
                        return Err(Error::Io);
                    }
                    step = walk(&node, lblk, &mut bound)?;
                }
            }
        }
        Err(Error::Io)
    }

    pub(super) fn ext_load(&mut self, ino: u64, n: &Inode) -> Result<Loaded, Error> {
        let seed = self.iseed(ino, n.generation());
        let root = n.iblock().to_vec();
        let (cnt, _, depth) = header(&root).ok_or(Error::Io)?;
        let mut out = Vec::new();
        let mut leaves = Vec::new();
        let mut idx = Vec::new();
        if depth == 0 {
            out.extend((0..cnt).map(|i| leaf(&root, i)));
        } else {
            let mut stack: Vec<(u64, u16)> = (0..cnt).rev().map(|i| (index(&root, i).1, depth - 1)).collect();
            let mut seen = 0u64;
            while let Some((b, d)) = stack.pop() {
                seen += 1;
                if seen > 1 << 22 {
                    return Err(Error::Io);
                }
                let node = self.ext_node(b, seed)?;
                let (c, _, nd) = header(&node).ok_or(Error::Io)?;
                if nd != d {
                    return Err(Error::Io);
                }
                if d == 0 {
                    leaves.push(b);
                    out.extend((0..c).map(|i| leaf(&node, i)));
                } else {
                    idx.push(b);
                    stack.extend((0..c).rev().map(|i| (index(&node, i).1, d - 1)));
                }
            }
        }
        for w in out.windows(2) {
            if w[0].lblk + w[0].len > w[1].lblk {
                self.damage(format!("inode {ino} has overlapping extents"));
                return Err(Error::Io);
            }
        }
        Ok((out, leaves, idx))
    }

    fn tree_block(&mut self, b: u64, mut blk: Vec<u8>, max: usize, seed: u32) {
        if self.csum {
            let t = 12 + max * 12;
            let c = crc32c(seed, &blk[..t]);
            put32(&mut blk, t, c);
        }
        if self.cache.get(&b).is_some_and(|e| e.data == blk) {
            return;
        }
        self.fresh(b, blk);
    }

    fn ext_store(&mut self, ino: u64, n: &mut Inode, mut ext: Vec<Ext>, leaves: Vec<u64>, idx: Vec<u64>) -> Result<(), Error> {
        merge(&mut ext);
        let seed = self.iseed(ino, n.generation());
        let per = (self.bs - 12) / 12;
        let mut lp: Vec<u64> = leaves.into_iter().rev().collect();
        let mut ip: Vec<u64> = idx.into_iter().rev().collect();
        let goal = match ext.first() {
            Some(e) => e.pblk,
            None => self.group_first((ino - 1) / self.ipg),
        };
        let mut root = vec![0u8; 60];
        if ext.len() <= 4 {
            put_header(&mut root, ext.len(), 4, 0);
            for (i, e) in ext.iter().enumerate() {
                put_leaf(&mut root, i, e);
            }
        } else {
            let mut level: Vec<(u64, u64)> = Vec::new();
            for chunk in ext.chunks(per) {
                let b = match lp.pop().or_else(|| ip.pop()) {
                    Some(b) => b,
                    None => {
                        let b = self.alloc_meta(goal)?;
                        self.add_blocks(n, 1);
                        b
                    }
                };
                let mut blk = vec![0u8; self.bs];
                put_header(&mut blk, chunk.len(), per, 0);
                for (i, e) in chunk.iter().enumerate() {
                    put_leaf(&mut blk, i, e);
                }
                self.tree_block(b, blk, per, seed);
                level.push((chunk[0].lblk, b));
            }
            let mut depth = 1u16;
            while level.len() > 4 {
                let mut next = Vec::new();
                for chunk in level.chunks(per) {
                    let b = match ip.pop().or_else(|| lp.pop()) {
                        Some(b) => b,
                        None => {
                            let b = self.alloc_meta(goal)?;
                            self.add_blocks(n, 1);
                            b
                        }
                    };
                    let mut blk = vec![0u8; self.bs];
                    put_header(&mut blk, chunk.len(), per, depth);
                    for (i, &(l, c)) in chunk.iter().enumerate() {
                        put_index(&mut blk, i, l, c);
                    }
                    self.tree_block(b, blk, per, seed);
                    next.push((chunk[0].0, b));
                }
                level = next;
                depth += 1;
            }
            put_header(&mut root, level.len(), 4, depth);
            for (i, &(l, c)) in level.iter().enumerate() {
                put_index(&mut root, i, l, c);
            }
        }
        n.iblock_mut().copy_from_slice(&root);
        for b in lp.into_iter().chain(ip) {
            self.free(b, 1);
            self.add_blocks(n, -1);
        }
        Ok(())
    }

    pub(super) fn map_add(&mut self, ino: u64, n: &mut Inode, lblk: u64, pblk: u64, len: u64) -> Result<(), Error> {
        if n.flags() & FL_EXTENTS != 0 {
            let (mut ext, leaves, idx) = self.ext_load(ino, n)?;
            let mut at = 0;
            while at < len {
                let k = (len - at).min(INIT_MAX);
                ext.push(Ext { lblk: lblk + at, len: k, pblk: pblk + at, unwritten: false });
                at += k;
            }
            self.add_blocks(n, len as i64);
            self.ext_store(ino, n, ext, leaves, idx)
        } else {
            for k in 0..len {
                self.ind_set(n, lblk + k, pblk + k)?;
            }
            self.add_blocks(n, len as i64);
            Ok(())
        }
    }

    pub(super) fn map_written(&mut self, ino: u64, n: &mut Inode, lblk: u64, len: u64) -> Result<(), Error> {
        if n.flags() & FL_EXTENTS == 0 {
            return Ok(());
        }
        let (ext, leaves, idx) = self.ext_load(ino, n)?;
        let end = lblk + len;
        let mut out = Vec::with_capacity(ext.len() + 2);
        for e in ext {
            if !e.unwritten || e.lblk + e.len <= lblk || e.lblk >= end {
                out.push(e);
                continue;
            }
            let a = e.lblk.max(lblk);
            let z = (e.lblk + e.len).min(end);
            if e.lblk < a {
                out.push(Ext { lblk: e.lblk, len: a - e.lblk, pblk: e.pblk, unwritten: true });
            }
            out.push(Ext { lblk: a, len: z - a, pblk: e.pblk + (a - e.lblk), unwritten: false });
            if z < e.lblk + e.len {
                out.push(Ext { lblk: z, len: e.lblk + e.len - z, pblk: e.pblk + (z - e.lblk), unwritten: true });
            }
        }
        self.ext_store(ino, n, out, leaves, idx)
    }

    pub(super) fn map_cut(&mut self, ino: u64, n: &mut Inode, from: u64) -> Result<(), Error> {
        if n.flags() & FL_EXTENTS == 0 {
            return self.ind_cut(n, from);
        }
        let (ext, leaves, idx) = self.ext_load(ino, n)?;
        if ext.last().is_none_or(|e| e.lblk + e.len <= from) && (from > 0 || leaves.is_empty() && idx.is_empty()) {
            return Ok(());
        }
        let mut keep = Vec::with_capacity(ext.len());
        let mut freed = 0;
        for e in ext {
            if e.lblk >= from {
                self.free(e.pblk, e.len);
                freed += e.len;
            } else if e.lblk + e.len > from {
                let k = from - e.lblk;
                self.free(e.pblk + k, e.len - k);
                freed += e.len - k;
                keep.push(Ext { len: k, ..e });
            } else {
                keep.push(e);
            }
        }
        self.add_blocks(n, -(freed as i64));
        self.ext_store(ino, n, keep, leaves, idx)
    }

    fn ind_path(&self, lblk: u64) -> Option<(usize, Vec<usize>)> {
        let p = self.bsu / 4;
        if lblk < 12 {
            return Some((lblk as usize, Vec::new()));
        }
        let l = lblk - 12;
        if l < p {
            return Some((12, vec![l as usize]));
        }
        let l = l - p;
        if l < p * p {
            return Some((13, vec![(l / p) as usize, (l % p) as usize]));
        }
        let l = l - p * p;
        if l < p * p * p {
            return Some((14, vec![(l / (p * p)) as usize, (l / p % p) as usize, (l % p) as usize]));
        }
        None
    }

    fn ind_lookup(&mut self, n: &Inode, lblk: u64) -> Result<Run, Error> {
        let Some((slot, path)) = self.ind_path(lblk) else { return Ok(Run::Hole(1)) };
        let p = (self.bsu / 4) as usize;
        let ib = n.iblock();
        let mut ptr = le32(ib, slot * 4) as u64;
        if path.is_empty() {
            if ptr == 0 {
                return Ok(Run::Hole(1));
            }
            let mut c = 1;
            while slot + c < 12 && le32(ib, (slot + c) * 4) as u64 == ptr + c as u64 {
                c += 1;
            }
            return Ok(Run::Data(ptr, c as u64));
        }
        let (first, total) = (self.first_data, self.total);
        for (i, &o) in path.iter().enumerate() {
            if ptr == 0 {
                return Ok(Run::Hole(1));
            }
            if ptr < first || ptr >= total {
                return Err(Error::Io);
            }
            let blk = self.get(ptr)?;
            let next = le32(blk, o * 4) as u64;
            if i + 1 == path.len() {
                let mut c = 1;
                if next == 0 {
                    while o + c < p && le32(blk, (o + c) * 4) == 0 {
                        c += 1;
                    }
                    return Ok(Run::Hole(c as u64));
                }
                while o + c < p && le32(blk, (o + c) * 4) as u64 == next + c as u64 {
                    c += 1;
                }
                return Ok(Run::Data(next, c as u64));
            }
            ptr = next;
        }
        Err(Error::Io)
    }

    fn ind_new(&mut self, n: &mut Inode, goal: u64) -> Result<u64, Error> {
        let b = self.alloc_meta(goal)?;
        self.fresh(b, vec![0u8; self.bs]);
        self.add_blocks(n, 1);
        Ok(b)
    }

    fn ind_set(&mut self, n: &mut Inode, lblk: u64, pblk: u64) -> Result<(), Error> {
        let (slot, path) = self.ind_path(lblk).ok_or(Error::TooBig)?;
        if path.is_empty() {
            put32(n.iblock_mut(), slot * 4, pblk as u32);
            return Ok(());
        }
        let mut ptr = le32(n.iblock(), slot * 4) as u64;
        if ptr == 0 {
            ptr = self.ind_new(n, pblk)?;
            put32(n.iblock_mut(), slot * 4, ptr as u32);
        }
        for (i, &o) in path.iter().enumerate() {
            if ptr < self.first_data || ptr >= self.total {
                return Err(Error::Io);
            }
            if i + 1 == path.len() {
                self.put(ptr, |b| put32(b, o * 4, pblk as u32))?;
                return Ok(());
            }
            let next = le32(self.get(ptr)?, o * 4) as u64;
            ptr = if next == 0 {
                let nb = self.ind_new(n, pblk)?;
                self.put(ptr, |b| put32(b, o * 4, nb as u32))?;
                nb
            } else {
                next
            };
        }
        Ok(())
    }

    fn ind_cut(&mut self, n: &mut Inode, from: u64) -> Result<(), Error> {
        let p = self.bsu / 4;
        let mut freed = 0u64;
        for s in 0..12usize {
            let b = le32(n.iblock(), s * 4) as u64;
            if s as u64 >= from && b != 0 {
                self.free(b, 1);
                freed += 1;
                put32(n.iblock_mut(), s * 4, 0);
            }
        }
        let mut base = 12u64;
        for (slot, level) in [(12usize, 1u32), (13, 2), (14, 3)] {
            let span = p.pow(level);
            let b = le32(n.iblock(), slot * 4) as u64;
            if b != 0 && from < base + span && self.ind_cut_sub(b, level, base, from, &mut freed)? {
                self.free(b, 1);
                freed += 1;
                put32(n.iblock_mut(), slot * 4, 0);
            }
            base += span;
        }
        self.add_blocks(n, -(freed as i64));
        Ok(())
    }

    fn ind_cut_sub(&mut self, b: u64, level: u32, base: u64, from: u64, freed: &mut u64) -> Result<bool, Error> {
        if b < self.first_data || b >= self.total {
            return Err(Error::Io);
        }
        let p = self.bsu / 4;
        let span = p.pow(level - 1);
        let ptrs: Vec<u64> = {
            let d = self.get(b)?;
            (0..p as usize).map(|i| le32(d, i * 4) as u64).collect()
        };
        let mut empty = true;
        let mut zero = Vec::new();
        for (i, &c) in ptrs.iter().enumerate() {
            if c == 0 {
                continue;
            }
            let cb = base + i as u64 * span;
            if cb + span <= from {
                empty = false;
                continue;
            }
            if level == 1 || self.ind_cut_sub(c, level - 1, cb, from, freed)? {
                self.free(c, 1);
                *freed += 1;
                zero.push(i);
            } else {
                empty = false;
            }
        }
        if !zero.is_empty() && !empty {
            self.put(b, |d| {
                for &i in &zero {
                    put32(d, i * 4, 0);
                }
            })?;
        }
        Ok(empty)
    }

    pub(super) fn ind_all(&mut self, n: &Inode, data: &mut Vec<u64>, meta: &mut Vec<u64>) -> Result<(), Error> {
        for s in 0..12 {
            let b = le32(n.iblock(), s * 4) as u64;
            if b != 0 {
                data.push(b);
            }
        }
        for (slot, level) in [(12usize, 1u32), (13, 2), (14, 3)] {
            let b = le32(n.iblock(), slot * 4) as u64;
            if b != 0 {
                self.ind_walk(b, level, data, meta, 0)?;
            }
        }
        Ok(())
    }

    fn ind_walk(&mut self, b: u64, level: u32, data: &mut Vec<u64>, meta: &mut Vec<u64>, depth: u32) -> Result<(), Error> {
        if b < self.first_data || b >= self.total || depth > 3 {
            return Err(Error::Io);
        }
        meta.push(b);
        let p = (self.bsu / 4) as usize;
        let ptrs: Vec<u64> = {
            let d = self.get(b)?;
            (0..p).map(|i| le32(d, i * 4) as u64).filter(|&x| x != 0).collect()
        };
        for c in ptrs {
            if level == 1 {
                data.push(c);
            } else {
                self.ind_walk(c, level - 1, data, meta, depth + 1)?;
            }
        }
        Ok(())
    }
}
