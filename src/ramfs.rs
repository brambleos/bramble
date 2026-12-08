use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::clock;
use crate::sync::SpinLock;

pub const ROOT: usize = 0;
const QUOTA: usize = 64 << 20;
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
    Link(String),
    Null,
}

pub struct Node {
    pub name: String,
    pub parent: usize,
    pub kind: Kind,
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub mtime: u64,
}

impl Node {
    pub fn is_dir(&self) -> bool {
        matches!(self.kind, Kind::Dir(_))
    }

    pub fn size(&self) -> usize {
        match &self.kind {
            Kind::Dir(_) => 4096,
            Kind::File(data) => data.len(),
            Kind::Link(target) => target.len(),
            Kind::Null => 0,
        }
    }

}

pub struct Fs {
    nodes: Vec<Option<Node>>,
    free: Vec<usize>,
    bytes: usize,
    count: usize,
}

pub static FS: SpinLock<Option<Fs>> = SpinLock::new(None);

pub fn with<R>(f: impl FnOnce(&mut Fs) -> R) -> Option<R> {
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

impl Fs {
    pub fn new() -> Self {
        let root = Node { name: String::new(), parent: ROOT, kind: Kind::Dir(Vec::new()), mode: 0o755, uid: 0, gid: 0, mtime: clock::now() };
        Self { nodes: alloc::vec![Some(root)], free: Vec::new(), bytes: 0, count: 1 }
    }

    pub fn node(&self, id: usize) -> Option<&Node> {
        self.nodes.get(id)?.as_ref()
    }

    fn node_mut(&mut self, id: usize) -> Option<&mut Node> {
        self.nodes.get_mut(id)?.as_mut()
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
        if self.lookup(parent, name).is_ok() {
            return Err(Error::Exists);
        }
        let node = Node { name: name.to_string(), parent, kind, mode, uid, gid, mtime: clock::now() };
        let id = self.insert(node)?;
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

    pub fn symlink(&mut self, parent: usize, name: &str, target: &str, uid: u32, gid: u32) -> Result<usize, Error> {
        if target.is_empty() || target.len() > LINK_MAX {
            return Err(Error::InvalidName);
        }
        if self.bytes + target.len() > QUOTA {
            return Err(Error::NoSpace);
        }
        let id = self.create_kind(parent, name, Kind::Link(target.to_string()), 0o777, uid, gid)?;
        self.bytes += target.len();
        Ok(id)
    }

    pub fn readlink(&self, id: usize) -> Result<String, Error> {
        match &self.node(id).ok_or(Error::NotFound)?.kind {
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
        match &self.node(id).ok_or(Error::NotFound)?.kind {
            Kind::File(d) => Ok(d),
            Kind::Null => Ok(&[]),
            Kind::Link(t) => Ok(t.as_bytes()),
            Kind::Dir(_) => Err(Error::IsDirectory),
        }
    }

    pub fn write(&mut self, id: usize, data: &[u8], append: bool) -> Result<(), Error> {
        let node = self.node(id).ok_or(Error::NotFound)?;
        let old = match &node.kind {
            Kind::Null => return Ok(()),
            Kind::Dir(_) => return Err(Error::IsDirectory),
            Kind::Link(_) => return Err(Error::InvalidName),
            Kind::File(d) => d.len(),
        };
        let new_len = if append { old + data.len() } else { data.len() };
        let total = self.bytes - old + new_len;
        if total > QUOTA {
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

    pub fn touch(&mut self, id: usize) {
        if let Some(n) = self.node_mut(id) {
            n.mtime = clock::now();
        }
    }

    pub fn set_mode(&mut self, id: usize, mode: u16) -> Result<(), Error> {
        self.node_mut(id).ok_or(Error::NotFound)?.mode = mode & 0o7777;
        Ok(())
    }

    pub fn set_owner(&mut self, id: usize, uid: u32, gid: u32) {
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
        if !recursive && matches!(&node.kind, Kind::Dir(c) if !c.is_empty()) {
            return Err(Error::NotEmpty);
        }
        let parent = node.parent;
        if let Some(Node { kind: Kind::Dir(c), mtime, .. }) = self.node_mut(parent) {
            c.retain(|&x| x != id);
            *mtime = clock::now();
        }
        let mut stack = alloc::vec![id];
        while let Some(at) = stack.pop() {
            let Some(node) = self.nodes.get_mut(at).and_then(Option::take) else { continue };
            self.free.push(at);
            self.count -= 1;
            match node.kind {
                Kind::Dir(c) => stack.extend(c),
                Kind::File(d) => self.bytes -= d.len(),
                Kind::Link(t) => self.bytes -= t.len(),
                Kind::Null => {}
            }
        }
        Ok(())
    }

    pub fn rename(&mut self, id: usize, parent: usize, name: &str) -> Result<(), Error> {
        if id == ROOT {
            return Err(Error::Busy);
        }
        if !Self::valid_name(name) || self.is_ancestor(id, parent) {
            return Err(Error::InvalidName);
        }
        self.children(parent)?;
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
        (self.bytes, QUOTA, self.count, MAX_NODES)
    }
}

pub fn init(hostname: &str, board: &str, commands: &[&str]) {
    let mut fs = Fs::new();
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
        let _ = fs.create_kind(dev, "null", Kind::Null, 0o666, 0, 0);
    }
    if let Ok(bin) = fs.resolve(ROOT, "/bin") {
        for &name in commands {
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
        for (name, text) in [("hostname", hostname.as_str()), ("os-release", release.as_str()), ("hosts", hosts.as_str()), ("resolv.conf", "")] {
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

fn write_accounts(fs: &mut Fs) {
    let mut passwd = String::new();
    let list = crate::accounts::list();
    for a in &list {
        passwd.push_str(&alloc::format!("{}:x:{}:{}:{}:{}:/bin/sh\n", a.name, a.uid, a.gid, a.name, a.home));
    }
    if let Ok(etc) = fs.resolve(ROOT, "/etc") {
        let id = match fs.lookup(etc, "passwd") {
            Ok(id) => Ok(id),
            Err(_) => fs.create(etc, "passwd", false, 0, 0),
        };
        if let Ok(id) = id {
            let _ = fs.write(id, passwd.as_bytes(), false);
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
