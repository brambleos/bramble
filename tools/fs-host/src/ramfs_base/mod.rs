// A vendored copy of `src/ramfs.rs` as it was before this change (base-11),
// kept so the host suite can time the old and the new storage side by side in
// one process on the same files. Renamed `Fs` to `BaseFs` and pointed the
// three `include_str!`s at the real assets; nothing else is touched.
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::clock;
use crate::sync::SpinLock;
use crate::vfs::names;

pub const ROOT: usize = 0;
const QUOTA_MIN: usize = 64 << 20;
static QUOTA: AtomicUsize = AtomicUsize::new(QUOTA_MIN);
const MAX_NODES: usize = 100_000;
const MAX_NAME: usize = 255;
pub const LINK_MAX: usize = 4095;

#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Error {
    NotFound,
    NotDirectory,
    IsDirectory,
    Exists,
    NotEmpty,
    NoSpace,
    InvalidName,
    Busy,
    Permission,
    ReadOnly,
    CrossDevice,
    Io,
    Gone,
    TooBig,
    Unsupported,
    Loop,
}

impl Error {
    pub fn text(self) -> &'static str {
        match self {
            Error::NotFound => "No such file or directory",
            Error::NotDirectory => "Not a directory",
            Error::IsDirectory => "Is a directory",
            Error::Exists => "File exists",
            Error::NotEmpty => "Directory not empty",
            Error::NoSpace => "No space left on device",
            Error::InvalidName => "Invalid argument",
            Error::Busy => "Device or resource busy",
            Error::Permission => "Permission denied",
            Error::ReadOnly => "Read-only file system",
            Error::CrossDevice => "Invalid cross-device link",
            Error::Io => "Input/output error",
            Error::Gone => "No such device",
            Error::TooBig => "File too large",
            Error::Unsupported => "Operation not supported",
            Error::Loop => "Too many levels of symbolic links",
        }
    }
}

pub enum Kind {
    Dir(Vec<usize>),
    File(Vec<u8>),
    Static(&'static [u8]),
    Link(String),
    Null,
    Fifo,
    Socket,
    Hard(usize),
}

pub struct Node {
    pub name: String,
    pub parent: usize,
    pub kind: Kind,
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    /// The access time, kept apart from the modification time for stat(2) and
    /// utimensat(2). Reads do not move it: a read that stamped every file would
    /// put a write on the read path, which the relatime rule exists to avoid
    /// and which Bramble would not pay for on a RAM file system anyway, so the
    /// access time only moves when utimensat(2) or a create says so.
    pub atime: u64,
    pub mtime: u64,
    pub links: u32,
    pub opens: u32,
    pub orphan: bool,
}

impl Node {
    pub fn is_dir(&self) -> bool {
        matches!(self.kind, Kind::Dir(_))
    }

    pub fn size(&self) -> usize {
        match &self.kind {
            Kind::Dir(_) => 4096,
            Kind::File(data) => data.len(),
            Kind::Static(data) => data.len(),
            Kind::Link(target) => target.len(),
            Kind::Null | Kind::Fifo | Kind::Socket | Kind::Hard(_) => 0,
        }
    }

}

pub struct BaseFs {
    nodes: Vec<Option<Node>>,
    free: Vec<usize>,
    bytes: usize,
    count: usize,
}

pub static FS: SpinLock<Option<BaseFs>> = SpinLock::new(None);

pub fn with<R>(f: impl FnOnce(&mut BaseFs) -> R) -> Option<R> {
    let mut guard = FS.lock();
    guard.as_mut().map(f)
}

pub fn put_etc(name: &str, text: &str) -> bool {
    let Some(mut guard) = FS.try_lock() else { return false };
    let Some(fs) = guard.as_mut() else { return false };
    let Ok(etc) = fs.resolve(ROOT, "/etc") else { return false };
    let id = match fs.lookup(etc, name) {
        Ok(id) => Ok(id),
        Err(_) => fs.create(etc, name, false, 0, 0),
    };
    id.is_ok_and(|id| fs.write(id, text.as_bytes(), false).is_ok())
}

impl BaseFs {
    pub fn new() -> Self {
        let root = Node { name: String::new(), parent: ROOT, kind: Kind::Dir(Vec::new()), mode: 0o755, uid: 0, gid: 0, atime: clock::now(), mtime: clock::now(), links: 1, opens: 0, orphan: false };
        Self { nodes: alloc::vec![Some(root)], free: Vec::new(), bytes: 0, count: 1 }
    }

