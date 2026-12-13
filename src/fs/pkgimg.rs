use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::Range;

use super::{Error, FileSystem, Ino, Map, Meta, Posix, S_IFDIR, S_IFMT, S_IFREG};
use crate::block;

pub const KIND: &str = "pkg";
const ROOT: Ino = 1;
const TOP: &str = "usr/";
const SCRATCH: usize = 16 << 10;
const CHUNK: usize = 1 << 20;

#[derive(Clone)]
pub struct Span {
    h: block::Handle,
    runs: Vec<(u64, u64, u64)>,
    bs: u64,
    base: u64,
    len: u64,
}

impl Span {
    pub fn new(h: block::Handle, extents: &[(u64, u64)], base: u64, len: u64) -> Result<Span, Error> {
        let bs = h.info.block_size as u64;
        if bs == 0 || bs > SCRATCH as u64 / 2 {
            return Err(Error::Unsupported);
        }
        let mut runs = Vec::new();
        let mut at = 0u64;
        for &(lba, count) in extents {
            if count == 0 {
                continue;
            }
            if lba.checked_add(count).is_none_or(|e| e > h.info.blocks) {
                return Err(Error::Io);
            }
            runs.push((at, lba, count));
            at += count;
        }
        if base.checked_add(len).is_none_or(|e| e > at * bs) {
            return Err(Error::Io);
        }
        Ok(Span { h, runs, bs, base, len })
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn part(&self, at: u64, len: u64) -> Option<Span> {
        let end = at.checked_add(len).filter(|&e| e <= self.len)?;
        let mut s = self.clone();
        s.base += at;
        s.len = end - at;
        Some(s)
    }

    pub fn device(&self) -> &block::Info {
        &self.h.info
    }

    fn map(&self, at: u64, len: u64) -> Option<(Vec<(u64, u64)>, usize)> {
        let end = at.checked_add(len).filter(|&e| e <= self.len)?;
        let (from, to) = ((self.base + at) / self.bs, (self.base + end).div_ceil(self.bs));
        let mut runs: Vec<(u64, u64)> = Vec::new();
        let mut b = from;
        while b < to {
            let (lba, left) = self.piece(b).ok()?;
            let n = left.min(to - b);
            match runs.last_mut() {
                Some(last) if last.0 + last.1 == lba => last.1 += n,
                _ => runs.push((lba, n)),
            }
            b += n;
        }
        Some((runs, ((self.base + at) % self.bs) as usize))
    }

    fn piece(&self, block: u64) -> Result<(u64, u64), Error> {
        let i = self.runs.partition_point(|r| r.0 <= block).checked_sub(1).ok_or(Error::Io)?;
        let (first, lba, n) = self.runs[i];
        if block >= first + n {
            return Err(Error::Io);
        }
        Ok((lba + (block - first), first + n - block))
    }

    pub fn read(&self, at: u64, out: &mut [u8], scratch: &mut Vec<u8>) -> Result<(), Error> {
        let end = at.checked_add(out.len() as u64).filter(|&e| e <= self.len).ok_or(Error::Io)?;
        let bs = self.bs;
        let mut pos = at;
        while pos < end {
            let abs = self.base + pos;
            let (lba, left) = self.piece(abs / bs)?;
            let skip = abs % bs;
            let done = (pos - at) as usize;
            let want = end - pos;
            if skip == 0 && want >= bs {
                let n = (want / bs).min(left).min(CHUNK as u64 / bs) * bs;
                self.h.read(lba, &mut out[done..done + n as usize]).map_err(super::fat::io)?;
                pos += n;
                continue;
            }
            if scratch.len() < SCRATCH {
                scratch.try_reserve_exact(SCRATCH - scratch.len()).map_err(|_| Error::NoSpace)?;
                scratch.resize(SCRATCH, 0);
            }
            let span = (skip + want).next_multiple_of(bs).min(left * bs).min(SCRATCH as u64);
            self.h.read(lba, &mut scratch[..span as usize]).map_err(super::fat::io)?;
            let n = (span - skip).min(want);
            out[done..done + n as usize].copy_from_slice(&scratch[skip as usize..(skip + n) as usize]);
            pos += n;
        }
        Ok(())
    }
}

struct Node {
    name: String,
    mode: u32,
    size: u64,
    data: u64,
    kids: Vec<Ino>,
}

pub struct Image {
    span: Span,
    nodes: Vec<Node>,
    scratch: Vec<u8>,
    label: String,
    mtime: u64,
    files: usize,
}

impl Image {
    pub fn new(span: Span, entries: &[(&str, u16, Range<usize>)], mtime: u64, label: &str) -> Result<Image, Error> {
        let mut img = Image { span, nodes: Vec::new(), scratch: Vec::new(), label: String::from(label), mtime, files: 0 };
        img.nodes.push(Node { name: String::new(), mode: S_IFDIR | 0o755, size: 0, data: 0, kids: Vec::new() });
        let mut dirs = BTreeMap::new();
        for (path, mode, data) in entries {
            let Some(rest) = path.strip_prefix(TOP) else { return Err(Error::InvalidName) };
            if data.end as u64 > img.span.len() {
                return Err(Error::Io);
            }
            img.add(&mut dirs, rest, S_IFREG | *mode as u32, data)?;
        }
        drop(dirs);
        for i in 0..img.nodes.len() {
            let mut kids = core::mem::take(&mut img.nodes[i].kids);
            kids.sort_unstable_by(|&a, &b| img.nodes[a as usize - 1].name.cmp(&img.nodes[b as usize - 1].name));
            img.nodes[i].kids = kids;
        }
        Ok(img)
    }

