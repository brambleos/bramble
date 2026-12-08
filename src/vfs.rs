use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub use crate::ramfs::{Error, ROOT};
use crate::fs::part::{self, PartKind};
use crate::fs::{self, FileSystem, Ino, Meta};
use crate::sync::{Owned, SpinLock};
use crate::{block, clock, println, ramfs};

pub type Id = usize;

const VOL_SHIFT: u32 = 40;
const LOCAL: usize = (1 << VOL_SHIFT) - 1;
const MAX_READ: u64 = 256 << 20;
const MAX_DEPTH: usize = 4096;
const MAX_HOPS: usize = 40;
const COPY_CHUNK: usize = 1 << 20;
const CHECK_BUDGET_US: u64 = 2_000;
const MAX_SAVED: u64 = 1 << 20;
pub const VOLUMES: &str = "/Volumes";
pub const SYSTEM_DIR: &str = "bramble";
pub const PACKAGES: &str = "/Packages";
pub const STORE: &str = "system.bfs";
const STORE_NEW: &str = "system.bfs.new";
const STORE_MAX: u64 = 4092 << 20;
const STORE_MIN: u64 = 32 << 20;
const STORE_SPARE: u64 = 48 << 20;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Dir,
    File,
    Link,
    Null,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub name: String,
    pub parent: Id,
    pub kind: Kind,
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub mtime: u64,
    pub len: u64,
    pub nlink: u32,
}

impl Node {
    pub fn is_dir(&self) -> bool {
        self.kind == Kind::Dir
    }

    pub fn size(&self) -> usize {
        match self.kind {
            Kind::Dir => 4096,
            Kind::File | Kind::Link => self.len as usize,
            Kind::Null => 0,
        }
    }

    pub fn allows(&self, uid: u32, gid: u32, bit: u16) -> bool {
        if uid == 0 {
            return bit != 1 || self.is_dir() || self.mode & 0o111 != 0;
        }
        let shift = if self.uid == uid {
            6
        } else if self.gid == gid {
            3
        } else {
            0
        };
        (self.mode >> shift) & bit != 0
    }
}

#[derive(Clone, Debug)]
pub struct Volume {
    pub id: Id,
    pub path: String,
    pub name: String,
    pub kind: &'static str,
    pub model: String,
    pub device: String,
    pub total: u64,
    pub free: u64,
    pub read_only: bool,
    pub system: bool,
    pub health: Option<String>,
    pub checked: Option<String>,
}

type Shared = Arc<Owned<Box<dyn FileSystem>>>;

struct Sub {
    fs: Shared,
    root: Ino,
}

impl FileSystem for Sub {
    fn kind(&self) -> &'static str {
        self.fs.take().map_or("vfat", |f| f.kind())
    }
    fn label(&self) -> String {
        self.fs.take().map(|f| f.label()).unwrap_or_default()
    }
    fn root(&self) -> Ino {
        self.root
    }
    fn read_only(&self) -> bool {
        self.fs.take().is_none_or(|f| f.read_only())
    }
    fn meta(&mut self, ino: Ino) -> Result<Meta, Error> {
        self.fs.take().ok_or(Error::Busy)?.meta(ino)
    }
    fn list(&mut self, dir: Ino) -> Result<Vec<(String, Ino)>, Error> {
        self.fs.take().ok_or(Error::Busy)?.list(dir)
    }
    fn lookup(&mut self, dir: Ino, name: &str) -> Result<Ino, Error> {
        self.fs.take().ok_or(Error::Busy)?.lookup(dir, name)
    }
    fn read(&mut self, ino: Ino, offset: u64, buf: &mut [u8]) -> Result<usize, Error> {
        self.fs.take().ok_or(Error::Busy)?.read(ino, offset, buf)
    }
    fn write(&mut self, ino: Ino, offset: u64, data: &[u8]) -> Result<usize, Error> {
        self.fs.take().ok_or(Error::Busy)?.write(ino, offset, data)
    }
    fn truncate(&mut self, ino: Ino, size: u64) -> Result<(), Error> {
        self.fs.take().ok_or(Error::Busy)?.truncate(ino, size)
    }
    fn create(&mut self, dir: Ino, name: &str, is_dir: bool) -> Result<Ino, Error> {
        self.fs.take().ok_or(Error::Busy)?.create(dir, name, is_dir)
    }
    fn remove(&mut self, dir: Ino, name: &str) -> Result<(), Error> {
        self.fs.take().ok_or(Error::Busy)?.remove(dir, name)
    }
    fn rename(&mut self, dir: Ino, name: &str, to_dir: Ino, to_name: &str) -> Result<(), Error> {
        self.fs.take().ok_or(Error::Busy)?.rename(dir, name, to_dir, to_name)
    }
    fn set_mtime(&mut self, ino: Ino, secs: u64) -> Result<(), Error> {
        self.fs.take().ok_or(Error::Busy)?.set_mtime(ino, secs)
    }
    fn usage(&mut self) -> Result<(u64, u64), Error> {
        self.fs.take().ok_or(Error::Busy)?.usage()
    }
    fn sync(&mut self) -> Result<(), Error> {
        self.fs.take().ok_or(Error::Busy)?.sync()
    }
    fn background(&mut self, budget_us: u64) -> bool {
        self.fs.take().is_some_and(|mut f| f.background(budget_us))
    }
    fn health(&self) -> Option<String> {
        self.fs.take().and_then(|f| f.health())
    }
    fn symlink(&mut self, dir: Ino, name: &str, target: &str, uid: u32, gid: u32) -> Result<Ino, Error> {
        self.fs.take().ok_or(Error::Busy)?.symlink(dir, name, target, uid, gid)
    }
    fn readlink(&mut self, ino: Ino) -> Result<String, Error> {
        self.fs.take().ok_or(Error::Busy)?.readlink(ino)
    }
    fn link(&mut self, ino: Ino, dir: Ino, name: &str) -> Result<(), Error> {
        self.fs.take().ok_or(Error::Busy)?.link(ino, dir, name)
    }
}

struct System {
    fs: Shared,
    dir: Ino,
    homes: Ino,
    info: block::Info,
    label: String,
    bound: Vec<&'static str>,
    block: u32,
    read_only: bool,
}

fn ensure_dir(fs: &mut dyn FileSystem, dir: Ino, name: &str, read_only: bool) -> Result<Ino, Error> {
    match fs.lookup(dir, name) {
        Ok(ino) if fs.meta(ino)?.dir => Ok(ino),
        Ok(_) => Err(Error::NotDirectory),
        Err(Error::NotFound) if !read_only => fs.create(dir, name, true),
        Err(e) => Err(e),
    }
}

fn load_accounts(fs: &mut dyn FileSystem, dir: Ino, device: &str) {
    let mut damaged = None;
    for name in [crate::accounts::FILE.to_string(), format!("{}.new", crate::accounts::FILE)] {
        let Ok(ino) = fs.lookup(dir, &name) else { continue };
        let text = match read_whole(fs, ino).map(String::from_utf8) {
            Ok(Ok(t)) if t.lines().any(|l| l.trim() == "end") => t,
            _ => {
                damaged.get_or_insert_with(|| "it is incomplete".to_string());
                continue;
            }
        };
        match crate::accounts::load_card(&text) {
            Ok(n) => {
                println!("mount: {device}: {n} accounts from {SYSTEM_DIR}/{name}");
                return;
            }
            Err(e) => {
                damaged = Some(e);
            }
        }
    }
    if let Some(why) = damaged {
        println!("mount: {device}: {SYSTEM_DIR}/{} is not used ({why}); the accounts built into the kernel apply", crate::accounts::FILE);
    }
}