    pub fn node(&self, id: usize) -> Option<&Node> {
        self.nodes.get(id)?.as_ref()
    }

    pub fn real(&self, id: usize) -> usize {
        match self.node(id) {
            Some(Node { kind: Kind::Hard(to), .. }) => *to,
            _ => id,
        }
    }

    fn node_mut(&mut self, id: usize) -> Option<&mut Node> {
        self.nodes.get_mut(id)?.as_mut()
    }

    pub fn heir(&self, id: usize) -> Option<usize> {
        if self.node(id).is_none_or(|n| n.opens > 0) {
            return None;
        }
        (0..self.nodes.len()).find(|&k| matches!(self.node(k), Some(Node { kind: Kind::Hard(to), .. }) if *to == id))
    }

    pub fn children(&self, dir: usize) -> Result<&[usize], Error> {
        match &self.node(dir).ok_or(Error::NotFound)?.kind {
            Kind::Dir(c) => Ok(c),
            _ => Err(Error::NotDirectory),
        }
    }

    pub fn lookup(&self, dir: usize, name: &str) -> Result<usize, Error> {
        let children = self.children(dir)?;
        match name {
            "" | "." => Ok(dir),
            ".." => Ok(self.node(dir).ok_or(Error::NotFound)?.parent),
            _ => children.iter().copied().find(|&c| self.node(c).is_some_and(|n| n.name == name)).ok_or(Error::NotFound),
        }
    }

    pub fn resolve(&self, cwd: usize, path: &str) -> Result<usize, Error> {
        let mut at = if path.starts_with('/') { ROOT } else { cwd };
        for part in path.split('/').filter(|p| !p.is_empty()) {
            at = self.lookup(at, part)?;
        }
        if path.ends_with('/') && !self.node(at).is_some_and(Node::is_dir) {
            return Err(Error::NotDirectory);
        }
        Ok(at)
    }

    pub fn path(&self, id: usize) -> String {
        let mut parts = Vec::new();
        let mut at = id;
        while at != ROOT && parts.len() <= self.nodes.len() {
            match self.node(at) {
                Some(n) => {
                    parts.push(n.name.as_str());
                    at = n.parent;
                }
                None => break,
            }
        }
        if parts.is_empty() {
            return "/".to_string();
        }
        let mut out = String::new();
        for p in parts.iter().rev() {
            out.push('/');
            out.push_str(p);
        }
        if self.node(id).is_some_and(|n| n.orphan) {
            out.push_str(" (deleted)");
        }
        out
    }

    fn valid_name(name: &str) -> bool {
        !name.is_empty() && name != "." && name != ".." && name.len() <= MAX_NAME && !name.contains('/')
    }

    fn insert(&mut self, node: Node) -> Result<usize, Error> {
        if self.count >= MAX_NODES {
            return Err(Error::NoSpace);
        }
        let id = match self.free.pop() {
            Some(free) => {
                self.nodes[free] = Some(node);
                free
            }
            None => {
                self.nodes.try_reserve(1).map_err(|_| Error::NoSpace)?;
                self.free.try_reserve(self.nodes.len() + 1).map_err(|_| Error::NoSpace)?;
                self.nodes.push(Some(node));
                self.nodes.len() - 1
            }
        };
        self.count += 1;
        Ok(id)
    }

    fn create_kind(&mut self, parent: usize, name: &str, kind: Kind, mode: u16, uid: u32, gid: u32) -> Result<usize, Error> {
        if !Self::valid_name(name) {
            return Err(Error::InvalidName);
        }
        if self.node(parent).is_some_and(|n| n.orphan) {
            return Err(Error::NotFound);
        }
        if self.lookup(parent, name).is_ok() {
            return Err(Error::Exists);
        }
        let node = Node { name: name.to_string(), parent, kind, mode, uid, gid, atime: clock::now(), mtime: clock::now(), links: 1, opens: 0, orphan: false };
        let id = self.insert(node)?;
        names::forget_dir(id);
        names::forget_name(parent, name);
        names::forget_attrs(parent);
        if let Some(Node { kind: Kind::Dir(c), mtime, .. }) = self.node_mut(parent)
            && c.try_reserve(1).is_ok()
        {
            c.push(id);
            *mtime = clock::now();
            return Ok(id);
        }
        self.nodes[id] = None;
        self.free.push(id);
        self.count -= 1;
        Err(Error::NoSpace)
    }

