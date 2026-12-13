use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::bfs::{BS, Dev};
use super::{Error, FileSystem, Ino, Meta, Posix, S_IFDIR, S_IFLNK, S_IFMT, S_IFREG};

const HEADER: usize = 110;
const ROOT: Ino = 1;
const NAME_MAX: u64 = 4096;
const NODES_MAX: usize = 200_000;
const CHUNK: usize = 256 << 10;

struct Node {
    name: String,
    mode: u32,
    size: u64,
    data: u64,
    kids: Vec<Ino>,
}

pub struct Cpio {
    dev: Dev,
    bytes: u64,
    nodes: Vec<Node>,
    block: Option<(u64, Vec<u8>)>,
    label: String,
}

fn hex(field: &[u8]) -> Option<u64> {
    let mut v = 0u64;
    for &c in field {
        v = v << 4 | (c as char).to_digit(16)? as u64;
    }
    Some(v)
}

impl Cpio {
    fn read_at(&mut self, at: u64, out: &mut [u8]) -> Result<(), Error> {
        let end = at.checked_add(out.len() as u64).filter(|&e| e <= self.bytes).ok_or(Error::Io)?;
        let bs = BS as u64;
        let mut pos = at;
        while pos < end {
            let block = pos / bs;
            let skip = (pos % bs) as usize;
            let want = (end - pos) as usize;
            let done = (pos - at) as usize;
            if skip == 0 && want >= BS {
                let n = (want / BS).min(CHUNK / BS) * BS;
                self.dev.read_blocks(block, &mut out[done..done + n])?;
                pos += n as u64;
                continue;
            }
            if self.block.as_ref().is_none_or(|(b, _)| *b != block) {
                let mut buf = vec![0u8; BS];
                self.dev.read_blocks(block, &mut buf)?;
                self.block = Some((block, buf));
            }
            let data = &self.block.as_ref().unwrap().1;
            let n = (BS - skip).min(want);
            out[done..done + n].copy_from_slice(&data[skip..skip + n]);
            pos += n as u64;
        }
        Ok(())
    }

    pub fn place(&self, ino: Ino) -> Option<(u64, u64)> {
        self.node(ino).ok().filter(|n| n.mode & S_IFMT == S_IFREG).map(|n| (n.data, n.size))
    }

    fn node(&self, ino: Ino) -> Result<&Node, Error> {
        ino.checked_sub(1).and_then(|i| self.nodes.get(i as usize)).ok_or(Error::NotFound)
    }

    fn find(&self, dir: Ino, name: &str) -> Option<Ino> {
        self.node(dir).ok()?.kids.iter().copied().find(|&k| self.node(k).is_ok_and(|n| n.name == name))
    }

    fn add(&mut self, path: &str, mode: u32, size: u64, data: u64) -> Result<(), Error> {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
        if parts.is_empty() || parts.contains(&"..") || self.nodes.len() >= NODES_MAX {
            return Ok(());
        }
        let mut at = ROOT;
        for (i, part) in parts.iter().enumerate() {
            let last = i + 1 == parts.len();
            match self.find(at, part) {
                Some(found) if !last => {
                    if self.node(found)?.mode & S_IFMT != S_IFDIR {
                        return Ok(());
                    }
                    at = found;
                }
                Some(found) => {
                    let n = &mut self.nodes[found as usize - 1];
                    if n.mode & S_IFMT == S_IFDIR && mode & S_IFMT == S_IFDIR {
                        n.mode = mode;
                    }
                    return Ok(());
                }
                None => {
                    let (m, s, d) = if last { (mode, size, data) } else { (S_IFDIR | 0o555, 0, 0) };
                    self.nodes.push(Node { name: String::from(*part), mode: m, size: s, data: d, kids: Vec::new() });
                    let ino = self.nodes.len() as Ino;
                    self.nodes[at as usize - 1].kids.push(ino);
                    at = ino;
                }
            }
        }
        Ok(())
    }
}

pub fn mount(dev: Dev, bytes: u64, label: &str) -> Result<Cpio, Error> {
    let bytes = bytes.min(dev.blocks * BS as u64);
    let mut fs = Cpio { dev, bytes, nodes: vec![Node { name: String::new(), mode: S_IFDIR | 0o555, size: 0, data: 0, kids: Vec::new() }], block: None, label: String::from(label) };
    let mut p = 0u64;
    let mut head = [0u8; HEADER];
    loop {
        if p + HEADER as u64 > bytes {
            return Err(Error::Io);
        }
        fs.read_at(p, &mut head)?;
        if &head[..6] != b"070701" && &head[..6] != b"070702" {
            return Err(Error::Io);
        }
        let field = |i: usize| hex(&head[6 + 8 * i..14 + 8 * i]).ok_or(Error::Io);
        let (mode, size, namesize) = (field(1)? as u32, field(6)?, field(11)?);
        if namesize == 0 || namesize > NAME_MAX {
            return Err(Error::Io);
        }
        let data = (p + HEADER as u64 + namesize).next_multiple_of(4);
        let next = data.checked_add(size).ok_or(Error::Io)?.next_multiple_of(4);
        if data + size > bytes {
            return Err(Error::Io);
        }
        let mut name = vec![0u8; namesize as usize - 1];
        fs.read_at(p + HEADER as u64, &mut name)?;
        let name = String::from_utf8(name).map_err(|_| Error::Io)?;
        if name == "TRAILER!!!" {
            break;
        }
        let mode = match mode & S_IFMT {
            S_IFDIR => S_IFDIR | 0o555,
            S_IFREG => S_IFREG | if mode & 0o111 != 0 { 0o555 } else { 0o444 },
            S_IFLNK if size <= NAME_MAX => S_IFLNK | 0o777,
            _ => 0,
        };
        if mode != 0 {
            fs.add(&name, mode, size, data)?;
        }
        p = next;
    }
    fs.block = None;
    Ok(fs)
}

impl FileSystem for Cpio {
    fn kind(&self) -> &'static str {
        "cpio"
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
        let posix = Posix { mode: n.mode, uid: 0, gid: 0, nlink: if dir { 2 } else { 1 }, ino, ..Posix::default() };
        Ok(Meta { dir, size: if dir { 0 } else { n.size }, mtime: 0, read_only: true, posix: Some(posix) })
    }

    fn list(&mut self, dir: Ino) -> Result<Vec<(String, Ino)>, Error> {
        let n = self.node(dir)?;
        if n.mode & S_IFMT != S_IFDIR {
            return Err(Error::NotDirectory);
        }
        Ok(n.kids.iter().filter_map(|&k| self.node(k).ok().map(|c| (c.name.clone(), k))).collect())
    }

    fn lookup(&mut self, dir: Ino, name: &str) -> Result<Ino, Error> {
        if self.node(dir)?.mode & S_IFMT != S_IFDIR {
            return Err(Error::NotDirectory);
        }
        self.find(dir, name).ok_or(Error::NotFound)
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
        self.read_at(at, &mut buf[..len])?;
        Ok(len)
    }

    fn readlink(&mut self, ino: Ino) -> Result<String, Error> {
        let n = self.node(ino)?;
        if n.mode & S_IFMT != S_IFLNK {
            return Err(Error::InvalidName);
        }
        let (at, size) = (n.data, n.size as usize);
        let mut buf = vec![0u8; size];
        self.read_at(at, &mut buf)?;
        String::from_utf8(buf).map_err(|_| Error::Io)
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
        Ok((self.bytes, 0))
    }

    fn sync(&mut self) -> Result<(), Error> {
        Ok(())
    }
}