    pub fn files(&self) -> usize {
        self.files
    }

    fn add(&mut self, dirs: &mut BTreeMap<(Ino, String), Ino>, path: &str, mode: u32, data: &Range<usize>) -> Result<(), Error> {
        let parts: Vec<&str> = path.split('/').collect();
        let mut at = ROOT;
        for (i, part) in parts.iter().enumerate() {
            let last = i + 1 == parts.len();
            let key = (at, String::from(*part));
            match dirs.get(&key).copied() {
                Some(k) if !last && self.nodes[k as usize - 1].mode & S_IFMT == S_IFDIR => at = k,
                Some(_) => return Err(Error::Exists),
                None => {
                    let node = if last {
                        self.files += 1;
                        Node { name: String::from(*part), mode, size: data.len() as u64, data: data.start as u64, kids: Vec::new() }
                    } else {
                        Node { name: String::from(*part), mode: S_IFDIR | 0o755, size: 0, data: 0, kids: Vec::new() }
                    };
                    self.nodes.push(node);
                    let ino = self.nodes.len() as Ino;
                    self.nodes[at as usize - 1].kids.push(ino);
                    dirs.insert(key, ino);
                    at = ino;
                }
            }
        }
        Ok(())
    }

    fn node(&self, ino: Ino) -> Result<&Node, Error> {
        ino.checked_sub(1).and_then(|i| self.nodes.get(i as usize)).ok_or(Error::NotFound)
    }
}

impl FileSystem for Image {
    fn kind(&self) -> &'static str {
        KIND
    }

    fn label(&self) -> String {
        self.label.clone()
    }

    fn root(&self) -> Ino {
        ROOT
    }

    fn read_only(&self) -> bool {
        true
    }

    fn meta(&mut self, ino: Ino) -> Result<Meta, Error> {
        let n = self.node(ino)?;
        let dir = n.mode & S_IFMT == S_IFDIR;
        let posix = Posix { mode: n.mode, uid: 0, gid: 0, nlink: if dir { 2 } else { 1 }, ino, mtime_ns: self.mtime * 1_000_000_000, ..Posix::default() };
        Ok(Meta { dir, size: n.size, mtime: self.mtime, read_only: true, posix: Some(posix) })
    }

    fn list(&mut self, dir: Ino) -> Result<Vec<(String, Ino)>, Error> {
        let n = self.node(dir)?;
        if n.mode & S_IFMT != S_IFDIR {
            return Err(Error::NotDirectory);
        }
        Ok(n.kids.iter().filter_map(|&k| self.node(k).ok().map(|c| (c.name.clone(), k))).collect())
    }

    fn lookup(&mut self, dir: Ino, name: &str) -> Result<Ino, Error> {
        let n = self.node(dir)?;
        if n.mode & S_IFMT != S_IFDIR {
            return Err(Error::NotDirectory);
        }
        n.kids.binary_search_by(|&k| self.nodes[k as usize - 1].name.as_str().cmp(name)).map(|i| n.kids[i]).map_err(|_| Error::NotFound)
    }

    fn read(&mut self, ino: Ino, offset: u64, buf: &mut [u8]) -> Result<usize, Error> {
        let n = self.node(ino)?;
        if n.mode & S_IFMT == S_IFDIR {
            return Err(Error::IsDirectory);
        }
        if offset >= n.size {
            return Ok(0);
        }
        let len = buf.len().min((n.size - offset) as usize);
        let at = n.data + offset;
        self.span.read(at, &mut buf[..len], &mut self.scratch)?;
        Ok(len)
    }

    fn block_map(&mut self, ino: Ino, offset: u64, len: usize) -> Option<Map> {
        let n = self.node(ino).ok()?;
        if n.mode & S_IFMT == S_IFDIR || offset >= n.size {
            return None;
        }
        let len = (len as u64).min(n.size - offset);
        let (runs, skip) = self.span.map(n.data + offset, len)?;
        Some(Map { dev: self.span.h.clone(), runs, skip, len: len as usize })
    }

    fn write(&mut self, _: Ino, _: u64, _: &[u8]) -> Result<usize, Error> {
        Err(Error::ReadOnly)
    }

    fn truncate(&mut self, _: Ino, _: u64) -> Result<(), Error> {
        Err(Error::ReadOnly)
    }

    fn create(&mut self, _: Ino, _: &str, _: bool) -> Result<Ino, Error> {
        Err(Error::ReadOnly)
    }

    fn remove(&mut self, _: Ino, _: &str) -> Result<(), Error> {
        Err(Error::ReadOnly)
    }

    fn rename(&mut self, _: Ino, _: &str, _: Ino, _: &str) -> Result<(), Error> {
        Err(Error::ReadOnly)
    }

    fn set_mtime(&mut self, _: Ino, _: u64) -> Result<(), Error> {
        Err(Error::ReadOnly)
    }

    fn usage(&mut self) -> Result<(u64, u64), Error> {
        Ok((self.span.len(), 0))
    }

    fn sync(&mut self) -> Result<(), Error> {
        Ok(())
    }
}