    pub fn create(&mut self, parent: usize, name: &str, dir: bool, uid: u32, gid: u32) -> Result<usize, Error> {
        let (kind, mode) = if dir { (Kind::Dir(Vec::new()), 0o755) } else { (Kind::File(Vec::new()), 0o644) };
        self.create_kind(parent, name, kind, mode, uid, gid)
    }

    pub fn mknod(&mut self, parent: usize, name: &str, fifo: bool, mode: u16, uid: u32, gid: u32) -> Result<usize, Error> {
        self.create_kind(parent, name, if fifo { Kind::Fifo } else { Kind::Socket }, mode & 0o7777, uid, gid)
    }

    pub fn link(&mut self, id: usize, parent: usize, name: &str) -> Result<usize, Error> {
        let to = self.real(id);
        let n = self.node(to).ok_or(Error::NotFound)?;
        if n.orphan && n.links == 0 {
            return Err(Error::NotFound);
        }
        if n.is_dir() {
            return Err(Error::Permission);
        }
        let made = self.create_kind(parent, name, Kind::Hard(to), 0, 0, 0)?;
        if let Some(n) = self.node_mut(to) {
            n.links += 1;
        }
        names::forget_attrs(to);
        Ok(made)
    }

    pub fn symlink(&mut self, parent: usize, name: &str, target: &str, uid: u32, gid: u32) -> Result<usize, Error> {
        if target.is_empty() || target.len() > LINK_MAX {
            return Err(Error::InvalidName);
        }
        if self.bytes + target.len() > quota() {
            return Err(Error::NoSpace);
        }
        let id = self.create_kind(parent, name, Kind::Link(target.to_string()), 0o777, uid, gid)?;
        self.bytes += target.len();
        Ok(id)
    }

    pub fn readlink(&self, id: usize) -> Result<String, Error> {
        match &self.node(self.real(id)).ok_or(Error::NotFound)?.kind {
            Kind::Link(t) => Ok(t.clone()),
            _ => Err(Error::InvalidName),
        }
    }

    pub fn mkdir_all(&mut self, path: &str, uid: u32, gid: u32) -> Result<usize, Error> {
        let mut at = ROOT;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            at = match self.lookup(at, part) {
                Ok(id) if self.node(id).is_some_and(Node::is_dir) => id,
                Ok(_) => return Err(Error::NotDirectory),
                Err(_) => self.create(at, part, true, uid, gid)?,
            };
        }
        Ok(at)
    }

    pub fn read(&self, id: usize) -> Result<&[u8], Error> {
        match &self.node(self.real(id)).ok_or(Error::NotFound)?.kind {
            Kind::File(d) => Ok(d),
            Kind::Static(d) => Ok(d),
            Kind::Null | Kind::Fifo | Kind::Socket | Kind::Hard(_) => Ok(&[]),
            Kind::Link(t) => Ok(t.as_bytes()),
            Kind::Dir(_) => Err(Error::IsDirectory),
        }
    }

    pub fn set_static(&mut self, id: usize, data: &'static [u8]) -> Result<(), Error> {
        let id = self.real(id);
        names::forget_attrs(id);
        let node = self.node_mut(id).ok_or(Error::NotFound)?;
        let old = match &node.kind {
            Kind::File(d) => d.len(),
            Kind::Static(_) => 0,
            _ => return Err(Error::IsDirectory),
        };
        node.kind = Kind::Static(data);
        self.bytes -= old;
        Ok(())
    }