fn read_whole(fs: &mut dyn FileSystem, ino: Ino) -> Result<Vec<u8>, Error> {
    let meta = fs.meta(ino)?;
    if meta.dir {
        return Err(Error::IsDirectory);
    }
    if meta.size > MAX_SAVED {
        return Err(Error::TooBig);
    }
    let mut buf = vec![0; meta.size as usize];
    let mut done = 0;
    while done < buf.len() {
        let got = fs.read(ino, done as u64, &mut buf[done..])?;
        if got == 0 {
            break;
        }
        done += got;
    }
    buf.truncate(done);
    Ok(buf)
}

fn write_whole(fs: &mut dyn FileSystem, dir: Ino, name: &str, data: &[u8]) -> Result<(), Error> {
    let tmp = format!("{name}.new");
    let ino = match fs.lookup(dir, &tmp) {
        Ok(ino) => ino,
        Err(Error::NotFound) => fs.create(dir, &tmp, false)?,
        Err(e) => return Err(e),
    };
    fs.truncate(ino, 0)?;
    let mut done = 0;
    while done < data.len() {
        let wrote = fs.write(ino, done as u64, &data[done..])?;
        if wrote == 0 {
            return Err(Error::NoSpace);
        }
        done += wrote;
    }
    fs.sync()?;
    match fs.remove(dir, name) {
        Ok(()) | Err(Error::NotFound) => {}
        Err(e) => return Err(e),
    }
    fs.rename(dir, &tmp, dir, name)?;
    fs.sync()
}

fn copy_tree(src: &mut dyn FileSystem, sdir: Ino, dst: &mut dyn FileSystem, ddir: Ino, owner: (u32, u32), depth: usize, files: &mut u64) -> Result<(), Error> {
    if depth > 64 {
        return Ok(());
    }
    let mut buf = Vec::new();
    for (name, ino) in src.list(sdir)? {
        let meta = src.meta(ino)?;
        if meta.dir {
            let d = dst.create_node(ddir, &name, fs::S_IFDIR | 0o755, owner.0, owner.1)?;
            copy_tree(src, ino, dst, d, owner, depth + 1, files)?;
            continue;
        }
        let f = dst.create_node(ddir, &name, fs::S_IFREG | 0o644, owner.0, owner.1)?;
        if buf.is_empty() {
            buf.try_reserve(COPY_CHUNK).map_err(|_| Error::NoSpace)?;
            buf.resize(COPY_CHUNK, 0);
        }
        let mut off = 0u64;
        loop {
            let n = src.read(ino, off, &mut buf)?;
            if n == 0 {
                break;
            }
            let mut w = 0;
            while w < n {
                let k = dst.write(f, off + w as u64, &buf[w..n])?;
                if k == 0 {
                    return Err(Error::NoSpace);
                }
                w += k;
            }
            off += n as u64;
            crate::power::watchdog_pet(crate::WATCHDOG_SECONDS);
        }
        let _ = dst.set_mtime(f, meta.mtime);
        *files += 1;
    }
    Ok(())
}

fn store_path(fs: &mut dyn FileSystem, home: &str, owner: (u32, u32)) -> Result<(Ino, bool), Error> {
    let parts: Vec<&str> = home.split('/').filter(|p| !p.is_empty()).collect();
    let mut at = fs.root();
    let mut made = false;
    for (i, part) in parts.iter().enumerate() {
        let last = i + 1 == parts.len();
        at = match fs.lookup(at, part) {
            Ok(ino) => ino,
            Err(Error::NotFound) => {
                made = last;
                if last { fs.create_node(at, part, fs::S_IFDIR | 0o700, owner.0, owner.1)? } else { fs.create_node(at, part, fs::S_IFDIR | 0o755, 0, 0)? }
            }
            Err(e) => return Err(e),
        };
    }
    Ok((at, made))
}

fn make_store(fat: &mut dyn FileSystem, dir: Ino, homes: Option<Ino>, dev: &block::Handle, device: &str) -> Result<Ino, Error> {
    let free = fat.usage()?.1;
    let bytes = (free.saturating_sub(STORE_SPARE) / 2).min(STORE_MAX) & !((1 << 20) - 1);
    if bytes < STORE_MIN {
        return Err(Error::NoSpace);
    }
    println!("mount: {device}: making {SYSTEM_DIR}/{STORE} ({}) to keep every folder on the card", human(bytes));
    let ino = fat.reserve(dir, STORE_NEW, bytes)?;
    let built = (|| {
        let ext = fat.extents(ino)?;
        let d = fs::bfs::Dev::new(dev.clone(), &ext)?;
        fs::bfs::format(&d, "Bramble")?;
        let mut store = fs::bfs::mount(d, false)?;
        let mut files = 0u64;
        for a in crate::accounts::list() {
            if a.home == "/" {
                continue;
            }
            let (home, _) = store_path(&mut *store, a.home, (a.uid, a.gid))?;
            if let Some(h) = homes
                && let Ok(old) = fat.lookup(h, a.name)
            {
                copy_tree(fat, old, &mut *store, home, (a.uid, a.gid), 0, &mut files)?;
            }
        }
        store.sync()?;
        if files > 0 {
            println!("mount: {device}: copied {files} files from {SYSTEM_DIR}/home into the store; the originals stay where they were");
        }
        fat.sync()?;
        fat.rename(dir, STORE_NEW, dir, STORE)?;
        fat.sync()
    })();
    if let Err(e) = built {
        let _ = fat.remove(dir, STORE_NEW);
        let _ = fat.sync();
        return Err(e);
    }
    fat.lookup(dir, STORE)
}

fn open_store(fat: &mut dyn FileSystem, dir: Ino, homes: Option<Ino>, dev: &block::Handle, device: &str, read_only: bool) -> Option<Box<dyn FileSystem>> {
    if !read_only && fat.lookup(dir, STORE_NEW).is_ok() {
        println!("mount: {device}: removing an unfinished {SYSTEM_DIR}/{STORE_NEW}");
        let _ = fat.remove(dir, STORE_NEW);
        let _ = fat.sync();
    }
    let ino = match fat.lookup(dir, STORE) {
        Ok(ino) => ino,
        Err(Error::NotFound) if !read_only => match make_store(fat, dir, homes, dev, device) {
            Ok(ino) => ino,
            Err(e) => {
                println!("mount: {device}: no store could be made ({}), so only home folders are kept on the card", e.text());
                return None;
            }
        },
        Err(e) => {
            println!("mount: {device}: {SYSTEM_DIR}/{STORE}: {}", e.text());
            return None;
        }
    };
    let opened = fat.extents(ino).and_then(|ext| fs::bfs::Dev::new(dev.clone(), &ext)).and_then(|d| fs::bfs::mount(d, read_only));
    match opened {
        Ok(f) => Some(f),
        Err(e) => {
            println!("mount: {device}: {SYSTEM_DIR}/{STORE} could not be opened ({}); it is left as it is and only home folders are kept on the card", e.text());
            None
        }
    }
}

