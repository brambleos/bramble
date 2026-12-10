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
use crate::task::{self, Object};
use crate::{block, clock, notify, println, ramfs, timer};

pub type Id = usize;

mod overlay;

const VOL_SHIFT: u32 = 40;
const LOCAL: usize = (1 << VOL_SHIFT) - 1;
const MAX_READ: u64 = 256 << 20;
const MAX_DEPTH: usize = 4096;
const MAX_HOPS: usize = 40;
const COPY_CHUNK: usize = 1 << 20;
const CHECK_BUDGET_US: u64 = 2_000;
const SYNC_AFTER_US: u64 = 5_000_000;
const FLUSH_EVERY_US: u64 = 1_000_000;
const FLUSH_PAGES: usize = 64;
const MAX_SAVED: u64 = 1 << 20;
pub const VOLUMES: &str = "/Volumes";
pub const SYSTEM_DIR: &str = "bramble";
const SWAPFILE: &str = "swapfile";
const SWAPFILE_NEW: &str = "swapfile.new";
pub const PACKAGES: &str = "/Packages";
pub const DEVTOOLS: &str = "bramble-devtools.cpio";
const TOOLS_AT: &str = "/usr";
pub const STORE: &str = "system.bfs";
const STORE_NEW: &str = "system.bfs.new";
const HIDDEN: &str = ".bramble-unlinked";
const STORE_MAX: u64 = 4092 << 20;
const STORE_MIN: u64 = 32 << 20;
const STORE_SPARE: u64 = 48 << 20;
const RAM_FILE_MAX: u64 = 64 << 20;
const S_IFIFO: u32 = 0o010000;
const S_IFSOCK: u32 = 0o140000;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Dir,
    File,
    Link,
    Null,
    Fifo,
    Socket,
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
            Kind::Null | Kind::Fifo | Kind::Socket => 0,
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
type Placed<T> = Result<(block::Handle, Vec<(u64, u64)>, T), Error>;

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
    fn extents(&mut self, ino: Ino) -> Result<Vec<(u64, u64)>, Error> {
        self.fs.take().ok_or(Error::Busy)?.extents(ino)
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
    fn unlink_kept(&mut self, dir: Ino, name: &str) -> Result<bool, Error> {
        self.fs.take().ok_or(Error::Busy)?.unlink_kept(dir, name)
    }
    fn drop_kept(&mut self, ino: Ino) -> Result<(), Error> {
        self.fs.take().ok_or(Error::Busy)?.drop_kept(ino)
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

fn open_devtools(fat: &mut dyn FileSystem, root: Ino, dev: &block::Handle, device: &str) -> Option<Box<dyn FileSystem>> {
    let ino = fat.lookup(root, DEVTOOLS).ok()?;
    let size = fat.meta(ino).ok()?.size;
    let opened = fat.extents(ino).and_then(|ext| fs::bfs::Dev::new(dev.clone(), &ext)).and_then(|d| fs::cpio::mount(d, size, "Developer Tools"));
    match opened {
        Ok(tools) => Some(Box::new(tools)),
        Err(e) => {
            println!("mount: {device}: {DEVTOOLS} could not be read ({}), so there are no developer tools", e.text());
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
    made: bool,
    fstype: Option<&'static str>,
    dirty: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Top {
    Mount(Id),
    Bind(Id),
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

    fn writable(&mut self) -> Result<(), Error> {
        if self.read_only || self.fs.read_only() {
            return Err(Error::ReadOnly);
        }
        self.dirty.get_or_insert(timer::now());
        Ok(())
    }

    fn sync(&mut self) -> Result<(), Error> {
        if self.union { Ok(()) } else { self.fs.sync() }
    }

    fn move_aside(&mut self, id: Id, dir: Ino, name: &str) -> Result<(), Error> {
        let root = self.fs.root();
        let hide = match self.fs.lookup(root, HIDDEN) {
            Ok(ino) => ino,
            Err(Error::NotFound) => self.fs.create(root, HIDDEN, true)?,
            Err(e) => return Err(e),
        };
        let ino = self.dent(id)?.ino;
        let to = format!("{ino:x}-{}", clock::now());
        self.fs.rename(dir, name, hide, &to)?;
        let at = self.register(hide, self.root(), HIDDEN);
        self.register(ino, at, &to);
        Ok(())
    }

    fn sweep_aside(&mut self) {
        let root = self.fs.root();
        let Ok(hide) = self.fs.lookup(root, HIDDEN) else { return };
        for (name, _) in self.fs.list(hide).unwrap_or_default() {
            let _ = self.fs.remove(hide, &name);
        }
        let _ = self.fs.remove(root, HIDDEN);
        let _ = self.fs.sync();
    }

    fn sync_now(&mut self) -> Result<(), Error> {
        self.dirty = None;
        self.fs.sync()
    }
}

pub struct Vfs {
    mounts: RefCell<Vec<Mount>>,
    next: Cell<usize>,
    system: RefCell<Option<System>>,
    store: Cell<Option<usize>>,
    binds: RefCell<Vec<(Id, Id)>>,
}

static VFS: Owned<Vfs> = Owned::new(Vfs { mounts: RefCell::new(Vec::new()), next: Cell::new(1), system: RefCell::new(None), store: Cell::new(None), binds: RefCell::new(Vec::new()) });
static GENERATION: AtomicU64 = AtomicU64::new(0);
static PULLED: SpinLock<Vec<String>> = SpinLock::new(Vec::new());
static CHECKING: AtomicBool = AtomicBool::new(false);
static NEXT_FLUSH: AtomicU64 = AtomicU64::new(0);
static HELD: SpinLock<BTreeMap<Id, (u32, Option<Gone>)>> = SpinLock::new(BTreeMap::new());
static DROPS: SpinLock<Vec<(Id, Gone)>> = SpinLock::new(Vec::new());

#[derive(Clone, Copy, PartialEq, Debug)]
enum Gone {
    Kept,
    Moved,
}

pub fn hold(id: Id) {
    if vol_of(id) == 0 {
        ramfs::with(|fs| fs.hold(id));
        return;
    }
    HELD.lock().entry(id).or_insert((0, None)).0 += 1;
}

pub fn release(id: Id) {
    if vol_of(id) == 0 {
        ramfs::with(|fs| fs.release(id));
        return;
    }
    let gone = {
        let mut held = HELD.lock();
        match held.get_mut(&id) {
            Some(h) if h.0 > 1 => {
                h.0 -= 1;
                None
            }
            Some(_) => held.remove(&id).and_then(|h| h.1),
            None => None,
        }
    };
    if let Some(g) = gone {
        DROPS.lock().push((id, g));
        with(|v| v.drop_orphans());
    }
}

fn held(id: Id) -> bool {
    HELD.lock().get(&id).is_some_and(|h| h.0 > 0)
}

fn gone(id: Id) -> bool {
    HELD.lock().get(&id).is_some_and(|h| h.1.is_some())
}

fn orphaned(id: Id, how: Gone) {
    if let Some(h) = HELD.lock().get_mut(&id) {
        h.1 = Some(how);
    }
}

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

pub fn changed() {
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

pub fn inode(id: Id) -> Id {
    if vol_of(id) == 0 { ramfs::with(|fs| fs.real(id)).unwrap_or(id) } else { id }
}

fn vol_of(id: Id) -> usize {
    id >> VOL_SHIFT
}

fn cached(id: Id) -> Option<alloc::rc::Rc<Object>> {
    if !task::caching() {
        return None;
    }
    task::cached(inode(id))
}

fn from_ramfs(entry: &ramfs::Node, n: &ramfs::Node) -> Node {
    let kind = match n.kind {
        ramfs::Kind::Dir(_) => Kind::Dir,
        ramfs::Kind::File(_) | ramfs::Kind::Static(_) | ramfs::Kind::Hard(_) => Kind::File,
        ramfs::Kind::Link(_) => Kind::Link,
        ramfs::Kind::Null => Kind::Null,
        ramfs::Kind::Fifo => Kind::Fifo,
        ramfs::Kind::Socket => Kind::Socket,
    };
    let nlink = if kind == Kind::Dir { 2 } else if n.orphan { n.links } else { n.links.max(1) };
    Node { name: entry.name.clone(), parent: entry.parent, kind, mode: n.mode, uid: n.uid, gid: n.gid, mtime: n.mtime, len: n.size() as u64, nlink }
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

    fn step(&self, id: Id) -> Option<Top> {
        if let Some(m) = self.mounts.borrow().iter().rev().find(|m| m.point == id && !m.union) {
            return Some(Top::Mount(m.root()));
        }
        self.binds.borrow().iter().rev().find(|b| b.0 == id).map(|b| Top::Bind(b.1))
    }

    fn translate(&self, id: usize) -> Id {
        let mut at = id;
        for _ in 0..MAX_HOPS {
            match self.step(at) {
                Some(Top::Mount(next) | Top::Bind(next)) if next != at => at = next,
                _ => break,
            }
        }
        at
    }

    fn listed(&self, id: Id) -> Id {
        let mut at = id;
        for _ in 0..MAX_HOPS {
            match self.step(at) {
                Some(Top::Mount(next)) if next != at => at = next,
                _ => break,
            }
        }
        at
    }

    fn is_point(&self, id: usize) -> bool {
        self.mounts.borrow().iter().any(|m| m.point == id && !m.union) || self.binds.borrow().iter().any(|b| b.0 == id)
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
            Err(point) if vol_of(point) != 0 => self.parent_of(point),
            Err(point) => ramfs::with(|fs| fs.node(point).map(|n| n.parent).ok_or(Error::NotFound)).unwrap_or(Err(Error::NotFound)),
        }
    }

    pub fn node(&self, id: Id) -> Option<Node> {
        if vol_of(id) == 0 {
            return ramfs::with(|fs| fs.node(id).map(|n| from_ramfs(n, fs.node(fs.real(id)).unwrap_or(n)))).flatten();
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
                (Some((uid, gid)), None) => (mode & 0o700 | if meta.dir { 0 } else { 0o100 }, uid, gid),
                (None, None) => (mode, 0, 0),
            };
            let kind = match meta.posix {
                _ if meta.dir => Kind::Dir,
                Some(p) if p.mode & fs::S_IFMT == fs::S_IFLNK => Kind::Link,
                Some(p) if p.mode & fs::S_IFMT == S_IFIFO => Kind::Fifo,
                Some(p) if p.mode & fs::S_IFMT == S_IFSOCK => Kind::Socket,
                _ => Kind::File,
            };
            let nlink = if gone(id) { 0 } else { meta.posix.map_or(if meta.dir { 2 } else { 1 }, |p| p.nlink.max(1)) };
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
            let mut out: Vec<Id> = kids.into_iter().map(|k| self.listed(k)).collect();
            if dir == ROOT
                && let Some(sr) = self.store_root()
            {
                let shadow: Vec<String> = ramfs::with(|fs| fs.children(ROOT).map(|k| k.iter().filter_map(|&c| fs.node(c).map(|n| n.name.clone())).collect())).and_then(Result::ok).unwrap_or_default();
                let extra = self.on(sr, |m| {
                    let list = m.fs.list(m.fs.root())?;
                    Ok(list.into_iter().filter(|(n, _)| !shadow.contains(n)).map(|(name, ino)| m.register(ino, ROOT, &name)).collect::<Vec<Id>>())
                });
                match extra {
                    Ok(e) => out.extend(e.into_iter().map(|k| self.listed(k))),
                    Err(e) => println!("vfs: the root of the card store could not be listed: {}", e.text()),
                }
            }
            self.merge_below(dir, &mut out);
            return Ok(out);
        }
        let kids: Vec<Id> = self.on(dir, |m| {
            let ino = self.ino(m, dir)?;
            let list = m.fs.list(ino)?;
            Ok(list.into_iter().map(|(name, ino)| m.register(ino, dir, &name)).collect())
        })?;
        Ok(kids.into_iter().map(|k| self.listed(k)).collect())
    }

    pub fn lookup(&self, dir: Id, name: &str) -> Result<Id, Error> {
        let found = self.lookup_raw(dir, name)?;
        Ok(if matches!(name, "" | "." | "..") { found } else { self.translate(found) })
    }

    fn lookup_raw(&self, dir: Id, name: &str) -> Result<Id, Error> {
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
                (Ok(id), _) => Ok(id),
                (Err(Error::NotFound), Some(sr)) if dir == ROOT => self.on(sr, |m| {
                    let found = m.fs.lookup(m.fs.root(), name)?;
                    Ok(m.register(found, ROOT, name))
                }),
                (Err(Error::NotFound), _) => self.lookup_below(dir, name),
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

    pub fn resolve_under(&self, top: Id, cwd: Id, path: &str, follow: bool) -> Result<Id, Error> {
        self.walk_in(Some(top), cwd, path, follow || path.ends_with('/'))
    }

    fn walk(&self, cwd: Id, path: &str, follow_last: bool) -> Result<Id, Error> {
        self.walk_in(None, cwd, path, follow_last)
    }

    fn walk_in(&self, top: Option<Id>, cwd: Id, path: &str, follow_last: bool) -> Result<Id, Error> {
        let root = top.unwrap_or(ROOT);
        let mut at = if path.starts_with('/') { root } else { cwd };
        let mut todo: Vec<String> = path.split('/').filter(|p| !p.is_empty()).rev().map(String::from).collect();
        let mut hops = 0;
        while let Some(part) = todo.pop() {
            if part == ".." && top == Some(at) {
                continue;
            }
            let next = self.lookup(at, &part)?;
            if (follow_last || !todo.is_empty()) && self.is_link(next) {
                hops += 1;
                if hops > MAX_HOPS {
                    return Err(Error::Loop);
                }
                let target = self.readlink(next)?;
                if target.starts_with('/') {
                    at = root;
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
            return ramfs::with(|fs| fs.node(fs.real(id)).is_some_and(|n| matches!(n.kind, ramfs::Kind::Link(_)))).unwrap_or(false);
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
        self.made(self.symlink_quiet(parent, name, target, uid, gid), parent, name)
    }

    fn symlink_quiet(&self, parent: Id, name: &str, target: &str, uid: u32, gid: u32) -> Result<Id, Error> {
        if target.is_empty() || target.len() > ramfs::LINK_MAX {
            return Err(Error::InvalidName);
        }
        let store = parent == ROOT && self.store.get().is_some();
        if vol_of(parent) == 0 && !store {
            self.free_below(parent, name)?;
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
        let r = self.made(self.link_quiet(id, parent, name), parent, name);
        if r.is_ok() {
            notify::event(inode(id), notify::IN_ATTRIB, 0, "");
        }
        r
    }

    fn link_quiet(&self, id: Id, parent: Id, name: &str) -> Result<Id, Error> {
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
        if vol == 0 && vol_of(id) == 0 {
            return ramfs::with(|fs| fs.link(id, parent, name)).unwrap_or(Err(Error::NotFound)).map(|_| id);
        }
        if vol == 0 || vol_of(id) == 0 {
            return Err(Error::CrossDevice);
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
            while at & LOCAL != 0 && vol_of(at) == m.vol && parts.len() < MAX_DEPTH {
                let d = m.dent(at)?;
                parts.push(d.name.clone());
                at = d.parent;
            }
            Ok(if vol_of(at) == m.vol { m.point } else { at })
        });
        let Ok(point) = point else { return "/".to_string() };
        let mut out = if vol_of(point) == 0 { ramfs::with(|fs| fs.path(point)).unwrap_or_default() } else { self.path(point) };
        for p in parts.iter().rev() {
            if !out.ends_with('/') {
                out.push('/');
            }
            out.push_str(p);
        }
        if out.is_empty() { "/".to_string() } else { out }
    }

    pub fn create(&self, parent: Id, name: &str, dir: bool, uid: u32, gid: u32) -> Result<Id, Error> {
        self.made(self.create_quiet(parent, name, dir, uid, gid), parent, name)
    }

    fn create_quiet(&self, parent: Id, name: &str, dir: bool, uid: u32, gid: u32) -> Result<Id, Error> {
        let store = parent == ROOT && self.store.get().is_some();
        if vol_of(parent) == 0 && !store {
            self.free_below(parent, name)?;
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

    pub fn mknod(&self, parent: Id, name: &str, kind: Kind, mode: u16, uid: u32, gid: u32) -> Result<Id, Error> {
        self.made(self.mknod_quiet(parent, name, kind, mode, uid, gid), parent, name)
    }

    fn mknod_quiet(&self, parent: Id, name: &str, kind: Kind, mode: u16, uid: u32, gid: u32) -> Result<Id, Error> {
        let fifo = match kind {
            Kind::Fifo => true,
            Kind::Socket => false,
            _ => return Err(Error::Unsupported),
        };
        let store = parent == ROOT && self.store.get().is_some();
        if vol_of(parent) == 0 && !store {
            self.free_below(parent, name)?;
            return ramfs::with(|fs| fs.mknod(parent, name, fifo, mode, uid, gid)).unwrap_or(Err(Error::NotFound));
        }
        if !valid_name(name) {
            return Err(Error::InvalidName);
        }
        if self.lookup(parent, name).is_ok() {
            return Err(Error::Exists);
        }
        let target = if store { self.store_root().ok_or(Error::NotFound)? } else { parent };
        self.on(target, |m| {
            m.writable()?;
            let ino = self.ino(m, parent)?;
            let made = m.fs.create_node(ino, name, if fifo { S_IFIFO } else { S_IFSOCK } | (mode as u32 & 0o7777), uid, gid)?;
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
            let mut copy = ramfs::with(|fs| {
                let data = fs.read(id)?;
                let mut copy = Vec::new();
                copy.try_reserve(data.len()).map_err(|_| Error::NoSpace)?;
                copy.extend_from_slice(data);
                Ok(copy)
            })
            .unwrap_or(Err(Error::NotFound))?;
            if let Some(o) = cached(id) {
                o.overlay(0, &mut copy);
            }
            return Ok(copy);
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
        let n = if vol_of(id) == 0 {
            ramfs::with(|fs| {
                let data = fs.read(id)?;
                let start = (offset as usize).min(data.len());
                let n = (data.len() - start).min(buf.len());
                buf[..n].copy_from_slice(&data[start..start + n]);
                Ok(n)
            })
            .unwrap_or(Err(Error::NotFound))?
        } else {
            self.on(id, |m| {
                let ino = self.ino(m, id)?;
                m.fs.read(ino, offset, buf)
            })?
        };
        if let Some(o) = cached(id) {
            o.overlay(offset, &mut buf[..n]);
        }
        Ok(n)
    }

    pub fn write(&self, id: Id, data: &[u8], append: bool) -> Result<(), Error> {
        let r = self.write_quiet(id, data, append);
        let r = if append && data.is_empty() { r } else { self.told(r, id, notify::IN_MODIFY) };
        if append || !data.is_empty() { self.told(r, id, notify::IN_CLOSE_WRITE) } else { r }
    }

    fn write_quiet(&self, id: Id, data: &[u8], append: bool) -> Result<(), Error> {
        if crate::swap::holds(id) {
            return Err(Error::Busy);
        }
        let object = cached(id);
        if vol_of(id) == 0 {
            let start = if append { object.as_ref().map_or(0, |_| self.node(id).map_or(0, |n| n.len)) } else { 0 };
            ramfs::with(|fs| fs.write(id, data, append)).unwrap_or(Err(Error::NotFound))?;
            if let Some(o) = object {
                o.wrote(start, data);
                if !append {
                    o.resize(data.len() as u64);
                }
            }
            return Ok(());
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
        })?;
        if let Some(o) = object {
            o.wrote(start, data);
            if !append {
                o.resize(data.len() as u64);
            }
        }
        Ok(())
    }

    pub fn write_at(&self, id: Id, offset: u64, data: &[u8]) -> Result<(), Error> {
        self.told(self.write_at_quiet(id, offset, data), id, notify::IN_MODIFY)
    }

    fn write_at_quiet(&self, id: Id, offset: u64, data: &[u8]) -> Result<(), Error> {
        self.store_at(id, offset, data)?;
        if let Some(o) = cached(id) {
            o.wrote(offset, data);
        }
        Ok(())
    }

    pub fn store_at(&self, id: Id, offset: u64, data: &[u8]) -> Result<(), Error> {
        if crate::swap::holds(id) {
            return Err(Error::Busy);
        }
        if vol_of(id) == 0 {
            ramfs::with(|fs| {
                let mut all = fs.read(id)?.to_vec();
                let end = offset as usize + data.len();
                if all.len() < end {
                    all.try_reserve(end - all.len()).map_err(|_| Error::NoSpace)?;
                    all.resize(end, 0);
                }
                all[offset as usize..end].copy_from_slice(data);
                fs.write(id, &all, false)
            })
            .unwrap_or(Err(Error::NotFound))?;
        } else {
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
            })?;
        }
        Ok(())
    }

    pub fn flush(&self, id: Id) -> Result<(), Error> {
        match self.store_root() {
            Some(sr) if id == ROOT => self.on(sr, Mount::sync_now),
            _ if vol_of(id) == 0 => Ok(()),
            _ => self.on(id, Mount::sync_now),
        }
    }

    pub fn touch(&self, id: Id) {
        self.touch_quiet(id);
        self.tell(id, notify::IN_ATTRIB);
    }

    fn touch_quiet(&self, id: Id) {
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

    /// Set the modification time of a node to a given moment. Unlike `touch`, a failure here is
    /// reported, because the caller is restoring a timestamp it was told to restore and has to say
    /// so when it could not.
    pub fn set_mtime(&self, id: Id, when: u64) -> Result<(), Error> {
        self.told(self.set_mtime_quiet(id, when), id, notify::IN_ATTRIB)
    }

    fn set_mtime_quiet(&self, id: Id, when: u64) -> Result<(), Error> {
        if vol_of(id) == 0 {
            return ramfs::with(|fs| {
                fs.set_mtime(id, when);
                Ok(())
            })
            .unwrap_or(Err(Error::NotFound));
        }
        self.on(id, |m| {
            m.writable()?;
            let ino = self.ino(m, id)?;
            m.fs.set_mtime(ino, when)?;
            m.sync()
        })
    }

    /// Total and usable bytes of the volume a node lives on, for statfs(2). The RAM root reports the
    /// quota it is written against; a card reports whatever its driver says. A volume that cannot
    /// answer gets zeroes rather than an error, since the caller is asking out of curiosity.
    pub fn space(&self, id: Id) -> (u64, u64) {
        if vol_of(id) == 0 {
            let (used, quota, _, _) = ramfs::with(|fs| fs.usage()).unwrap_or((0, 0, 0, 0));
            return (quota as u64, (quota - used) as u64);
        }
        let mut out = (0, 0);
        let _ = self.on(id, |m| {
            if let Ok((total, free)) = m.fs.usage() {
                out = (total, free);
            }
            Ok(())
        });
        out
    }

    pub fn set_mode(&self, id: Id, mode: u16) -> Result<(), Error> {
        self.told(self.set_mode_quiet(id, mode), id, notify::IN_ATTRIB)
    }

    fn set_mode_quiet(&self, id: Id, mode: u16) -> Result<(), Error> {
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
        self.told(self.set_owner_quiet(id, uid, gid), id, notify::IN_ATTRIB)
    }

    fn set_owner_quiet(&self, id: Id, uid: u32, gid: u32) -> Result<(), Error> {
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
        self.told(self.truncate_quiet(id, len), id, notify::IN_MODIFY)
    }

    fn truncate_quiet(&self, id: Id, len: u64) -> Result<(), Error> {
        if crate::swap::holds(id) {
            return Err(Error::Busy);
        }
        if vol_of(id) == 0 {
            let mut data = self.read(id)?;
            if len as usize > data.len() {
                if len > RAM_FILE_MAX {
                    return Err(Error::TooBig);
                }
                data.try_reserve(len as usize - data.len()).map_err(|_| Error::NoSpace)?;
            }
            data.resize(len as usize, 0);
            return self.write_quiet(id, &data, false);
        }
        self.on(id, |m| {
            m.writable()?;
            let ino = self.ino(m, id)?;
            m.fs.truncate(ino, len)
        })?;
        if let Some(o) = cached(id) {
            o.resize(len);
        }
        Ok(())
    }

    pub fn copy_data(&self, src: Id, dst: Id) -> Result<(), Error> {
        let r = self.told(self.copy_quiet(src, dst), dst, notify::IN_MODIFY);
        self.told(r, dst, notify::IN_CLOSE_WRITE)
    }

    fn copy_quiet(&self, src: Id, dst: Id) -> Result<(), Error> {
        if vol_of(src) == 0 && vol_of(dst) == 0 {
            let data = self.read(src)?;
            return self.write_quiet(dst, &data, false);
        }
        self.truncate_quiet(dst, 0)?;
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
                self.write_quiet(dst, &buf[..n], true)?;
            } else {
                self.write_at_quiet(dst, off, &buf[..n])?;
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
        let mut points: Vec<usize> = self.mounts.borrow().iter().filter(|m| !m.union).map(|m| m.point).collect();
        points.extend(self.binds.borrow().iter().map(|b| b.0));
        points.into_iter().any(|p| if vol_of(p) == 0 && vol_of(id) == 0 { ramfs::with(|fs| fs.is_ancestor(id, p)).unwrap_or(true) } else { self.is_ancestor(id, p) })
    }

    fn sealed(&self, id: Id) -> bool {
        let Some(n) = self.node(id) else { return false };
        let dirs: alloc::vec::Vec<Id> = ["/Applications", "/System/Applications"].iter().filter_map(|p| self.resolve(ROOT, p).ok()).collect();
        if n.is_dir() {
            return dirs.iter().any(|&d| self.is_ancestor(id, d) && self.children(d).unwrap_or_default().into_iter().any(|k| self.sealed_app(k)));
        }
        dirs.contains(&n.parent) && self.sealed_app(id)
    }

    fn sealed_app(&self, id: Id) -> bool {
        if !self.node(id).is_some_and(|n| n.name.ends_with(".app") && !n.is_dir()) {
            return false;
        }
        let mut head = alloc::vec![0u8; 96];
        if self.read_at(id, 0, &mut head).ok() != Some(96) {
            return false;
        }
        let word = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]) as usize;
        let (at, len) = (word(44), word(48));
        if len == 0 || len > crate::app::MANIFEST_MAX as usize || at < 96 {
            return false;
        }
        let mut file = alloc::vec![0u8; at + len];
        if self.read_at(id, 0, &mut file).ok() != Some(at + len) {
            return false;
        }
        crate::app::manifest_value(&file, "removable").is_some_and(|v| v == "no")
    }

    pub fn remove(&self, id: Id, recursive: bool) -> Result<(), Error> {
        let Some(n) = notify::active().then(|| self.node(id)).flatten() else { return self.remove_quiet(id, recursive) };
        let (own, inside) = (inode(id), self.inside(id, &n));
        let heir = (vol_of(id) == 0 && !n.is_dir() && n.nlink > 1 && own == id).then(|| ramfs::with(|fs| fs.heir(id))).flatten().flatten();
        let r = self.remove_quiet(id, recursive);
        if r.is_ok() {
            self.removed(own, &n, inside, heir);
        }
        r
    }

    fn remove_quiet(&self, id: Id, recursive: bool) -> Result<(), Error> {
        if self.sealed(id) {
            return Err(Error::Permission);
        }
        if crate::swap::holds(id) {
            return Err(Error::Busy);
        }
        if vol_of(id) == 0 {
            if id == ROOT || self.is_point(id) || self.holds_mount(id) {
                return Err(Error::Busy);
            }
            if self.fixed(id) {
                return Err(Error::ReadOnly);
            }
            ramfs::with(|fs| fs.remove(id, recursive)).unwrap_or(Err(Error::NotFound))?;
            self.prune();
            return Ok(());
        }
        if id & LOCAL == 0 || self.is_point(id) || (self.node(id).is_some_and(|n| n.is_dir()) && self.holds_mount(id)) {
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
            if !n.is_dir() && held(id) {
                match m.fs.unlink_kept(dir, &name) {
                    Ok(kept) => {
                        if kept {
                            orphaned(id, Gone::Kept);
                        }
                        return m.sync();
                    }
                    Err(Error::Unsupported) if !m.system && matches!(m.fs.kind(), "vfat" | "exfat") => {
                        m.move_aside(id, dir, &name)?;
                        orphaned(id, Gone::Moved);
                        return m.sync();
                    }
                    Err(Error::Unsupported) => {}
                    Err(e) => return Err(e),
                }
            }
            m.fs.remove(dir, &name)?;
            if n.is_dir() || n.nlink <= 1 {
                m.forget(id);
            }
            m.sync()
        })?;
        self.prune();
        Ok(())
    }

    fn drop_orphans(&self) {
        let list = core::mem::take(&mut *DROPS.lock());
        for (id, how) in list {
            let _ = self.on(id, |m| {
                let ino = m.dent(id)?.ino;
                let r = match how {
                    Gone::Kept => m.fs.drop_kept(ino),
                    Gone::Moved => {
                        let d = m.dent(id)?;
                        let (name, hide) = (d.name.clone(), m.dent(d.parent).map(|h| h.ino));
                        let hide = hide?;
                        let r = m.fs.remove(hide, &name);
                        let root = m.fs.root();
                        let _ = m.fs.remove(root, HIDDEN);
                        r
                    }
                };
                m.forget(id);
                r.and_then(|_| m.sync())
            });
        }
    }

    fn prune(&self) {
        if task::caching() {
            task::prune_files(|id| self.node(id).is_some_and(|n| !n.is_dir()));
        }
    }

    pub fn rename(&self, id: Id, parent: Id, name: &str) -> Result<(), Error> {
        let before = notify::active().then(|| (self.node(id), self.lookup(parent, name).ok().filter(|&t| inode(t) != inode(id)).and_then(|t| self.node(t).map(|n| (inode(t), n)))));
        let r = self.rename_quiet(id, parent, name);
        if r.is_ok()
            && let Some((Some(n), replaced)) = before
        {
            self.moved(id, &n, parent, name, replaced);
        }
        r
    }

    fn rename_quiet(&self, id: Id, parent: Id, name: &str) -> Result<(), Error> {
        if self.sealed(id) || self.lookup(parent, name).is_ok_and(|t| t != id && self.sealed(t)) {
            return Err(Error::Permission);
        }
        if self.fixed(id) || self.lookup(parent, name).is_ok_and(|t| t != id && overlay::below(t).is_some()) {
            return Err(Error::ReadOnly);
        }
        if crate::swap::holds(id) || self.lookup(parent, name).is_ok_and(crate::swap::holds) {
            return Err(Error::Busy);
        }
        if vol_of(id) != self.vol_at(parent) {
            return Err(Error::CrossDevice);
        }
        if vol_of(id) == 0 {
            if self.is_point(id) || self.is_point(parent) {
                return Err(Error::Busy);
            }
            ramfs::with(|fs| fs.rename(id, parent, name)).unwrap_or(Err(Error::NotFound))?;
            self.prune();
            return Ok(());
        }
        if id & LOCAL == 0 || self.is_point(id) || self.is_point(parent) {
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
            self.remove_quiet(existing, false)?;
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
        let mut points = Vec::new();
        let mut mounts = self.mounts.borrow_mut();
        for m in mounts.iter_mut() {
            let (total, free) = m.fs.usage().unwrap_or((0, 0));
            let path = if vol_of(m.point) == 0 { ramfs::with(|fs| fs.path(m.point)).unwrap_or_default() } else { String::new() };
            points.push(m.point);
            out.push(Volume {
                id: m.root(),
                path,
                name: m.name.clone(),
                kind: m.fstype.unwrap_or(m.fs.kind()),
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
        drop(mounts);
        for (v, point) in out.iter_mut().zip(points) {
            if vol_of(point) != 0 {
                v.path = self.path(point);
            }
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
                        PartKind::Ext => "it uses ext features Bramble cannot read",
                        PartKind::Linux => "only the ext2, ext3 and ext4 Linux file systems are supported",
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
            if let Ok(ino) = fs.lookup(dir, crate::accounts::SUDOERS)
                && let Ok(Ok(text)) = read_whole(&mut *fs, ino).map(String::from_utf8)
            {
                let n = crate::accounts::load_sudoers(&text);
                println!("mount: {}: {n} sudo users from {SYSTEM_DIR}/{}", info.name, crate::accounts::SUDOERS);
            }
        }
        let store = match &homes {
            Ok((d, h)) => open_store(&mut *fs, *d, Some(*h), &dev, &info.name, read_only),
            Err(_) => None,
        };
        let devtools = open_devtools(&mut *fs, root, &dev, &info.name);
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
        if let Some(tools) = devtools {
            self.bind_devtools(tools, info);
        }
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

    fn bind_devtools(&self, fs: Box<dyn FileSystem>, info: &block::Info) {
        let Some(Ok(point)) = ramfs::with(|r| r.mkdir_all(TOOLS_AT, 0, 0)) else { return };
        let label = fs.label();
        self.add_mount(fs, point, label, info, true, Some((0, 0)), true);
        let Some(vol) = self.mounts.borrow_mut().last_mut().map(|m| {
            m.exec = true;
            m.union = true;
            m.vol
        }) else {
            return;
        };
        let dirs = self.lay(point, vol);
        println!("mount: {}: the developer tools in {DEVTOOLS} are in {TOOLS_AT}, read-only under a layer in memory that takes packages ({dirs} folders)", info.name);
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
            made: false,
            fstype: None,
            dirty: None,
        };
        let root = m.fs.root();
        m.dents.push(None);
        m.by_ino.insert(root, 0);
        if !system && !read_only && matches!(m.fs.kind(), "vfat" | "exfat") {
            m.sweep_aside();
        }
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

    pub fn swap_extents(&self, id: Id) -> Placed<u64> {
        if vol_of(id) == 0 {
            return Err(Error::Unsupported);
        }
        let n = self.node(id).ok_or(Error::NotFound)?;
        if n.is_dir() {
            return Err(Error::IsDirectory);
        }
        let (block, ext) = self.on(id, |m| {
            m.writable()?;
            m.sync_now()?;
            let ino = self.ino(m, id)?;
            Ok((m.block, m.fs.extents(ino)?))
        })?;
        let dev = block::open(block).ok_or(Error::Unsupported)?;
        Ok((dev, ext, n.len))
    }

    pub fn system_swap(&self, bytes: u64, exact: bool, fresh: bool, smallest: u64) -> Placed<String> {
        let sys = self.system.borrow();
        let s = sys.as_ref().ok_or(Error::NotFound)?;
        if s.read_only {
            return Err(Error::ReadOnly);
        }
        let dev = block::open(s.block).ok_or(Error::Gone)?;
        let mut fs = s.fs.take().ok_or(Error::Busy)?;
        let _ = fs.remove(s.dir, SWAPFILE_NEW);
        let found = fs.lookup(s.dir, SWAPFILE).ok().filter(|&i| !fresh && fs.meta(i).is_ok_and(|m| if exact { m.size == bytes } else { m.size >= smallest }));
        let ino = match found {
            Some(ino) => ino,
            None => {
                match fs.remove(s.dir, SWAPFILE) {
                    Ok(()) | Err(Error::NotFound) => {}
                    Err(e) => return Err(e),
                }
                let free = fs.usage()?.1;
                let size = bytes.min(free / 4) & !((1 << 20) - 1);
                if size < smallest {
                    return Err(Error::NoSpace);
                }
                println!("swap: making {SYSTEM_DIR}/{SWAPFILE} ({})", human(size));
                let ino = fs.reserve(s.dir, SWAPFILE_NEW, size)?;
                let head = crate::swap::header(size / crate::swap::PAGE, "bramble");
                let r = fs.write(ino, 0, &head).and_then(|_| fs.sync()).and_then(|_| fs.rename(s.dir, SWAPFILE_NEW, s.dir, SWAPFILE)).and_then(|_| fs.sync());
                if let Err(e) = r {
                    let _ = fs.remove(s.dir, SWAPFILE_NEW);
                    return Err(e);
                }
                fs.lookup(s.dir, SWAPFILE)?
            }
        };
        let ext = fs.extents(ino)?;
        Ok((dev, ext, format!("{}:{SYSTEM_DIR}/{SWAPFILE}", s.info.name)))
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

    pub fn boot_files<R>(&self, f: impl FnOnce(&mut dyn FileSystem, Ino, bool) -> R) -> Option<R> {
        let sys = self.system.borrow();
        let s = sys.as_ref()?;
        let mut fs = s.fs.take()?;
        let root = fs.root();
        Some(f(&mut **fs, root, s.read_only))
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
        if let Some(m) = self.mounts.borrow_mut().last_mut() {
            m.made = true;
        }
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
        if gone.iter().any(|m| Some(m.vol) == self.store.get()) {
            self.store.set(None);
        }
        for mut m in gone {
            let vol = m.vol;
            overlay::forget(vol);
            notify::unmount(|id| vol_of(id) == vol);
            let _ = m.fs.sync();
            if m.made {
                ramfs::with(|r| r.remove(m.point, true));
            }
            if !quiet && !(cfg!(feature = "sim") && m.name == "SHARED") {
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
        if m.system && Some(m.vol) != self.store.get() {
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
            if m.system || crate::swap::uses_block(m.block) {
                return Err(Error::Busy);
            }
            (m.block, m.name.clone())
        };
        let vols: Vec<usize> = self.mounts.borrow().iter().filter(|m| m.block == block_id).map(|m| m.vol).collect();
        let mut failed = (!self.flush_volumes(|v| vols.contains(&v))).then_some(Error::Io);
        for m in self.mounts.borrow_mut().iter_mut().filter(|m| m.block == block_id) {
            if let Err(e) = m.sync_now() {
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

    pub fn mount_network(&self, fs: Box<dyn FileSystem>, name: &str, device: &str, model: &str, block: u32, read_only: bool) -> Result<String, Error> {
        let base: String = name.trim().chars().map(|c| if c == '/' || c.is_control() { '_' } else { c }).collect();
        let base = if base.is_empty() { "Untitled".to_string() } else { base };
        let (point, name) = ramfs::with(|r| {
            let parent = r.mkdir_all(VOLUMES, 0, 0)?;
            let mut name = base.clone();
            let mut n = 1;
            while r.lookup(parent, &name).is_ok() {
                name = format!("{base} {n}");
                n += 1;
            }
            let id = r.create(parent, &name, true, 0, 0)?;
            Ok::<_, Error>((id, name))
        })
        .ok_or(Error::Busy)??;
        let info = block::Info { id: block, name: device.to_string(), model: model.to_string(), removable: true, system: false, block_size: 512, blocks: 0, read_only };
        self.add_mount(fs, point, name.clone(), &info, false, None, read_only);
        if let Some(m) = self.mounts.borrow_mut().last_mut() {
            m.made = true;
        }
        GENERATION.fetch_add(1, Ordering::AcqRel);
        Ok(format!("{VOLUMES}/{name}"))
    }

    pub fn eject_block(&self, block: u32) -> Result<String, Error> {
        let id = self.mounts.borrow().iter().find(|m| m.block == block && !m.system).map(Mount::root).ok_or(Error::NotFound)?;
        self.eject(id)
    }

    pub fn sync_all(&self) {
        let _ = self.sync_everything();
    }

    pub fn sync_everything(&self) -> Result<(), Error> {
        let mut r = if task::flush_files(|_| true, &mut |id, at, data| self.store_at(id, at, data).is_ok()) { Ok(()) } else { Err(Error::Io) };
        for m in self.mounts.borrow_mut().iter_mut() {
            if let Err(e) = m.sync_now() {
                r = r.and(Err(e));
            }
        }
        if let Some(s) = self.system.borrow().as_ref()
            && !s.read_only
            && let Some(mut fs) = s.fs.take()
            && let Err(e) = fs.sync()
        {
            r = r.and(Err(e));
        }
        r
    }

    fn flush_volumes(&self, pick: impl Fn(usize) -> bool) -> bool {
        task::flush_files(|id| pick(vol_of(id)), &mut |id, at, data| self.store_at(id, at, data).is_ok())
    }

    fn writeback(&self) {
        let now = timer::now();
        if now < NEXT_FLUSH.load(Ordering::Relaxed) {
            return;
        }
        let more = task::flush_due(FLUSH_PAGES, |id| vol_of(id) != 0, &mut |id, at, data| self.store_at(id, at, data).is_ok());
        NEXT_FLUSH.store(if more { now } else { now + timer::us_to_ticks(FLUSH_EVERY_US) }, Ordering::Relaxed);
    }

    pub fn mount_on(&self, fs: Box<dyn FileSystem>, point: Id, info: &block::Info, read_only: bool, fstype: Option<&'static str>) -> Result<Id, Error> {
        if point == ROOT {
            return Err(Error::Busy);
        }
        let node = self.node(point).ok_or(Error::NotFound)?;
        if !node.is_dir() {
            return Err(Error::NotDirectory);
        }
        let name = if node.name.is_empty() { String::from("/") } else { node.name };
        self.add_mount(fs, point, name, info, false, None, read_only);
        let root = {
            let mut mounts = self.mounts.borrow_mut();
            let m = mounts.last_mut().ok_or(Error::NotFound)?;
            m.fstype = fstype;
            m.root()
        };
        GENERATION.fetch_add(1, Ordering::AcqRel);
        Ok(root)
    }

    pub fn bind(&self, point: Id, source: Id) -> Result<(), Error> {
        let (a, b) = (self.node(point).ok_or(Error::NotFound)?, self.node(source).ok_or(Error::NotFound)?);
        if point == ROOT {
            return Err(Error::Busy);
        }
        if a.is_dir() != b.is_dir() {
            return Err(Error::NotDirectory);
        }
        self.binds.borrow_mut().push((point, source));
        GENERATION.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    pub fn top_at(&self, cwd: Id, path: &str, follow: bool) -> Result<Option<Top>, Error> {
        let (parent, name) = self.split(cwd, path)?;
        if name.is_empty() || name == "." || name == ".." {
            let id = self.resolve(cwd, path)?;
            return Ok((vol_of(id) != 0 && id & LOCAL == 0 && Some(vol_of(id)) != self.store.get()).then_some(Top::Mount(id)));
        }
        let raw = self.lookup_raw(parent, name)?;
        if follow && self.is_link(raw) {
            let id = self.resolve(cwd, path)?;
            return Ok((vol_of(id) != 0 && id & LOCAL == 0 && Some(vol_of(id)) != self.store.get()).then_some(Top::Mount(id)));
        }
        let mut top = None;
        let mut at = raw;
        for _ in 0..MAX_HOPS {
            match self.step(at) {
                Some(Top::Mount(next)) if next != at => {
                    top = Some(Top::Mount(next));
                    at = next;
                }
                Some(Top::Bind(next)) => {
                    top = Some(Top::Bind(at));
                    if next == at {
                        break;
                    }
                    at = next;
                }
                _ => break,
            }
        }
        Ok(top)
    }

    pub fn is_system(&self, root: Id) -> Option<bool> {
        self.mounts.borrow().iter().find(|m| m.root() == root && !m.union).map(|m| m.system)
    }

    pub fn block_in_use(&self, block: u32) -> bool {
        self.mounts.borrow().iter().any(|m| m.block == block) || self.system.borrow().as_ref().is_some_and(|s| s.block == block)
    }

    pub fn unbind(&self, point: Id) -> Result<(), Error> {
        let mut binds = self.binds.borrow_mut();
        let at = binds.iter().rposition(|b| b.0 == point).ok_or(Error::NotFound)?;
        binds.remove(at);
        drop(binds);
        GENERATION.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    pub fn unmount(&self, root: Id, lazy: bool) -> Result<String, Error> {
        let vol = vol_of(root);
        let (made, system) = {
            let mounts = self.mounts.borrow();
            let m = mounts.iter().find(|m| m.vol == vol && !m.union).ok_or(Error::NotFound)?;
            (m.made && vol_of(m.point) == 0, m.system)
        };
        if system || crate::swap::files().into_iter().any(|f| vol_of(f) == vol) {
            return Err(Error::Busy);
        }
        let inner: Vec<Id> = self.mounts.borrow().iter().filter(|m| m.vol != vol && !m.union && vol_of(m.point) == vol).map(Mount::root).collect();
        let held = self.binds.borrow().iter().any(|b| vol_of(b.0) == vol || vol_of(b.1) == vol);
        if !inner.is_empty() || held {
            if !lazy {
                return Err(Error::Busy);
            }
            for r in inner {
                self.unmount(r, true)?;
            }
            self.binds.borrow_mut().retain(|b| vol_of(b.0) != vol && vol_of(b.1) != vol);
        }
        let flushed = self.flush_volumes(|v| v == vol);
        let synced = self.on(root, Mount::sync_now).and(if flushed { Ok(()) } else { Err(Error::Io) });
        if !lazy {
            synced?;
        }
        let m = {
            let mut mounts = self.mounts.borrow_mut();
            let at = mounts.iter().position(|m| m.vol == vol).ok_or(Error::NotFound)?;
            mounts.remove(at)
        };
        if made {
            ramfs::with(|r| r.remove(m.point, true));
        }
        let last = !self.block_in_use(m.block);
        if last && let Some(h) = block::open(m.block) {
            let _ = h.flush();
            if made {
                println!("mount: {} ejected; it is safe to remove", m.name);
            }
        }
        GENERATION.fetch_add(1, Ordering::AcqRel);
        Ok(m.name)
    }

    pub fn remount(&self, root: Id, read_only: bool) -> Result<(), Error> {
        let vol = vol_of(root);
        let mut mounts = self.mounts.borrow_mut();
        let m = mounts.iter_mut().find(|m| m.vol == vol && !m.union).ok_or(Error::NotFound)?;
        if m.system {
            return Err(Error::Busy);
        }
        if !read_only && m.fs.read_only() {
            return Err(Error::ReadOnly);
        }
        if read_only && !m.read_only {
            m.fs.sync()?;
        }
        m.read_only = read_only;
        drop(mounts);
        GENERATION.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
}

pub fn sync_all() {
    with(|fs: &mut Vfs| fs.sync_all());
}

pub fn sync() -> Result<(), Error> {
    with(|fs: &mut Vfs| fs.sync_everything()).unwrap_or(Err(Error::Busy))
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
    crate::swap::poll();
    let Some(v) = VFS.take() else { return };
    for e in block::take_events() {
        match e {
            block::Event::Added(id) => v.attach(id),
            block::Event::Removed(id) => v.detach(id, false),
        }
    }
    v.drop_orphans();
    v.writeback();
    v.check();
}

type Inside = (Id, Vec<(String, bool)>);

pub fn note(id: Id, mask: u32) {
    if notify::active() {
        with(|fs| fs.tell(id, mask));
    }
}

impl Vfs {
    fn tell(&self, id: Id, mask: u32) {
        if !notify::active() {
            return;
        }
        let own = inode(id);
        let parent = self.parent_of(id).ok().filter(|&p| p != id);
        if !notify::watched(own) && !parent.is_some_and(notify::watched) {
            return;
        }
        let Some(n) = self.node(id) else { return };
        let mask = mask | if n.is_dir() { notify::IN_ISDIR } else { 0 };
        notify::event(own, mask, 0, "");
        if let Some(p) = parent {
            notify::event(p, mask, 0, &n.name);
        }
    }

    fn told<T>(&self, r: Result<T, Error>, id: Id, mask: u32) -> Result<T, Error> {
        if r.is_ok() {
            self.tell(id, mask);
        }
        r
    }

    fn made(&self, r: Result<Id, Error>, parent: Id, name: &str) -> Result<Id, Error> {
        if let Ok(id) = r
            && notify::active()
        {
            let dir = if self.node(id).is_some_and(|n| n.is_dir()) { notify::IN_ISDIR } else { 0 };
            notify::event(parent, notify::IN_CREATE | dir, 0, name);
        }
        r
    }

    fn inside(&self, id: Id, n: &Node) -> Vec<Inside> {
        if vol_of(id) != 0 || !n.is_dir() {
            return Vec::new();
        }
        let mut found: Vec<(usize, Inside)> = notify::ids()
            .into_iter()
            .filter(|&w| vol_of(w) == 0 && self.is_ancestor(id, w))
            .map(|w| {
                let kids = self.children(w).unwrap_or_default().into_iter().filter_map(|k| self.node(k)).map(|k| (k.name.clone(), k.is_dir())).collect();
                (self.path(w).matches('/').count(), (w, kids))
            })
            .collect();
        found.sort_by_key(|f| core::cmp::Reverse(f.0));
        found.into_iter().map(|(_, f)| f).collect()
    }

    fn removed(&self, own: Id, n: &Node, inside: Vec<Inside>, heir: Option<Id>) {
        let dir = |d: bool| if d { notify::IN_ISDIR } else { 0 };
        for (w, kids) in inside {
            for (name, d) in kids {
                notify::event(w, notify::IN_DELETE | dir(d), 0, &name);
            }
            notify::gone(w);
        }
        if !n.is_dir() {
            notify::event(own, notify::IN_ATTRIB, 0, "");
        }
        match heir {
            Some(h) => notify::rekey(own, h),
            None if n.is_dir() || n.nlink <= 1 => notify::gone(own),
            None => {}
        }
        notify::event(n.parent, notify::IN_DELETE | dir(n.is_dir()), 0, &n.name);
    }

    fn moved(&self, id: Id, n: &Node, parent: Id, name: &str, replaced: Option<(Id, Node)>) {
        if n.parent == parent && n.name == name {
            return;
        }
        let dir = if n.is_dir() { notify::IN_ISDIR } else { 0 };
        let cookie = notify::cookie();
        notify::event(n.parent, notify::IN_MOVED_FROM | dir, cookie, &n.name);
        notify::event(parent, notify::IN_MOVED_TO | dir, cookie, name);
        notify::event(inode(id), notify::IN_MOVE_SELF, 0, "");
        if let Some((t, tn)) = replaced {
            if !tn.is_dir() {
                notify::event(t, notify::IN_ATTRIB, 0, "");
            }
            if tn.is_dir() || tn.nlink <= 1 {
                notify::gone(t);
            }
        }
    }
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
        let after = timer::us_to_ticks(SYNC_AFTER_US);
        let now = timer::now();
        for m in self.mounts.borrow_mut().iter_mut() {
            if m.dirty.is_some_and(|t| now.saturating_sub(t) >= after) {
                let _ = m.sync_now();
            }
        }
        for m in self.mounts.borrow_mut().iter_mut().filter(|m| !m.system || m.union) {
            more |= m.fs.background(CHECK_BUDGET_US);
        }
        if CHECKING.swap(more, Ordering::Relaxed) && !more {
            GENERATION.fetch_add(1, Ordering::AcqRel);
        }
    }
}