    pub fn write(&mut self, id: usize, data: &[u8], append: bool) -> Result<(), Error> {
        let id = self.real(id);
        names::forget_attrs(id);
        if let Some(Node { kind: Kind::Static(d), .. }) = self.node(id) {
            let mut owned = Vec::new();
            if append {
                owned.try_reserve_exact(d.len()).map_err(|_| Error::NoSpace)?;
                owned.extend_from_slice(d);
            }
            if self.bytes + owned.len() > quota() {
                return Err(Error::NoSpace);
            }
            self.bytes += owned.len();
            if let Some(n) = self.node_mut(id) {
                n.kind = Kind::File(owned);
            }
        }
        let node = self.node(id).ok_or(Error::NotFound)?;
        let old = match &node.kind {
            Kind::Null => return Ok(()),
            Kind::Dir(_) => return Err(Error::IsDirectory),
            Kind::Link(_) | Kind::Fifo | Kind::Socket | Kind::Hard(_) => return Err(Error::InvalidName),
            Kind::File(d) => d.len(),
            Kind::Static(_) => return Err(Error::Unsupported),
        };
        let new_len = if append { old + data.len() } else { data.len() };
        let total = self.bytes - old + new_len;
        if total > quota() {
            return Err(Error::NoSpace);
        }
        let Some(Node { kind: Kind::File(d), mtime, .. }) = self.node_mut(id) else { return Err(Error::IsDirectory) };
        if !append {
            d.clear();
        }
        let kept = d.len();
        if d.try_reserve(data.len()).is_err() {
            self.bytes = self.bytes - old + kept;
            return Err(Error::NoSpace);
        }
        d.extend_from_slice(data);
        *mtime = clock::now();
        self.bytes = total;
        Ok(())
    }

    pub fn write_at(&mut self, id: usize, offset: u64, data: &[u8]) -> Result<(), Error> {
        let id = self.real(id);
        names::forget_attrs(id);
        let at = usize::try_from(offset).map_err(|_| Error::NoSpace)?;
        let end = at.checked_add(data.len()).ok_or(Error::NoSpace)?;
        if let Some(Node { kind: Kind::Static(d), .. }) = self.node(id) {
            let mut owned = Vec::new();
            owned.try_reserve_exact(d.len().max(end)).map_err(|_| Error::NoSpace)?;
            owned.extend_from_slice(d);
            if self.bytes + owned.len() > quota() {
                return Err(Error::NoSpace);
            }
            self.bytes += owned.len();
            if let Some(n) = self.node_mut(id) {
                n.kind = Kind::File(owned);
            }
        }
        let old = match &self.node(id).ok_or(Error::NotFound)?.kind {
            Kind::Null => return Ok(()),
            Kind::Dir(_) => return Err(Error::IsDirectory),
            Kind::Link(_) | Kind::Fifo | Kind::Socket | Kind::Hard(_) => return Err(Error::InvalidName),
            Kind::File(d) => d.len(),
            Kind::Static(_) => return Err(Error::Unsupported),
        };
        let total = self.bytes - old + old.max(end);
        if total > quota() {
            return Err(Error::NoSpace);
        }
        let Some(Node { kind: Kind::File(d), mtime, .. }) = self.node_mut(id) else { return Err(Error::IsDirectory) };
        if end > d.len() {
            d.try_reserve(end - d.len()).map_err(|_| Error::NoSpace)?;
            d.resize(end, 0);
        }
        d[at..end].copy_from_slice(data);
        *mtime = clock::now();
        self.bytes = total;
        Ok(())
    }

    pub fn set_len(&mut self, id: usize, len: u64) -> Result<(), Error> {
        let id = self.real(id);
        names::forget_attrs(id);
        let len = usize::try_from(len).map_err(|_| Error::NoSpace)?;
        if let Some(Node { kind: Kind::Static(d), .. }) = self.node(id) {
            let keep = d.len().min(len);
            let mut owned = Vec::new();
            owned.try_reserve_exact(len).map_err(|_| Error::NoSpace)?;
            owned.extend_from_slice(&d[..keep]);
            if self.bytes + owned.len() > quota() {
                return Err(Error::NoSpace);
            }
            self.bytes += owned.len();
            if let Some(n) = self.node_mut(id) {
                n.kind = Kind::File(owned);
            }
        }
        let old = match &self.node(id).ok_or(Error::NotFound)?.kind {
            Kind::Null => return Ok(()),
            Kind::Dir(_) => return Err(Error::IsDirectory),
            Kind::Link(_) | Kind::Fifo | Kind::Socket | Kind::Hard(_) => return Err(Error::InvalidName),
            Kind::File(d) => d.len(),
            Kind::Static(_) => return Err(Error::Unsupported),
        };
        let total = self.bytes - old + len;
        if len > old && total > quota() {
            return Err(Error::NoSpace);
        }
        let Some(Node { kind: Kind::File(d), mtime, .. }) = self.node_mut(id) else { return Err(Error::IsDirectory) };
        if len > d.len() {
            d.try_reserve(len - d.len()).map_err(|_| Error::NoSpace)?;
        }
        d.resize(len, 0);
        *mtime = clock::now();
        self.bytes = total;
        Ok(())
    }