struct Dent {
    ino: Ino,
    parent: Id,
    name: String,
}

struct Mount {
    vol: usize,
    point: usize,
    fs: Box<dyn FileSystem>,
    dents: Vec<Option<Dent>>,
    by_ino: BTreeMap<Ino, usize>,
    block: u32,
    name: String,
    device: String,
    model: String,
    read_only: bool,
    system: bool,
    owner: Option<(u32, u32)>,
    exec: bool,
    union: bool,
}

impl Mount {
    fn root(&self) -> Id {
        self.vol << VOL_SHIFT
    }

    fn dent(&self, id: Id) -> Result<&Dent, Error> {
        self.dents.get(id & LOCAL).and_then(Option::as_ref).ok_or(Error::NotFound)
    }

    fn register(&mut self, ino: Ino, parent: Id, name: &str) -> Id {
        if let Some(&local) = self.by_ino.get(&ino)
            && let Some(Some(d)) = self.dents.get_mut(local)
        {
            d.parent = parent;
            if d.name != name {
                d.name = name.to_string();
            }
            return self.vol << VOL_SHIFT | local;
        }
        let local = self.dents.len();
        self.dents.push(Some(Dent { ino, parent, name: name.to_string() }));
        self.by_ino.insert(ino, local);
        self.vol << VOL_SHIFT | local
    }

    fn forget(&mut self, id: Id) {
        if let Some(slot) = self.dents.get_mut(id & LOCAL)
            && let Some(d) = slot.take()
        {
            self.by_ino.remove(&d.ino);
        }
    }

    fn writable(&self) -> Result<(), Error> {
        if self.read_only || self.fs.read_only() { Err(Error::ReadOnly) } else { Ok(()) }
    }

    fn sync(&mut self) -> Result<(), Error> {
        if self.union { Ok(()) } else { self.fs.sync() }
    }

    fn sync_now(&mut self) -> Result<(), Error> {
        self.fs.sync()
    }
}

pub struct Vfs {
    mounts: RefCell<Vec<Mount>>,
    next: Cell<usize>,
    system: RefCell<Option<System>>,
    store: Cell<Option<usize>>,
}

static VFS: Owned<Vfs> = Owned::new(Vfs { mounts: RefCell::new(Vec::new()), next: Cell::new(1), system: RefCell::new(None), store: Cell::new(None) });
static GENERATION: AtomicU64 = AtomicU64::new(0);
static PULLED: SpinLock<Vec<String>> = SpinLock::new(Vec::new());
static CHECKING: AtomicBool = AtomicBool::new(false);

pub fn take_pulled() -> Vec<String> {
    core::mem::take(&mut *PULLED.lock())
}

pub fn with<R>(f: impl FnOnce(&mut Vfs) -> R) -> Option<R> {
    let mut guard = VFS.take()?;
    Some(f(&mut guard))
}

pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

fn vol_of(id: Id) -> usize {
    id >> VOL_SHIFT
}

fn from_ramfs(n: &ramfs::Node) -> Node {
    let kind = match n.kind {
        ramfs::Kind::Dir(_) => Kind::Dir,
        ramfs::Kind::File(_) => Kind::File,
        ramfs::Kind::Link(_) => Kind::Link,
        ramfs::Kind::Null => Kind::Null,
    };
    let nlink = if kind == Kind::Dir { 2 } else { 1 };
    Node { name: n.name.clone(), parent: n.parent, kind, mode: n.mode, uid: n.uid, gid: n.gid, mtime: n.mtime, len: n.size() as u64, nlink }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && name.len() <= 255 && !name.contains('/')
}

impl Vfs {
    fn on<R>(&self, id: Id, f: impl FnOnce(&mut Mount) -> Result<R, Error>) -> Result<R, Error> {
        let vol = vol_of(id);
        let mut mounts = self.mounts.borrow_mut();
        let m = mounts.iter_mut().find(|m| m.vol == vol).ok_or(Error::NotFound)?;
        f(m)
    }

    fn translate(&self, id: usize) -> Id {
        self.mounts.borrow().iter().find(|m| m.point == id && !m.union).map_or(id, Mount::root)
    }

    fn is_point(&self, id: usize) -> bool {
        self.mounts.borrow().iter().any(|m| m.point == id && !m.union)
    }

    fn store_root(&self) -> Option<Id> {
        self.store.get().map(|v| v << VOL_SHIFT)
    }

    fn vol_at(&self, id: Id) -> usize {
        match self.store.get() {
            Some(v) if id == ROOT => v,
            _ => vol_of(id),
        }
    }

    pub fn persistent(&self) -> bool {
        self.store.get().is_some()
    }

    fn parent_of(&self, id: Id) -> Result<Id, Error> {
        if vol_of(id) == 0 {
            return ramfs::with(|fs| fs.node(id).map(|n| n.parent).ok_or(Error::NotFound)).unwrap_or(Err(Error::NotFound));
        }
        let point = self.on(id, |m| if id & LOCAL == 0 { Ok(Err(m.point)) } else { Ok(Ok(m.dent(id)?.parent)) })?;
        match point {
            Ok(p) => Ok(p),
            Err(point) => ramfs::with(|fs| fs.node(point).map(|n| n.parent).ok_or(Error::NotFound)).unwrap_or(Err(Error::NotFound)),
        }
    }

    pub fn node(&self, id: Id) -> Option<Node> {
        if vol_of(id) == 0 {
            return ramfs::with(|fs| fs.node(id).map(from_ramfs)).flatten();
        }
        let parent = self.parent_of(id).ok()?;
        self.on(id, |m| {
            let (ino, name) = if id & LOCAL == 0 {
                (m.fs.root(), m.name.clone())
            } else {
                let d = m.dent(id)?;
                (d.ino, d.name.clone())
            };
            let meta = m.fs.meta(ino)?;
            let ro = m.read_only || m.fs.read_only() || meta.read_only;
            let mode = match (meta.dir, ro) {
                (true, false) => 0o777,
                (true, true) => 0o555,
                (false, false) => 0o666,
                (false, true) => 0o444,
            };
            let (mode, uid, gid) = match (m.owner, meta.posix) {
                (_, Some(p)) => ((p.mode & 0o7777) as u16 & if ro { !0o222 } else { !0 }, p.uid, p.gid),
                (Some((uid, gid)), None) if m.exec => (if ro { 0o555 } else { 0o755 }, uid, gid),
                (Some((uid, gid)), None) => (mode & 0o700, uid, gid),
                (None, None) => (mode, 0, 0),
            };
            let kind = match meta.posix {
                _ if meta.dir => Kind::Dir,
                Some(p) if p.mode & fs::S_IFMT == fs::S_IFLNK => Kind::Link,
                _ => Kind::File,
            };
            let nlink = meta.posix.map_or(if meta.dir { 2 } else { 1 }, |p| p.nlink.max(1));
            Ok(Node { name, parent, kind, mode, uid, gid, mtime: meta.mtime, len: meta.size, nlink })
        })
        .ok()
    }