    pub fn touch(&mut self, id: usize) {
        let id = self.real(id);
        names::forget_attrs(id);
        if let Some(n) = self.node_mut(id) {
            n.mtime = clock::now();
        }
    }

    /// Set the access and modification times; `None` leaves a time alone, which
    /// is what utimensat(2) does with UTIME_OMIT.
    pub fn set_times(&mut self, id: usize, atime: Option<u64>, mtime: Option<u64>) {
        let id = self.real(id);
        names::forget_attrs(id);
        if let Some(n) = self.node_mut(id) {
            if let Some(when) = atime {
                n.atime = when;
            }
            if let Some(when) = mtime {
                n.mtime = when;
            }
        }
    }

    pub fn set_mode(&mut self, id: usize, mode: u16) -> Result<(), Error> {
        let id = self.real(id);
        names::forget_attrs(id);
        self.node_mut(id).ok_or(Error::NotFound)?.mode = mode & 0o7777;
        Ok(())
    }

    pub fn set_owner(&mut self, id: usize, uid: u32, gid: u32) {
        let id = self.real(id);
        names::forget_attrs(id);
        if let Some(n) = self.node_mut(id) {
            n.uid = uid;
            n.gid = gid;
        }
    }

    pub fn is_ancestor(&self, ancestor: usize, mut id: usize) -> bool {
        for _ in 0..=self.nodes.len() {
            if id == ancestor {
                return true;
            }
            if id == ROOT {
                return false;
            }
            match self.node(id) {
                Some(n) => id = n.parent,
                None => return false,
            }
        }
        false
    }

    pub fn remove(&mut self, id: usize, recursive: bool) -> Result<(), Error> {
        if id == ROOT {
            return Err(Error::Busy);
        }
        let node = self.node(id).ok_or(Error::NotFound)?;
        if node.orphan {
            return Err(Error::NotFound);
        }
        if !recursive && matches!(&node.kind, Kind::Dir(c) if !c.is_empty()) {
            return Err(Error::NotEmpty);
        }
        let parent = node.parent;
        names::forget_name(parent, &node.name);
        names::forget_attrs(parent);
        if let Some(Node { kind: Kind::Dir(c), mtime, .. }) = self.node_mut(parent) {
            c.retain(|&x| x != id);
            *mtime = clock::now();
        }
        let mut stack = alloc::vec![id];
        while let Some(at) = stack.pop() {
            names::forget_dir(at);
            if self.keep(at, &mut stack) || self.promote(at) {
                continue;
            }
            let Some(node) = self.nodes.get_mut(at).and_then(Option::take) else { continue };
            self.free.push(at);
            self.count -= 1;
            match node.kind {
                Kind::Dir(c) => stack.extend(c),
                Kind::File(d) => self.bytes -= d.len(),
                Kind::Link(t) => self.bytes -= t.len(),
                Kind::Hard(to) => self.unname(to),
                Kind::Static(_) | Kind::Null | Kind::Fifo | Kind::Socket => {}
            }
        }
        Ok(())
    }

    fn keep(&mut self, at: usize, stack: &mut Vec<usize>) -> bool {
        let Some(n) = self.node_mut(at).filter(|n| n.opens > 0) else { return false };
        n.orphan = true;
        n.parent = ROOT;
        let to = match &mut n.kind {
            Kind::Dir(c) => {
                stack.extend(core::mem::take(c));
                None
            }
            Kind::Hard(to) => Some(*to),
            _ => {
                n.links = n.links.saturating_sub(1);
                None
            }
        };
        if let Some(to) = to {
            self.unname(to);
        }
        true
    }

    fn unname(&mut self, to: usize) {
        names::forget_attrs(to);
        if let Some(n) = self.node_mut(to) {
            n.links = if n.orphan { n.links.saturating_sub(1) } else { n.links.saturating_sub(1).max(1) };
        }
        self.reap(to);
    }

    fn reap(&mut self, at: usize) {
        let gone = self.node(at).is_some_and(|n| n.orphan && n.opens == 0 && (n.links == 0 || matches!(n.kind, Kind::Hard(_) | Kind::Dir(_))));
        if !gone {
            return;
        }
        names::forget_dir(at);
        let Some(node) = self.nodes.get_mut(at).and_then(Option::take) else { return };
        self.free.push(at);
        self.count -= 1;
        match node.kind {
            Kind::File(d) => self.bytes -= d.len(),
            Kind::Link(t) => self.bytes -= t.len(),
            _ => {}
        }
    }

    pub fn hold(&mut self, id: usize) {
        let real = self.real(id);
        let both = [id, real];
        for &at in &both[..if real == id { 1 } else { 2 }] {
            if let Some(n) = self.node_mut(at) {
                n.opens += 1;
            }
        }
    }

    pub fn release(&mut self, id: usize) {
        let real = self.real(id);
        let both = [id, real];
        for &at in &both[..if real == id { 1 } else { 2 }] {
            if let Some(n) = self.node_mut(at) {
                n.opens = n.opens.saturating_sub(1);
            }
            self.reap(at);
        }
    }

    fn promote(&mut self, at: usize) -> bool {
        if !self.node(at).is_some_and(|n| n.links > 1 && !n.is_dir() && !matches!(n.kind, Kind::Hard(_))) {
            return false;
        }
        let Some(heir) = (0..self.nodes.len()).find(|&k| matches!(self.node(k), Some(Node { kind: Kind::Hard(to), .. }) if *to == at)) else { return false };
        let Some(old) = self.nodes[at].take() else { return false };
        self.free.push(at);
        self.count -= 1;
        for n in self.nodes.iter_mut().flatten() {
            if matches!(n.kind, Kind::Hard(to) if to == at) {
                n.kind = Kind::Hard(heir);
            }
        }
        names::forget_dir(heir);
        if let Some(n) = self.node_mut(heir) {
            n.kind = old.kind;
            n.mode = old.mode;
            n.uid = old.uid;
            n.gid = old.gid;
            n.atime = old.atime;
            n.mtime = old.mtime;
            n.links = old.links - 1;
        }
        true
    }

    pub fn rename(&mut self, id: usize, parent: usize, name: &str) -> Result<(), Error> {
        if id == ROOT {
            return Err(Error::Busy);
        }
        if !Self::valid_name(name) || self.is_ancestor(id, parent) {
            return Err(Error::InvalidName);
        }
        self.children(parent)?;
        if self.node(id).is_none_or(|n| n.orphan) || self.node(parent).is_some_and(|n| n.orphan) {
            return Err(Error::NotFound);
        }
        if let Some(Node { kind: Kind::Dir(c), .. }) = self.node_mut(parent) {
            c.try_reserve(1).map_err(|_| Error::NoSpace)?;
        }
        if let Ok(existing) = self.lookup(parent, name) {
            if existing == id {
                return Ok(());
            }
            let replacing_dir = self.node(existing).is_some_and(Node::is_dir);
            let moving_dir = self.node(id).is_some_and(Node::is_dir);
            if replacing_dir != moving_dir {
                return Err(if replacing_dir { Error::IsDirectory } else { Error::NotDirectory });
            }
            self.remove(existing, false)?;
        }
        let old_parent = self.node(id).ok_or(Error::NotFound)?.parent;
        if let Some(old) = self.node(id) {
            names::forget_name(old_parent, &old.name);
        }
        names::forget_name(parent, name);
        names::forget_attrs(old_parent);
        names::forget_attrs(parent);
        names::forget_attrs(id);
        if let Some(Node { kind: Kind::Dir(c), mtime, .. }) = self.node_mut(old_parent) {
            c.retain(|&x| x != id);
            *mtime = clock::now();
        }
        if let Some(Node { kind: Kind::Dir(c), mtime, .. }) = self.node_mut(parent) {
            c.push(id);
            *mtime = clock::now();
        }
        let node = self.node_mut(id).ok_or(Error::NotFound)?;
        node.name = name.to_string();
        node.parent = parent;
        Ok(())
    }