    fn ino(&self, m: &Mount, id: Id) -> Result<Ino, Error> {
        if id & LOCAL == 0 { Ok(m.fs.root()) } else { Ok(m.dent(id)?.ino) }
    }

    pub fn children(&self, dir: Id) -> Result<Vec<Id>, Error> {
        if vol_of(dir) == 0 {
            let kids = ramfs::with(|fs| fs.children(dir).map(<[usize]>::to_vec)).unwrap_or(Err(Error::NotFound))?;
            let mut out: Vec<Id> = kids.into_iter().map(|k| self.translate(k)).collect();
            if dir == ROOT
                && let Some(sr) = self.store_root()
            {
                let shadow: Vec<String> = ramfs::with(|fs| fs.children(ROOT).map(|k| k.iter().filter_map(|&c| fs.node(c).map(|n| n.name.clone())).collect())).and_then(Result::ok).unwrap_or_default();
                let extra = self.on(sr, |m| {
                    let list = m.fs.list(m.fs.root())?;
                    Ok(list.into_iter().filter(|(n, _)| !shadow.contains(n)).map(|(name, ino)| m.register(ino, ROOT, &name)).collect::<Vec<Id>>())
                });
                match extra {
                    Ok(e) => out.extend(e),
                    Err(e) => println!("vfs: the root of the card store could not be listed: {}", e.text()),
                }
            }
            return Ok(out);
        }
        self.on(dir, |m| {
            let ino = self.ino(m, dir)?;
            let list = m.fs.list(ino)?;
            Ok(list.into_iter().map(|(name, ino)| m.register(ino, dir, &name)).collect())
        })
    }

    pub fn lookup(&self, dir: Id, name: &str) -> Result<Id, Error> {
        match name {
            "" | "." => {
                if self.node(dir).ok_or(Error::NotFound)?.is_dir() {
                    return Ok(dir);
                }
                return Err(Error::NotDirectory);
            }
            ".." => return self.parent_of(dir),
            _ => {}
        }
        if vol_of(dir) == 0 {
            let found = ramfs::with(|fs| fs.lookup(dir, name)).unwrap_or(Err(Error::NotFound));
            return match (found, self.store_root()) {
                (Ok(id), _) => Ok(self.translate(id)),
                (Err(Error::NotFound), Some(sr)) if dir == ROOT => self.on(sr, |m| {
                    let found = m.fs.lookup(m.fs.root(), name)?;
                    Ok(m.register(found, ROOT, name))
                }),
                (Err(e), _) => Err(e),
            };
        }
        self.on(dir, |m| {
            let ino = self.ino(m, dir)?;
            let found = m.fs.lookup(ino, name)?;
            Ok(m.register(found, dir, name))
        })
    }

    pub fn resolve(&self, cwd: Id, path: &str) -> Result<Id, Error> {
        self.walk(cwd, path, true)
    }

    pub fn resolve_link(&self, cwd: Id, path: &str) -> Result<Id, Error> {
        self.walk(cwd, path, path.ends_with('/'))
    }

    fn walk(&self, cwd: Id, path: &str, follow_last: bool) -> Result<Id, Error> {
        let mut at = if path.starts_with('/') { ROOT } else { cwd };
        let mut todo: Vec<String> = path.split('/').filter(|p| !p.is_empty()).rev().map(String::from).collect();
        let mut hops = 0;
        while let Some(part) = todo.pop() {
            let next = self.lookup(at, &part)?;
            if (follow_last || !todo.is_empty()) && self.is_link(next) {
                hops += 1;
                if hops > MAX_HOPS {
                    return Err(Error::Loop);
                }
                let target = self.readlink(next)?;
                if target.starts_with('/') {
                    at = ROOT;
                }
                todo.extend(target.split('/').filter(|p| !p.is_empty()).rev().map(String::from));
                continue;
            }
            at = next;
        }
        if path.ends_with('/') && !self.node(at).is_some_and(|n| n.is_dir()) {
            return Err(Error::NotDirectory);
        }
        Ok(at)
    }

    pub fn is_link(&self, id: Id) -> bool {
        if vol_of(id) == 0 {
            return ramfs::with(|fs| fs.node(id).is_some_and(|n| matches!(n.kind, ramfs::Kind::Link(_)))).unwrap_or(false);
        }
        id & LOCAL != 0 && self.on(id, |m| Ok(m.fs.meta(m.dent(id)?.ino)?.posix.is_some_and(|p| p.mode & fs::S_IFMT == fs::S_IFLNK))).unwrap_or(false)
    }

    pub fn readlink(&self, id: Id) -> Result<String, Error> {
        if vol_of(id) == 0 {
            return ramfs::with(|fs| fs.readlink(id)).unwrap_or(Err(Error::NotFound));
        }
        self.on(id, |m| {
            let ino = self.ino(m, id)?;
            m.fs.readlink(ino)
        })
    }

    pub fn symlink(&self, parent: Id, name: &str, target: &str, uid: u32, gid: u32) -> Result<Id, Error> {
        if target.is_empty() || target.len() > ramfs::LINK_MAX {
            return Err(Error::InvalidName);
        }
        let store = parent == ROOT && self.store.get().is_some();
        if vol_of(parent) == 0 && !store {
            return ramfs::with(|fs| fs.symlink(parent, name, target, uid, gid)).unwrap_or(Err(Error::NotFound));
        }
        if !valid_name(name) {
            return Err(Error::InvalidName);
        }
        if self.lookup(parent, name).is_ok() {
            return Err(Error::Exists);
        }
        let on = if store { self.store_root().ok_or(Error::NotFound)? } else { parent };
        self.on(on, |m| {
            m.writable()?;
            let ino = self.ino(m, parent)?;
            let made = m.fs.symlink(ino, name, target, uid, gid)?;
            let id = m.register(made, parent, name);
            m.sync()?;
            Ok(id)
        })
    }

    pub fn link(&self, id: Id, parent: Id, name: &str) -> Result<Id, Error> {
        if !valid_name(name) {
            return Err(Error::InvalidName);
        }
        if self.node(id).ok_or(Error::NotFound)?.is_dir() {
            return Err(Error::Permission);
        }
        if self.lookup(parent, name).is_ok() {
            return Err(Error::Exists);
        }
        let store = parent == ROOT && self.store.get().is_some();
        let vol = if store { self.store.get().unwrap_or(0) } else { vol_of(parent) };
        if vol == 0 || vol_of(id) == 0 {
            return Err(if vol_of(id) == vol { Error::Unsupported } else { Error::CrossDevice });
        }
        if vol_of(id) != vol || id & LOCAL == 0 {
            return Err(Error::CrossDevice);
        }
        self.on(id, |m| {
            m.writable()?;
            let ino = self.ino(m, id)?;
            let dir = if store { m.fs.root() } else { self.ino(m, parent)? };
            m.fs.link(ino, dir, name)?;
            m.sync()?;
            Ok(())
        })?;
        Ok(id)
    }