    pub fn usage(&self) -> (usize, usize, usize, usize) {
        (self.bytes, quota(), self.count, MAX_NODES)
    }
}

fn quota() -> usize {
    QUOTA.load(Ordering::Relaxed)
}

static SHELLS: &str = include_str!("../../../../assets/etc/shells");
static ZSHRC: &str = include_str!("../../../../assets/etc/zshrc");
static ZPROFILE: &str = include_str!("../../../../assets/etc/zprofile");

pub fn init(hostname: &str, board: &str, commands: &[&str]) {
    let (used, size) = crate::heap::usage();
    QUOTA.store((size.saturating_sub(used) / 2).max(QUOTA_MIN), Ordering::Relaxed);
    let mut fs = BaseFs::new();
    for dir in ["/bin", "/dev", "/etc", "/home", "/root", "/tmp"] {
        let _ = fs.mkdir_all(dir, 0, 0);
    }
    if let Ok(tmp) = fs.resolve(ROOT, "/tmp") {
        let _ = fs.set_mode(tmp, 0o1777);
    }
    if let Ok(root) = fs.resolve(ROOT, "/root") {
        let _ = fs.set_mode(root, 0o700);
    }
    if let Ok(dev) = fs.resolve(ROOT, "/dev") {
        for name in ["null", "zero", "random", "urandom", "full", "tty", "ptmx", "dsp", "mixer"] {
            let _ = fs.create_kind(dev, name, Kind::Null, 0o666, 0, 0);
        }
        if let Ok(pts) = fs.mkdir_all("/dev/pts", 0, 0) {
            let _ = fs.set_mode(pts, 0o755);
        }
        if let Ok(shm) = fs.mkdir_all("/dev/shm", 0, 0) {
            let _ = fs.set_mode(shm, 0o1777);
        }
    }
    if let Ok(bin) = fs.resolve(ROOT, "/bin") {
        for &name in commands.iter().chain(&["sh"]) {
            if let Ok(id) = fs.create(bin, name, false, 0, 0) {
                let _ = fs.set_mode(id, 0o755);
            }
        }
    }
    let release = alloc::format!(
        "NAME=\"Bramble\"\nVERSION=\"{0}\"\nID=bramble\nPRETTY_NAME=\"Bramble {0} ({1})\"\n",
        env!("CARGO_PKG_VERSION"),
        board
    );
    let hosts = alloc::format!("127.0.0.1\tlocalhost\n127.0.1.1\t{hostname}\n::1\tlocalhost\n");
    let hostname = alloc::format!("{hostname}\n");
    if let Ok(etc) = fs.resolve(ROOT, "/etc") {
        let shells = [("shells", SHELLS), ("zshrc", ZSHRC), ("zprofile", ZPROFILE)];
        for (name, text) in [("hostname", hostname.as_str()), ("os-release", release.as_str()), ("hosts", hosts.as_str()), ("resolv.conf", "")].into_iter().chain(shells) {
            if let Ok(id) = fs.create(etc, name, false, 0, 0) {
                let _ = fs.write(id, text.as_bytes(), false);
            }
        }
    }
    write_accounts(&mut fs);
    *FS.lock() = Some(fs);
}

static HOMES: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

pub fn homes_in_memory(on: bool) {
    HOMES.store(on, core::sync::atomic::Ordering::Relaxed);
}

fn write_accounts(fs: &mut BaseFs) {
    let mut passwd = String::new();
    let list = crate::accounts::list();
    for a in &list {
        passwd.push_str(&alloc::format!("{}:x:{}:{}:{}:{}:{}\n", a.name, a.uid, a.gid, a.name, a.home, crate::accounts::shell(a.uid)));
    }
    passwd.push_str(&crate::sysusers::passwd(&list));
    if let Ok(etc) = fs.resolve(ROOT, "/etc") {
        let id = match fs.lookup(etc, "passwd") {
            Ok(id) => Ok(id),
            Err(_) => fs.create(etc, "passwd", false, 0, 0),
        };
        if let Ok(id) = id {
            let _ = fs.write(id, passwd.as_bytes(), false);
        }
        let mut group = String::new();
        for a in &list {
            if !list.iter().any(|b| b.gid == a.gid && b.uid < a.uid) {
                let members: Vec<&str> = list.iter().filter(|b| b.gid == a.gid && b.uid != a.gid).map(|b| b.name).collect();
                let name = list.iter().find(|b| b.uid == a.gid).map_or(a.name, |b| b.name);
                group.push_str(&alloc::format!("{}:x:{}:{}\n", name, a.gid, members.join(",")));
            }
        }
        group.push_str(&crate::sysusers::group(&list));
        for (name, text, mode) in [("group", group, 0o644), ("shadow", crate::accounts::shadow_text(), 0o600)] {
            let id = match fs.lookup(etc, name) {
                Ok(id) => Ok(id),
                Err(_) => fs.create(etc, name, false, 0, 0),
            };
            if let Ok(id) = id {
                let _ = fs.set_mode(id, mode);
                let _ = fs.write(id, text.as_bytes(), false);
            }
        }
    }
    for a in &list {
        if HOMES.load(core::sync::atomic::Ordering::Relaxed) && a.uid != 0 && a.home != "/" && fs.resolve(ROOT, a.home).is_err() && let Ok(home) = fs.mkdir_all(a.home, 0, 0) {
            fs.set_owner(home, a.uid, a.gid);
            let _ = fs.set_mode(home, 0o700);
        }
    }
}

pub fn refresh_accounts() {
    with(write_accounts);
}

// -- bench handle ----------------------------------------------------------
// The host suite needs the old storage under the same names the new one is
// driven by. This block is added to the vendored copy; nothing above it moved.

/// The old file system, driven from the suite: the same twenty thousand files,
/// created and written the same way, read back the same way.
pub struct BaseStore {
    dir: usize,
    ids: std::sync::Mutex<Vec<usize>>,
}

impl BaseFs {
    pub fn setup_for_test() -> BaseStore {
        crate::ramfs_base::init("ramfs-test", "host", &[]);
        let dir = crate::ramfs_base::with(|fs| fs.mkdir_all("/t", 0, 0)).unwrap().unwrap();
        BaseStore { dir, ids: std::sync::Mutex::new(Vec::new()) }
    }
}

impl BaseStore {
    pub fn write_new(&self, i: usize, body: &[u8]) {
        let dir = self.dir;
        let id = crate::ramfs_base::with(|fs| fs.create(dir, &format!("f{i}"), false, 0, 0))
            .unwrap()
            .unwrap();
        crate::ramfs_base::with(|fs| fs.write(id, body, false)).unwrap().unwrap();
        self.ids.lock().unwrap().push(id);
    }

    /// Append to file `i`, as it was when `write_new` made it: the base's own
    /// `write`, which doubles the one buffer it holds. Timed by the caller.
    pub fn append(&self, i: usize, data: &[u8]) {
        let id = self.ids.lock().unwrap()[i];
        crate::ramfs_base::with(|fs| fs.write(id, data, true)).unwrap().unwrap();
    }

    /// Read the whole file as one borrowed slice, the way every caller of the
    /// old `Fs::read` did: no copy, the bytes are the storage.
    pub fn borrow_read(&self, i: usize) -> usize {
        let id = self.ids.lock().unwrap()[i];
        crate::ramfs_base::with(|fs| fs.read(id).map(|d| d.len())).unwrap().unwrap()
    }

    pub fn remove(&self, i: usize) {
        let id = self.ids.lock().unwrap()[i];
        crate::ramfs_base::with(|fs| fs.remove(id, false)).unwrap().unwrap();
    }

    pub fn read_new(&self, i: usize) -> Vec<u8> {
        let id = self.ids.lock().unwrap()[i];
        crate::ramfs_base::with(|fs| fs.read(id).map(<[u8]>::to_vec)).unwrap().unwrap()
    }
}