    pub fn split<'a>(&self, cwd: Id, path: &'a str) -> Result<(Id, &'a str), Error> {
        let trimmed = path.trim_end_matches('/');
        let (dir, name) = match trimmed.rfind('/') {
            Some(i) => (&trimmed[..i.max(1)], &trimmed[i + 1..]),
            None => ("", trimmed),
        };
        let dir = if path.starts_with('/') && dir.is_empty() { "/" } else { dir };
        let parent = self.resolve(cwd, dir)?;
        if !self.node(parent).ok_or(Error::NotFound)?.is_dir() {
            return Err(Error::NotDirectory);
        }
        Ok((parent, name))
    }

    pub fn path(&self, id: Id) -> String {
        if vol_of(id) == 0 {
            return ramfs::with(|fs| fs.path(id)).unwrap_or_else(|| "/".to_string());
        }
        let mut parts = Vec::new();
        let point = self.on(id, |m| {
            let mut at = id;
            while at & LOCAL != 0 && parts.len() < MAX_DEPTH {
                let d = m.dent(at)?;
                parts.push(d.name.clone());
                at = d.parent;
            }
            Ok(m.point)
        });
        let Ok(point) = point else { return "/".to_string() };
        let mut out = ramfs::with(|fs| fs.path(point)).unwrap_or_default();
        for p in parts.iter().rev() {
            if !out.ends_with('/') {
                out.push('/');
            }
            out.push_str(p);
        }
        if out.is_empty() { "/".to_string() } else { out }
    }

    pub fn create(&self, parent: Id, name: &str, dir: bool, uid: u32, gid: u32) -> Result<Id, Error> {
        let store = parent == ROOT && self.store.get().is_some();
        if vol_of(parent) == 0 && !store {
            return ramfs::with(|fs| fs.create(parent, name, dir, uid, gid)).unwrap_or(Err(Error::NotFound));
        }
        if !valid_name(name) {
            return Err(Error::InvalidName);
        }
        if store && ramfs::with(|fs| fs.lookup(ROOT, name).is_ok()).unwrap_or(false) {
            return Err(Error::Exists);
        }
        let target = if store { self.store_root().ok_or(Error::NotFound)? } else { parent };
        self.on(target, |m| {
            m.writable()?;
            let ino = self.ino(m, parent)?;
            let mode = if dir { fs::S_IFDIR | 0o755 } else { fs::S_IFREG | 0o644 };
            let made = m.fs.create_node(ino, name, mode, uid, gid)?;
            let id = m.register(made, parent, name);
            m.sync()?;
            Ok(id)
        })
    }

    pub fn mkdir_all(&self, path: &str, uid: u32, gid: u32) -> Result<Id, Error> {
        let mut at = ROOT;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            at = match self.lookup(at, part) {
                Ok(id) if self.node(id).is_some_and(|n| n.is_dir()) => id,
                Ok(_) => return Err(Error::NotDirectory),
                Err(_) => self.create(at, part, true, uid, gid)?,
            };
        }
        Ok(at)
    }

    pub fn read(&self, id: Id) -> Result<Vec<u8>, Error> {
        if vol_of(id) == 0 {
            return ramfs::with(|fs| {
                let data = fs.read(id)?;
                let mut copy = Vec::new();
                copy.try_reserve(data.len()).map_err(|_| Error::NoSpace)?;
                copy.extend_from_slice(data);
                Ok(copy)
            })
            .unwrap_or(Err(Error::NotFound));
        }
        let n = self.node(id).ok_or(Error::NotFound)?;
        if n.is_dir() {
            return Err(Error::IsDirectory);
        }
        if n.len > MAX_READ {
            return Err(Error::TooBig);
        }
        let mut buf = Vec::new();
        buf.try_reserve(n.len as usize).map_err(|_| Error::NoSpace)?;
        buf.resize(n.len as usize, 0);
        let mut done = 0;
        while done < buf.len() {
            let got = self.read_at(id, done as u64, &mut buf[done..])?;
            if got == 0 {
                break;
            }
            done += got;
        }
        buf.truncate(done);
        Ok(buf)
    }

    pub fn read_at(&self, id: Id, offset: u64, buf: &mut [u8]) -> Result<usize, Error> {
        if vol_of(id) == 0 {
            return ramfs::with(|fs| {
                let data = fs.read(id)?;
                let start = (offset as usize).min(data.len());
                let n = (data.len() - start).min(buf.len());
                buf[..n].copy_from_slice(&data[start..start + n]);
                Ok(n)
            })
            .unwrap_or(Err(Error::NotFound));
        }
        self.on(id, |m| {
            let ino = self.ino(m, id)?;
            m.fs.read(ino, offset, buf)
        })
    }

    pub fn write(&self, id: Id, data: &[u8], append: bool) -> Result<(), Error> {
        if vol_of(id) == 0 {
            return ramfs::with(|fs| fs.write(id, data, append)).unwrap_or(Err(Error::NotFound));
        }
        let n = self.node(id).ok_or(Error::NotFound)?;
        if n.is_dir() {
            return Err(Error::IsDirectory);
        }
        let start = if append { n.len } else { 0 };
        self.on(id, |m| {
            m.writable()?;
            let ino = self.ino(m, id)?;
            if !append {
                m.fs.truncate(ino, 0)?;
            }
            let mut done = 0;
            while done < data.len() {
                let wrote = m.fs.write(ino, start + done as u64, &data[done..])?;
                if wrote == 0 {
                    return Err(Error::NoSpace);
                }
                done += wrote;
            }
            m.sync()
        })
    }

    pub fn write_at(&self, id: Id, offset: u64, data: &[u8]) -> Result<(), Error> {
        if vol_of(id) == 0 {
            return ramfs::with(|fs| {
                let mut all = fs.read(id)?.to_vec();
                let end = offset as usize + data.len();
                if all.len() < end {
                    all.try_reserve(end - all.len()).map_err(|_| Error::NoSpace)?;
                    all.resize(end, 0);
                }
                all[offset as usize..end].copy_from_slice(data);
                fs.write(id, &all, false)
            })
            .unwrap_or(Err(Error::NotFound));
        }
        self.on(id, |m| {
            m.writable()?;
            let ino = self.ino(m, id)?;
            let mut done = 0;
            while done < data.len() {
                let wrote = m.fs.write(ino, offset + done as u64, &data[done..])?;
                if wrote == 0 {
                    return Err(Error::NoSpace);
                }
                done += wrote;
            }
            Ok(())
        })
    }

    pub fn flush(&self, id: Id) -> Result<(), Error> {
        if vol_of(id) == 0 {
            return Ok(());
        }
        self.on(id, Mount::sync_now)
    }

    pub fn touch(&self, id: Id) {
        if vol_of(id) == 0 {
            ramfs::with(|fs| fs.touch(id));
            return;
        }
        let _ = self.on(id, |m| {
            m.writable()?;
            let ino = self.ino(m, id)?;
            m.fs.set_mtime(ino, clock::now())?;
            m.sync()
        });
    }

    pub fn set_mode(&self, id: Id, mode: u16) -> Result<(), Error> {
        if vol_of(id) == 0 {
            return ramfs::with(|fs| fs.set_mode(id, mode)).unwrap_or(Err(Error::NotFound));
        }
        self.on(id, |m| {
            let ino = self.ino(m, id)?;
            match m.fs.set_mode(ino, mode as u32 & 0o7777) {
                Err(Error::Unsupported) => Ok(()),
                r => r.and_then(|_| m.sync()),
            }
        })
    }

    pub fn set_owner(&self, id: Id, uid: u32, gid: u32) -> Result<(), Error> {
        if vol_of(id) == 0 {
            return ramfs::with(|fs| fs.set_owner(id, uid, gid)).ok_or(Error::NotFound);
        }
        self.on(id, |m| {
            let ino = self.ino(m, id)?;
            match m.fs.set_owner(ino, uid, gid) {
                Err(Error::Unsupported) => Ok(()),
                r => r.and_then(|_| m.sync()),
            }
        })
    }

    pub fn truncate(&self, id: Id, len: u64) -> Result<(), Error> {
        if vol_of(id) == 0 {
            let mut data = self.read(id)?;
            data.truncate(len as usize);
            return self.write(id, &data, false);
        }
        self.on(id, |m| {
            m.writable()?;
            let ino = self.ino(m, id)?;
            m.fs.truncate(ino, len)
        })
    }

    pub fn copy_data(&self, src: Id, dst: Id) -> Result<(), Error> {
        if vol_of(src) == 0 && vol_of(dst) == 0 {
            let data = self.read(src)?;
            return self.write(dst, &data, false);
        }
        self.truncate(dst, 0)?;
        let mut buf = Vec::new();
        buf.try_reserve(COPY_CHUNK).map_err(|_| Error::NoSpace)?;
        buf.resize(COPY_CHUNK, 0);
        let mut off = 0u64;
        loop {
            let n = self.read_at(src, off, &mut buf)?;
            if n == 0 {
                break;
            }
            if vol_of(dst) == 0 {
                self.write(dst, &buf[..n], true)?;
            } else {
                self.write_at(dst, off, &buf[..n])?;
            }
            off += n as u64;
            crate::power::watchdog_pet(crate::WATCHDOG_SECONDS);
        }
        self.flush(dst)
    }

    pub fn is_ancestor(&self, ancestor: Id, mut id: Id) -> bool {
        for _ in 0..MAX_DEPTH {
            if id == ancestor {
                return true;
            }
            if id == ROOT {
                return false;
            }
            match self.parent_of(id) {
                Ok(p) => id = p,
                Err(_) => return false,
            }
        }
        false
    }

    fn holds_mount(&self, id: Id) -> bool {
        let points: Vec<usize> = self.mounts.borrow().iter().filter(|m| !m.union).map(|m| m.point).collect();
        points.into_iter().any(|p| ramfs::with(|fs| fs.is_ancestor(id, p)).unwrap_or(true))
    }

    pub fn remove(&self, id: Id, recursive: bool) -> Result<(), Error> {
        if vol_of(id) == 0 {
            if id == ROOT || self.is_point(id) || self.holds_mount(id) {
                return Err(Error::Busy);
            }
            return ramfs::with(|fs| fs.remove(id, recursive)).unwrap_or(Err(Error::NotFound));
        }
        if id & LOCAL == 0 {
            return Err(Error::Busy);
        }
        let n = self.node(id).ok_or(Error::NotFound)?;
        if n.is_dir() {
            let kids = self.children(id)?;
            if !kids.is_empty() && !recursive {
                return Err(Error::NotEmpty);
            }
            for k in kids {
                self.remove(k, true)?;
            }
        }
        let parent = n.parent;
        self.on(id, |m| {
            m.writable()?;
            let dir = self.ino(m, parent)?;
            let name = m.dent(id)?.name.clone();
            m.fs.remove(dir, &name)?;
            m.forget(id);
            m.sync()
        })
    }

    pub fn rename(&self, id: Id, parent: Id, name: &str) -> Result<(), Error> {
        if vol_of(id) != self.vol_at(parent) {
            return Err(Error::CrossDevice);
        }
        if vol_of(id) == 0 {
            if self.is_point(id) || self.is_point(parent) {
                return Err(Error::Busy);
            }
            return ramfs::with(|fs| fs.rename(id, parent, name)).unwrap_or(Err(Error::NotFound));
        }
        if id & LOCAL == 0 {
            return Err(Error::Busy);
        }
        if !valid_name(name) || self.is_ancestor(id, parent) {
            return Err(Error::InvalidName);
        }
        let n = self.node(id).ok_or(Error::NotFound)?;
        if let Ok(existing) = self.lookup(parent, name)
            && existing != id
        {
            let replacing_dir = self.node(existing).is_some_and(|e| e.is_dir());
            if replacing_dir != n.is_dir() {
                return Err(if replacing_dir { Error::IsDirectory } else { Error::NotDirectory });
            }
            self.remove(existing, false)?;
        }
        self.on(id, |m| {
            m.writable()?;
            let from = self.ino(m, n.parent)?;
            let to = self.ino(m, parent)?;
            let old = m.dent(id)?.name.clone();
            if from == to && old == name {
                return Ok(());
            }
            match m.fs.rename(from, &old, to, name) {
                Ok(()) => {}
                Err(Error::Exists) if old.eq_ignore_ascii_case(name) && from == to => return Ok(()),
                Err(e) => return Err(e),
            }
            let ino = m.dent(id)?.ino;
            m.register(ino, parent, name);
            m.sync()
        })
    }

    pub fn usage(&self) -> (usize, usize, usize, usize) {
        ramfs::with(|fs| fs.usage()).unwrap_or((0, 0, 0, 0))
    }

    pub fn volume_of(&self, id: Id) -> Option<Id> {
        let vol = vol_of(id);
        (vol != 0).then_some(vol << VOL_SHIFT)
    }

    pub fn volumes(&self) -> Vec<Volume> {
        let mut out = Vec::new();
        let mut mounts = self.mounts.borrow_mut();
        for m in mounts.iter_mut() {
            let (total, free) = m.fs.usage().unwrap_or((0, 0));
            let path = ramfs::with(|fs| fs.path(m.point)).unwrap_or_default();
            out.push(Volume {
                id: m.root(),
                path,
                name: m.name.clone(),
                kind: m.fs.kind(),
                model: m.model.clone(),
                device: m.device.clone(),
                total,
                free,
                read_only: m.read_only || m.fs.read_only(),
                system: m.system,
                health: m.fs.health(),
                checked: m.fs.checked(),
            });
        }
        out
    }

    fn attach(&self, block_id: u32) {
        let Some(dev) = block::open(block_id) else { return };
        let info = dev.info.clone();
        let parts = part::scan(&dev);
        if parts.is_empty() {
            println!("mount: {}: no partitions found", info.name);
        }
        if info.system {
            self.attach_system(dev, &info, parts);
            return;
        }
        for p in parts {
            if p.kind == PartKind::Efi {
                continue;
            }
            let fs = match fs::mount_any(dev.clone(), p.start, p.blocks, info.read_only) {
                Ok(fs) => fs,
                Err(Error::Unsupported) => {
                    let what = match p.kind {
                        PartKind::Ntfs => "NTFS is not supported",
                        PartKind::Linux => "Linux file systems are not supported yet",
                        _ => "format not supported",
                    };
                    println!("mount: {} partition {}: {what}", info.name, p.index);
                    continue;
                }
                Err(e) => {
                    println!("mount: {} partition {}: {}", info.name, p.index, e.text());
                    continue;
                }
            };
            self.mount(fs, &info);
        }
    }

    fn attach_system(&self, dev: block::Handle, info: &block::Info, parts: Vec<part::Partition>) {
        let mut found = None;
        for p in parts {
            if found.is_some() || !matches!(p.kind, PartKind::Fat | PartKind::Exfat) {
                continue;
            }
            match fs::mount_any(dev.clone(), p.start, p.blocks, info.read_only) {
                Ok(fs) => found = Some(fs),
                Err(e) => println!("mount: {} partition {}: {}", info.name, p.index, e.text()),
            }
        }
        let Some(mut fs) = found else {
            println!("mount: {}: no FAT partition, so settings and home folders are not saved", info.name);
            return;
        };
        let read_only = info.read_only || fs.read_only();
        let root = fs.root();
        let dir = ensure_dir(&mut *fs, root, SYSTEM_DIR, read_only);
        let homes = dir.and_then(|d| ensure_dir(&mut *fs, d, "home", read_only).map(|h| (d, h)));
        if let Ok((dir, _)) = homes {
            load_accounts(&mut *fs, dir, &info.name);
        }
        let store = match &homes {
            Ok((d, h)) => open_store(&mut *fs, *d, Some(*h), &dev, &info.name, read_only),
            Err(_) => None,
        };
        if !read_only && let Err(e) = fs.sync() {
            println!("mount: {}: {}", info.name, e.text());
        }
        let size = fs.usage().map(|u| u.0).unwrap_or(info.bytes());
        let kind = fs.kind();
        let label = fs.label();
        let shared: Shared = Arc::new(Owned::new(fs));
        let (dir, homes) = match homes {
            Ok(found) => found,
            Err(e) => {
                println!("mount: {}: no {SYSTEM_DIR} folder ({}), so settings and home folders are not saved", info.name, e.text());
                return;
            }
        };
        *self.system.borrow_mut() = Some(System {
            fs: shared,
            dir,
            homes,
            info: info.clone(),
            label: label.trim().to_string(),
            bound: Vec::new(),
            block: info.id,
            read_only,
        });
        if let Some(st) = store {
            self.attach_store(st, info, read_only);
        }
        crate::ramfs::refresh_accounts();
        let kept = self.bind_homes();
        self.bind_packages();
        if self.persistent() {
            let (total, free) = self.on(self.store_root().unwrap_or(0), |m| m.fs.usage()).unwrap_or((0, 0));
            println!(
                "mount: {} ({kind}, {}{}) keeps every folder on the card: store {} with {} free; homes {}",
                info.name,
                human(size),
                if read_only { ", read-only" } else { "" },
                human(total),
                human(free),
                if kept.is_empty() { "none".to_string() } else { kept.join(", ") }
            );
        } else {
            println!(
                "mount: {} ({kind}, {}{}) keeps settings and {} on the card",
                info.name,
                human(size),
                if read_only { ", read-only" } else { "" },
                if kept.is_empty() { "no home folders".to_string() } else { kept.join(", ") }
            );
        }
        GENERATION.fetch_add(1, Ordering::AcqRel);
    }

    fn bind_packages(&self) {
        let (shared, dir, info, label, read_only) = {
            let sys = self.system.borrow();
            let Some(s) = sys.as_ref() else { return };
            (s.fs.clone(), s.dir, s.info.clone(), s.label.clone(), s.read_only)
        };
        let ino = {
            let Some(mut fs) = shared.take() else { return };
            let found = ensure_dir(&mut **fs, dir, "packages", read_only);
            if !read_only && found.is_ok() && let Err(e) = fs.sync() {
                println!("mount: {}: {}", info.name, e.text());
            }
            match found {
                Ok(ino) => ino,
                Err(e) => {
                    println!("mount: {}: no packages folder: {}", info.name, e.text());
                    return;
                }
            }
        };
        let point = ramfs::with(|r| r.mkdir_all(PACKAGES, 0, 0));
        let Some(Ok(point)) = point else { return };
        let sub = Box::new(Sub { fs: shared, root: ino });
        self.add_mount(sub, point, label, &info, true, Some((0, 0)), read_only);
        if let Some(m) = self.mounts.borrow_mut().last_mut() {
            m.exec = true;
        }
        GENERATION.fetch_add(1, Ordering::AcqRel);
    }

    fn attach_store(&self, st: Box<dyn FileSystem>, info: &block::Info, read_only: bool) {
        crate::ramfs::homes_in_memory(false);
        ramfs::with(|r| {
            for n in ["home", "root"] {
                if let Ok(id) = r.lookup(ROOT, n) {
                    let _ = r.remove(id, true);
                }
            }
        });
        let label = st.label();
        self.add_mount(st, ROOT, if label.trim().is_empty() { "Bramble".to_string() } else { label }, info, true, None, read_only);
        let vol = {
            let mut mounts = self.mounts.borrow_mut();
            let Some(m) = mounts.last_mut() else { return };
            m.union = true;
            m.vol
        };
        self.store.set(Some(vol));
        GENERATION.fetch_add(1, Ordering::AcqRel);
    }

    fn store_homes(&self, sr: Id) -> Vec<&'static str> {
        let mut kept = Vec::new();
        for a in crate::accounts::list() {
            if a.home == "/" {
                continue;
            }
            match self.on(sr, |m| store_path(&mut *m.fs, a.home, (a.uid, a.gid)).and_then(|(_, made)| if made { m.sync_now() } else { Ok(()) })) {
                Ok(()) => kept.push(a.home),
                Err(e) => println!("mount: home folder for {}: {}", a.name, e.text()),
            }
        }
        GENERATION.fetch_add(1, Ordering::AcqRel);
        kept
    }

    pub fn bind_homes(&self) -> Vec<&'static str> {
        if let Some(sr) = self.store_root() {
            return self.store_homes(sr);
        }
        let (shared, homes, info, label, read_only, bound) = {
            let sys = self.system.borrow();
            let Some(s) = sys.as_ref() else { return Vec::new() };
            (s.fs.clone(), s.homes, s.info.clone(), s.label.clone(), s.read_only, s.bound.clone())
        };
        let mut binds = Vec::new();
        {
            let Some(mut fs) = shared.take() else { return Vec::new() };
            for a in crate::accounts::list() {
                if a.home == "/" || bound.contains(&a.home) {
                    continue;
                }
                match ensure_dir(&mut **fs, homes, a.name, read_only) {
                    Ok(ino) => binds.push((a.home, a.uid, a.gid, ino)),
                    Err(e) => println!("mount: {}: home folder for {}: {}", info.name, a.name, e.text()),
                }
            }
            if !read_only && !binds.is_empty() && let Err(e) = fs.sync() {
                println!("mount: {}: {}", info.name, e.text());
            }
        }
        let mut kept = Vec::new();
        for (home, uid, gid, ino) in binds {
            let point = ramfs::with(|r| r.mkdir_all(home, 0, 0));
            let Some(Ok(point)) = point else { continue };
            let sub = Box::new(Sub { fs: shared.clone(), root: ino });
            self.add_mount(sub, point, label.clone(), &info, true, Some((uid, gid)), read_only);
            kept.push(home);
        }
        if let Some(s) = self.system.borrow_mut().as_mut() {
            s.bound.extend(kept.iter().copied());
        }
        if !kept.is_empty() {
            GENERATION.fetch_add(1, Ordering::AcqRel);
        }
        kept
    }

    #[allow(clippy::too_many_arguments)]
    fn add_mount(&self, fs: Box<dyn FileSystem>, point: usize, name: String, info: &block::Info, system: bool, owner: Option<(u32, u32)>, read_only: bool) {
        let vol = self.next.get();
        self.next.set(vol + 1);
        let mut m = Mount {
            vol,
            point,
            fs,
            dents: Vec::new(),
            by_ino: BTreeMap::new(),
            block: info.id,
            name,
            device: info.name.clone(),
            model: info.model.clone(),
            read_only,
            system,
            owner,
            exec: false,
            union: false,
        };
        let root = m.fs.root();
        m.dents.push(None);
        m.by_ino.insert(root, 0);
        self.mounts.borrow_mut().push(m);
    }

    pub fn can_save(&self) -> bool {
        self.system.borrow().as_ref().is_some_and(|s| !s.read_only)
    }

    pub fn load_saved(&self, name: &str, accept: impl Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
        let sys = self.system.borrow();
        let s = sys.as_ref()?;
        let mut fs = s.fs.take()?;
        for n in [name.to_string(), format!("{name}.new")] {
            if let Ok(ino) = fs.lookup(s.dir, &n)
                && let Ok(data) = read_whole(&mut **fs, ino)
                && accept(&data)
            {
                return Some(data);
            }
        }
        None
    }

    pub fn save(&self, name: &str, data: &[u8]) -> Result<(), Error> {
        let sys = self.system.borrow();
        let s = sys.as_ref().ok_or(Error::NotFound)?;
        if s.read_only {
            return Err(Error::ReadOnly);
        }
        let mut fs = s.fs.take().ok_or(Error::Busy)?;
        write_whole(&mut **fs, s.dir, name, data)
    }

    fn mount(&self, mut fs: Box<dyn FileSystem>, info: &block::Info) {
        let label = fs.label();
        let base: String = label.trim().chars().map(|c| if c == '/' || c.is_control() { '_' } else { c }).collect();
        let base = if base.is_empty() { "Untitled".to_string() } else { base };
        let point = ramfs::with(|r| {
            let parent = r.mkdir_all(VOLUMES, 0, 0)?;
            let mut name = base.clone();
            let mut n = 1;
            while r.lookup(parent, &name).is_ok() {
                name = format!("{base} {n}");
                n += 1;
            }
            let id = r.create(parent, &name, true, 0, 0)?;
            Ok::<_, Error>((id, name))
        });
        let Some(Ok((point, name))) = point else {
            println!("mount: {}: could not make a folder in {VOLUMES}", info.name);
            return;
        };
        let read_only = info.read_only || fs.read_only();
        let kind = fs.kind();
        let size = fs.usage().map(|u| u.0).unwrap_or(info.bytes());
        self.add_mount(fs, point, name.clone(), info, false, None, read_only);
        println!(
            "mount: {} ({kind}, {}{}) on {VOLUMES}/{name}",
            info.name,
            human(size),
            if read_only { ", read-only" } else { "" }
        );
        GENERATION.fetch_add(1, Ordering::AcqRel);
    }

    fn detach(&self, block_id: u32, quiet: bool) {
        let gone: Vec<Mount> = {
            let mut mounts = self.mounts.borrow_mut();
            let mut out = Vec::new();
            let mut i = 0;
            while i < mounts.len() {
                if mounts[i].block == block_id {
                    out.push(mounts.remove(i));
                } else {
                    i += 1;
                }
            }
            out
        };
        if self.system.borrow().as_ref().is_some_and(|s| s.block == block_id) {
            *self.system.borrow_mut() = None;
        }
        if gone.iter().any(|m| m.union) {
            self.store.set(None);
        }
        for mut m in gone {
            let _ = m.fs.sync();
            if !m.system {
                ramfs::with(|r| r.remove(m.point, true));
            }
            if !quiet {
                println!("mount: {VOLUMES}/{} removed without being ejected", m.name);
                let mut p = PULLED.lock();
                if p.len() < 8 {
                    p.push(m.name.clone());
                }
            }
            GENERATION.fetch_add(1, Ordering::AcqRel);
        }
    }

    pub fn first_aid(&self, id: Id) -> Result<String, String> {
        let vol = vol_of(id);
        let mut mounts = self.mounts.borrow_mut();
        let m = mounts.iter_mut().find(|m| m.vol == vol).ok_or_else(|| String::from("the volume is gone"))?;
        if m.system && !m.union {
            return Err(String::from("the system partition is checked when it starts"));
        }
        let name = m.name.clone();
        let r = m.fs.first_aid();
        GENERATION.fetch_add(1, Ordering::AcqRel);
        match &r {
            Ok(s) => println!("first aid: {name}: {s}"),
            Err(e) => println!("first aid: {name}: {e}"),
        }
        r
    }

    pub fn eject(&self, id: Id) -> Result<String, Error> {
        let vol = vol_of(id);
        let (block_id, name) = {
            let mounts = self.mounts.borrow();
            let m = mounts.iter().find(|m| m.vol == vol).ok_or(Error::NotFound)?;
            if m.system {
                return Err(Error::Busy);
            }
            (m.block, m.name.clone())
        };
        let mut failed = None;
        for m in self.mounts.borrow_mut().iter_mut().filter(|m| m.block == block_id) {
            if let Err(e) = m.fs.sync() {
                failed = Some(e);
            }
        }
        if let Some(h) = block::open(block_id) {
            let _ = h.flush();
        }
        if let Some(e) = failed {
            return Err(e);
        }
        self.detach(block_id, true);
        println!("mount: {name} ejected; it is safe to remove");
        Ok(name)
    }

    pub fn sync_all(&self) {
        for m in self.mounts.borrow_mut().iter_mut() {
            let _ = m.fs.sync();
        }
    }
}

pub fn sync_all() {
    with(|fs: &mut Vfs| fs.sync_all());
}

pub fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f32;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if u == 0 { format!("{bytes} bytes") } else { format!("{v:.1} {}", UNITS[u]) }
}

pub fn init() {
    ramfs::with(|r| {
        if let Ok(id) = r.mkdir_all(VOLUMES, 0, 0) {
            let _ = r.set_mode(id, 0o755);
        }
    });
}

pub fn poll() {
    let Some(v) = VFS.take() else { return };
    for e in block::take_events() {
        match e {
            block::Event::Added(id) => v.attach(id),
            block::Event::Removed(id) => v.detach(id, false),
        }
    }
    v.check();
}

pub fn checking() -> bool {
    CHECKING.load(Ordering::Relaxed)
}

impl Vfs {
    fn check(&self) {
        let mut more = false;
        if let Some(s) = self.system.borrow().as_ref()
            && let Some(mut fs) = s.fs.take()
        {
            more |= fs.background(CHECK_BUDGET_US);
        }
        for m in self.mounts.borrow_mut().iter_mut().filter(|m| !m.system || m.union) {
            more |= m.fs.background(CHECK_BUDGET_US);
        }
        if CHECKING.swap(more, Ordering::Relaxed) && !more {
            GENERATION.fetch_add(1, Ordering::AcqRel);
        }
    }
}
