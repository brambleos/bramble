use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::panic::Location;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};

pub use crate::ramfs::{Error, ROOT};
use crate::fs::part::{self, PartKind};
use crate::fs::{self, FileSystem, Ino, Meta};
use crate::sync::{Owned, SpinLock};
use crate::task::{self, Object};
use crate::{block, clock, notify, println, ramfs, timer};

pub type Id = usize;

mod grow;
mod layers;
pub mod names;
mod overlay;
mod packs;

pub use layers::usage as layers;
pub use names::{Attrs, Entry};
pub use packs::{PACKS, Packed, packed};

const VOL_SHIFT: u32 = 40;
const LOCAL: usize = (1 << VOL_SHIFT) - 1;
const MAX_READ: u64 = 256 << 20;
const MAX_DEPTH: usize = 4096;
const MAX_HOPS: usize = 40;
const COPY_CHUNK: usize = 1 << 20;
const CHECK_BUDGET_US: u64 = 2_000;
const SYNC_AFTER_US: u64 = 5_000_000;
const SOON_US: u64 = 1_000_000;
const GROUP_US: u64 = 2_000;
const FLUSH_EVERY_US: u64 = 1_000_000;
const FLUSH_PAGES: usize = 64;
const WRITE_ROOM: u64 = 64 << 20;
const QUICK_ROOM_PAGES: u64 = 256;
const QUICK_WINDOW_PAGES: u64 = 256;
pub const SYNC_PATIENCE_US: u64 = 2_000_000;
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

/// What the user calls the boot volume the store lives on: the card builds
/// keep it on the SD card, the Wyse on its own disk.
fn media_word() -> &'static str {
    if cfg!(feature = "wyse") { "disk" } else { "card" }
}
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
        permits(self.is_dir(), self.mode, (self.uid, self.gid), (uid, gid, &[]), bit)
    }

    pub fn allows_in(&self, uid: u32, gid: u32, groups: &[u32], bit: u16) -> bool {
        permits(self.is_dir(), self.mode, (self.uid, self.gid), (uid, gid, groups), bit)
    }
}

fn permits(dir: bool, mode: u16, (owner, group): (u32, u32), (uid, gid, groups): (u32, u32, &[u32]), bit: u16) -> bool {
    if uid == 0 {
        return bit != 1 || dir || mode & 0o111 != 0;
    }
    let shift = if owner == uid {
        6
    } else if group == gid || groups.contains(&group) {
        3
    } else {
        0
    };
    (mode >> shift) & bit != 0
}

impl Attrs {
    pub fn allows_in(&self, uid: u32, gid: u32, groups: &[u32], bit: u16) -> bool {
        permits(self.kind == Kind::Dir, self.mode, (self.uid, self.gid), (uid, gid, groups), bit)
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
    fn block_map(&mut self, ino: Ino, offset: u64, len: usize) -> Option<fs::Map> {
        self.fs.take()?.block_map(ino, offset, len)
    }
    fn verify(&mut self, ino: Ino, offset: u64, data: &[u8]) -> bool {
        self.fs.take().is_some_and(|mut f| f.verify(ino, offset, data))
    }
    fn queued(&mut self) -> Option<u64> {
        self.fs.take()?.queued()
    }
    fn settled(&mut self, ino: Ino) -> Result<bool, Error> {
        self.fs.take().map_or(Ok(false), |mut f| f.settled(ino))
    }
    fn ticket(&mut self, ino: Ino) -> Option<u64> {
        self.fs.take()?.ticket(ino)
    }
    fn room(&mut self) -> Option<usize> {
        self.fs.take()?.room()
    }
    fn durable(&mut self) -> Result<u64, Error> {
        self.fs.take().ok_or(Error::Busy)?.durable()
    }
    fn start_sync(&mut self) -> Result<fs::Started, Error> {
        self.fs.take().map_or(Ok(fs::Started::Later), |mut f| f.start_sync())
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
    subs: Vec<usize>,
    block: u32,
    read_only: bool,
}

/// A path on a raw file system, followed from that file system's own root.
/// Used for the payload on the volume this machine started from, which is not
/// mounted under its path on the Wyse.
#[cfg(feature = "wyse")]
fn follow(fs: &mut dyn FileSystem, root: Ino, path: &str) -> Option<Ino> {
    let mut at = root;
    for part in path.split('/').filter(|p| !p.is_empty() && *p != ".") {
        at = fs.lookup(at, part).ok()?;
    }
    Some(at)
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
    println!("mount: {device}: making {SYSTEM_DIR}/{STORE} ({}) to keep every folder on the {}", human(bytes), media_word());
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
    let media = media_word();
    let mut made = false;
    let ino = match fat.lookup(dir, STORE) {
        Ok(ino) => ino,
        Err(Error::NotFound) if !read_only => match make_store(fat, dir, homes, dev, device) {
            Ok(ino) => {
                made = true;
                ino
            }
            Err(e) => {
                println!("mount: {device}: no store could be made ({}), so only home folders are kept on the {media}", e.text());
                return None;
            }
        },
        Err(e) => {
            println!("mount: {device}: {SYSTEM_DIR}/{STORE}: {}", e.text());
            return None;
        }
    };
    let opened = fat.extents(ino).and_then(|ext| fs::bfs::Dev::new(dev.clone(), &ext)).and_then(|d| fs::bfs::Bfs::open(d, read_only));
    let opened = match opened {
        Ok(f) if !read_only && !made => grow::grow(fat, ino, dev, device, f),
        Ok(f) => Ok(Box::new(f) as Box<dyn FileSystem>),
        Err(e) => Err(e),
    };
    match opened {
        Ok(f) => Some(f),
        Err(e) => {
            println!("mount: {device}: {SYSTEM_DIR}/{STORE} could not be opened ({}); it is left as it is and only home folders are kept on the {media}", e.text());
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
    soon: Option<u64>,
    want: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Synced {
    Done(Result<(), Error>),
    Wait(u64),
    Ticket(u64, u64),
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
        names::forget_dir(id);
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

    fn later(&mut self) -> Result<(), Error> {
        if !self.union {
            let due = timer::now() + timer::us_to_ticks(SOON_US);
            self.soon = Some(self.soon.map_or(due, |s| s.min(due)));
        }
        Ok(())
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
        names::forget_name(self.root(), HIDDEN);
        names::forget_dir(at);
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
        self.soon = None;
        self.want = false;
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
// The raw ramfs node for /Volumes, cached by init so that changed() can post a
// watch event without taking the non-reentrant ramfs lock. usize::MAX until
// init runs; notify::event is a no-op for an id nobody watches.
static VOLUMES_ID: AtomicUsize = AtomicUsize::new(usize::MAX);
/// Disks whose volumes the next poll mounts.
#[cfg(feature = "wyse")]
static FRESH: SpinLock<Vec<u32>> = SpinLock::new(Vec::new());
static PULLED: SpinLock<Vec<String>> = SpinLock::new(Vec::new());
static CHECKING: AtomicBool = AtomicBool::new(false);
static NEXT_FLUSH: AtomicU64 = AtomicU64::new(0);
static HELD: SpinLock<BTreeMap<Id, (u32, Option<Gone>)>> = SpinLock::new(BTreeMap::new());
static DROPS: SpinLock<Vec<(Id, Gone)>> = SpinLock::new(Vec::new());
static REMOTE: SpinLock<Vec<usize>> = SpinLock::new(Vec::new());
static NAMED: SpinLock<Vec<usize>> = SpinLock::new(Vec::new());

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
        names::forget_attrs(id);
        DROPS.lock().push((id, g));
        with(|v| v.drop_orphans());
    }
}

static FSYNCS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
static GROUPS: AtomicU64 = AtomicU64::new(0);
static WPARTS: [AtomicU64; 11] = [const { AtomicU64::new(0) }; 11];

fn wpart(i: usize, since: u64) -> u64 {
    let now = timer::now();
    WPARTS[i].fetch_add(1, Ordering::Relaxed);
    WPARTS[i + 1].fetch_add(now.saturating_sub(since), Ordering::Relaxed);
    now
}

static LOOK: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
static APPLY: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub fn applied() -> [u64; 3] {
    [APPLY[0].load(Ordering::Relaxed), APPLY[1].load(Ordering::Relaxed), timer::ticks_to_us(APPLY[2].load(Ordering::Relaxed))]
}
static UNCACHED: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

fn uncached(i: usize) -> Option<Result<(), Error>> {
    UNCACHED[i].fetch_add(1, Ordering::Relaxed);
    None
}

pub fn uncached_whys() -> [u64; 6] {
    UNCACHED.each_ref().map(|c| c.load(Ordering::Relaxed))
}

pub fn write_lookup() -> [u64; 5] {
    [LOOK[0].load(Ordering::Relaxed), timer::ticks_to_us(LOOK[1].load(Ordering::Relaxed)), timer::ticks_to_us(LOOK[2].load(Ordering::Relaxed)), LOOK[3].load(Ordering::Relaxed), timer::ticks_to_us(LOOK[4].load(Ordering::Relaxed))]
}

struct Timed<'a>(&'a AtomicU64, u64);

impl Drop for Timed<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(timer::now().saturating_sub(self.1), Ordering::Relaxed);
    }
}

pub fn write_parts() -> [u64; 11] {
    core::array::from_fn(|i| if i % 2 == 1 && i < 10 { timer::ticks_to_us(WPARTS[i].load(Ordering::Relaxed)) } else { WPARTS[i].load(Ordering::Relaxed) })
}
static TIMED: AtomicU64 = AtomicU64::new(0);
static PPARTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
static SHARE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static PARKS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

static DIRECTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
static FLUSHING: AtomicUsize = AtomicUsize::new(7);

struct Flushing(usize);

impl Flushing {
    fn at(k: usize) -> Flushing {
        Flushing(FLUSHING.swap(k, Ordering::Relaxed))
    }
}

impl Drop for Flushing {
    fn drop(&mut self) {
        FLUSHING.store(self.0, Ordering::Relaxed);
    }
}

pub fn direct_whys() -> [u64; 8] {
    core::array::from_fn(|i| DIRECTS[i].load(Ordering::Relaxed))
}

pub fn queue_parks() -> [u64; 3] {
    core::array::from_fn(|i| PARKS[i].load(Ordering::Relaxed))
}

fn park(i: usize) {
    PARKS[i].fetch_add(1, Ordering::Relaxed);
    task::pagein::retry_soon();
}

pub fn device_share() -> [u64; 3] {
    core::array::from_fn(|i| timer::ticks_to_us(SHARE[i].load(Ordering::Relaxed)))
}

fn ppart(i: usize, since: u64) -> u64 {
    let now = timer::now();
    PPARTS[i].fetch_add(now.saturating_sub(since), Ordering::Relaxed);
    now
}

pub fn poll_parts() -> [u64; 8] {
    core::array::from_fn(|i| timer::ticks_to_us(PPARTS[i].load(Ordering::Relaxed)))
}

pub fn timed_commits() -> u64 {
    TIMED.load(Ordering::Relaxed)
}

fn fsync_part(i: usize, since: u64) -> u64 {
    let now = timer::now();
    FSYNCS[i].fetch_add(now.saturating_sub(since), Ordering::Relaxed);
    now
}

pub fn fsync_parts() -> [u64; 8] {
    core::array::from_fn(|i| match i {
        2 | 3 => timer::ticks_to_us(FSYNCS[i].load(Ordering::Relaxed)),
        7 => GROUPS.load(Ordering::Relaxed),
        _ => FSYNCS[i].load(Ordering::Relaxed),
    })
}

pub fn local(id: Id) -> bool {
    vol_of(id) == 0 || cacheable(id)
}

pub fn layered(id: Id) -> bool {
    vol_of(id) != 0 && layers::active(vol_of(id))
}

pub fn cacheable(id: Id) -> bool {
    let vol = vol_of(id);
    vol != 0 && !REMOTE.lock().contains(&vol) && !layers::retired(vol)
}

fn stale(e: Error, id: Id) {
    names::clear();
    if e != Error::ReadOnly {
        task::forget_files(|f| f == id);
    }
}

fn named_kind(kind: &str) -> bool {
    matches!(kind, "bramblefs" | "cpio" | "pkg")
}

fn forget_vol(vol: usize) {
    REMOTE.lock().retain(|&v| v != vol);
    NAMED.lock().retain(|&v| v != vol);
    names::clear();
    task::forget_files(|f| vol_of(f) == vol);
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
    names::forget_attrs(id);
}

pub fn take_pulled() -> Vec<String> {
    core::mem::take(&mut *PULLED.lock())
}

static HOLDER: AtomicPtr<Location<'static>> = AtomicPtr::new(core::ptr::null_mut());
static BUSY: AtomicU64 = AtomicU64::new(0);
static MISSED: AtomicBool = AtomicBool::new(false);
static BUSY_SAID: AtomicU64 = AtomicU64::new(0);
const BUSY_SAY_US: u64 = 1_000_000;

#[track_caller]
pub fn with<R>(f: impl FnOnce(&mut Vfs) -> R) -> Option<R> {
    let at = Location::caller();
    let Some(mut guard) = VFS.take() else {
        busy(at);
        return None;
    };
    let outer = HOLDER.swap(at as *const Location<'static> as *mut Location<'static>, Ordering::Relaxed);
    let r = f(&mut guard);
    HOLDER.store(outer, Ordering::Relaxed);
    Some(r)
}

pub fn missed() -> bool {
    MISSED.swap(false, Ordering::Relaxed)
}

pub fn taken() -> bool {
    VFS.take().is_none()
}

fn busy(at: &'static Location<'static>) {
    if crate::smp::core_id() == 0 {
        MISSED.store(true, Ordering::Relaxed);
    }
    let n = BUSY.fetch_add(1, Ordering::Relaxed) + 1;
    let now = timer::now().max(1);
    let last = BUSY_SAID.load(Ordering::Relaxed);
    if last != 0 && now.saturating_sub(last) < timer::us_to_ticks(BUSY_SAY_US) {
        return;
    }
    BUSY_SAID.store(now, Ordering::Relaxed);
    let holder = HOLDER.load(Ordering::Relaxed);
    let core = crate::smp::core_id();
    if holder.is_null() {
        println!("vfs: {at} found the file system in use on core {core} ({n} so far)");
    } else {
        let by: &'static Location<'static> = unsafe { &*holder };
        println!("vfs: {at} found the file system in use by {by} on core {core} ({n} so far)");
    }
}

pub fn busy_count() -> u64 {
    BUSY.load(Ordering::Relaxed)
}

pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

pub fn changed() {
    GENERATION.fetch_add(1, Ordering::AcqRel);
    // Wake an app that is blocked watching /Volumes (Disk Utility): a disk or a
    // volume changed. The event carries no name; the app re-reads the list. With
    // no watcher this is one atomic load.
    notify::event(VOLUMES_ID.load(Ordering::Relaxed), notify::IN_ATTRIB | notify::IN_ISDIR, 0, "");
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

fn ramfs_kind(n: &ramfs::Node) -> (Kind, u32) {
    let kind = match n.kind {
        ramfs::Kind::Dir(_) => Kind::Dir,
        ramfs::Kind::File(_) | ramfs::Kind::Static(_) | ramfs::Kind::Hard(_) => Kind::File,
        ramfs::Kind::Link(_) => Kind::Link,
        ramfs::Kind::Null => Kind::Null,
        ramfs::Kind::Fifo => Kind::Fifo,
        ramfs::Kind::Socket => Kind::Socket,
    };
    let nlink = if kind == Kind::Dir { 2 } else if n.orphan { n.links } else { n.links.max(1) };
    (kind, nlink)
}

fn from_ramfs(entry: &ramfs::Node, n: &ramfs::Node) -> Node {
    let (kind, nlink) = ramfs_kind(n);
    Node { name: entry.name.clone(), parent: entry.parent, kind, mode: n.mode, uid: n.uid, gid: n.gid, mtime: n.mtime, len: n.size() as u64, nlink }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && name.len() <= 255 && !name.contains('/')
}

impl Vfs {
    fn queue_pages(&self, id: Id) -> Option<usize> {
        if vol_of(id) == 0 {
            return None;
        }
        self.on(id, |m| Ok(m.fs.room())).ok().flatten().map(|r| r * task::JOB_PAGES)
    }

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
        let name = self.on(id, |m| Ok(if id & LOCAL == 0 { m.name.clone() } else { m.dent(id)?.name.clone() })).ok()?;
        let a = self.attrs(id)?;
        Some(Node { name, parent, kind: a.kind, mode: a.mode, uid: a.uid, gid: a.gid, mtime: a.mtime, len: a.size, nlink: a.nlink })
    }

    pub fn apply_touched(&self) {
        if !task::touched_any() {
            return;
        }
        let began = timer::now();
        let ids = task::take_touched();
        APPLY[0].fetch_add(1, Ordering::Relaxed);
        APPLY[1].fetch_add(ids.len() as u64, Ordering::Relaxed);
        let _t = Timed(&APPLY[2], began);
        for id in ids {
            let Some(p) = task::file_pages(id) else { continue };
            let (when, grown) = p.take_touch();
            if when == 0 && grown.is_none() {
                continue;
            }
            names::forget_attrs(id);
            let room = self.on(id, |m| {
                m.writable()?;
                let ino = self.ino(m, id)?;
                if let Some(size) = grown
                    && m.fs.meta(ino)?.size < size
                {
                    m.fs.truncate(ino, size)?;
                }
                if when != 0 {
                    m.fs.set_mtime(ino, when)?;
                }
                Ok(m.fs.usage()?.1)
            });
            if let Ok(room) = room
                && room >= 2 * WRITE_ROOM
            {
                p.top_up(((room - 2 * WRITE_ROOM) / task::PAGE).min(QUICK_ROOM_PAGES));
            }
            if grown.is_some()
                && let Some(o) = cached(id)
            {
                o.grant_window(QUICK_WINDOW_PAGES);
            }
        }
    }

    pub fn attrs(&self, id: Id) -> Option<Attrs> {
        self.apply_touched();
        if let Some(a) = names::attrs(id) {
            return Some(a);
        }
        let stamp = names::stamp();
        let a = self.fresh_attrs(id)?;
        if self.names_ok(id) && (vol_of(id) != 0 || inode(id) == id) && !task::touched_any() {
            names::put_attrs(stamp, a);
        }
        Some(a)
    }

    fn aliases(&self, dir: Id) -> [Option<Id>; 2] {
        let sr = self.store_root();
        let also = if dir == ROOT { sr } else if sr == Some(dir) { Some(ROOT) } else { None };
        [Some(dir), also]
    }

    fn named(&self, dir: Id, name: &str) -> names::Named {
        names::Named::new(self.aliases(dir), name)
    }

    fn after_names(&self, dir: Id, name: &str) {
        if name == HIDDEN {
            return;
        }
        for d in self.aliases(dir).into_iter().flatten().filter(|&d| self.names_ok(d)) {
            let _ = self.attrs(d);
            if let Ok(id) = self.lookup(d, name) {
                let _ = self.attrs(id);
            }
        }
    }

    fn named_at(&self, id: Id) -> Option<(Id, String)> {
        self.names_ok(id).then(|| self.node(id).map(|n| (n.parent, n.name))).flatten()
    }

    fn names_ok(&self, id: Id) -> bool {
        let vol = vol_of(id);
        vol == 0 || NAMED.lock().contains(&vol)
    }

    fn fresh_attrs(&self, id: Id) -> Option<Attrs> {
        let crosses = (vol_of(id) != 0 && id & LOCAL == 0) || self.binds.borrow().iter().any(|b| b.1 == id);
        if vol_of(id) == 0 {
            return ramfs::with(|fs| {
                let e = fs.node(id)?;
                let n = fs.node(fs.real(id)).unwrap_or(e);
                let (kind, nlink) = ramfs_kind(n);
                Some(Attrs { id, kind, mode: n.mode, uid: n.uid, gid: n.gid, nlink, size: n.size() as u64, atime: n.atime, mtime: n.mtime, ctime: n.mtime, crosses })
            })
            .flatten();
        }
        self.on(id, |m| {
            let ino = self.ino(m, id)?;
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
            let ctime = meta.posix.map_or(meta.mtime, |p| p.ctime_ns / 1_000_000_000);
            // The access time comes from the format when it keeps one; the
            // formats that do not (the card file systems) answer with the
            // modification time, as they always have.
            let atime = meta.posix.map_or(meta.mtime, |p| p.atime_ns / 1_000_000_000);
            Ok(Attrs { id, kind, mode, uid, gid, nlink, size: meta.size, atime, mtime: meta.mtime, ctime, crosses })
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
                    Err(e) => println!("vfs: the root of the {} store could not be listed: {}", media_word(), e.text()),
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
        if matches!(name, "" | "." | "..") {
            return self.lookup_raw(dir, name);
        }
        let keep = self.names_ok(dir) && name != HIDDEN;
        if keep && let Some(hit) = names::find(dir, name) {
            if let Some(id) = hit {
                self.refresh(dir, name, id, self.attrs(id));
            }
            return hit.ok_or(Error::NotFound);
        }
        let stamp = names::stamp();
        let r = self.lookup_raw(dir, name).map(|found| self.translate(found));
        if keep {
            match r {
                Ok(id) => names::put_name(stamp, dir, name, Some(id)),
                Err(Error::NotFound) => names::put_name(stamp, dir, name, None),
                Err(_) => {}
            }
        }
        r
    }

    fn lookup_raw(&self, dir: Id, name: &str) -> Result<Id, Error> {
        match name {
            "" | "." => {
                if self.attrs(dir).ok_or(Error::NotFound)?.kind == Kind::Dir {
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

    pub fn resolve_as(&self, who: (u32, u32, &[u32]), top: Option<Id>, cwd: Id, path: &str, follow: bool) -> Result<Id, Error> {
        self.walk_in(top, cwd, path, follow || path.ends_with('/'), Some(who).filter(|w| w.0 != 0))
    }

    fn walk(&self, cwd: Id, path: &str, follow_last: bool) -> Result<Id, Error> {
        self.walk_in(None, cwd, path, follow_last, None)
    }

    fn refresh(&self, dir: Id, name: &str, id: Id, a: Option<Attrs>) {
        if vol_of(id) == 0 || id & LOCAL == 0 || a.is_none_or(|a| a.nlink <= 1 || a.crosses) {
            return;
        }
        let _ = self.on(id, |m| {
            if let Some(Some(d)) = m.dents.get_mut(id & LOCAL)
                && (d.parent != dir || d.name != name)
            {
                d.parent = dir;
                d.name = name.to_string();
            }
            Ok(())
        });
    }

    fn lookup_attrs(&self, dir: Id, name: &str) -> Result<(Id, Option<Attrs>), Error> {
        if !matches!(name, "" | "." | "..") && name != HIDDEN && self.names_ok(dir) {
            match names::lookup(dir, name) {
                Some(Entry::Found(a)) => {
                    self.refresh(dir, name, a.id, Some(a));
                    return Ok((a.id, Some(a)));
                }
                Some(Entry::Missing) => return Err(Error::NotFound),
                None => {}
            }
        }
        self.lookup(dir, name).map(|id| (id, None))
    }

    fn walk_in(&self, top: Option<Id>, cwd: Id, path: &str, follow_last: bool, who: Option<(u32, u32, &[u32])>) -> Result<Id, Error> {
        let root = top.unwrap_or(ROOT);
        let mut at = if path.starts_with('/') { root } else { cwd };
        let mut todo: Vec<String> = path.split('/').filter(|p| !p.is_empty()).rev().map(String::from).collect();
        let mut hops = 0;
        let mut here = None;
        while let Some(part) = todo.pop() {
            if part == ".." && top == Some(at) {
                continue;
            }
            if let Some((uid, gid, groups)) = who
                && let Some(a) = here.or_else(|| self.attrs(at))
                && a.kind == Kind::Dir
                && !a.allows_in(uid, gid, groups, 1)
            {
                return Err(Error::Permission);
            }
            let (next, known) = self.lookup_attrs(at, &part)?;
            if (follow_last || !todo.is_empty()) && known.map_or_else(|| self.is_link(next), |a| a.kind == Kind::Link) {
                hops += 1;
                if hops > MAX_HOPS {
                    return Err(Error::Loop);
                }
                let target = self.readlink(next)?;
                if target.starts_with('/') {
                    at = root;
                    here = None;
                }
                todo.extend(target.split('/').filter(|p| !p.is_empty()).rev().map(String::from));
                continue;
            }
            at = next;
            here = known;
        }
        if path.ends_with('/') && !self.attrs(at).is_some_and(|a| a.kind == Kind::Dir) {
            return Err(Error::NotDirectory);
        }
        Ok(at)
    }

    pub fn is_link(&self, id: Id) -> bool {
        self.attrs(id).is_some_and(|a| a.kind == Kind::Link)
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
        let _named = self.named(parent, name);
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
            m.later()?;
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
        let _named = self.named(parent, name);
        let _stale = names::Stale(id);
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
            m.later()?;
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
        let _named = self.named(parent, name);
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
            m.later()?;
            Ok(id)
        })
    }

    pub fn mknod(&self, parent: Id, name: &str, kind: Kind, mode: u16, uid: u32, gid: u32) -> Result<Id, Error> {
        self.made(self.mknod_quiet(parent, name, kind, mode, uid, gid), parent, name)
    }

    fn mknod_quiet(&self, parent: Id, name: &str, kind: Kind, mode: u16, uid: u32, gid: u32) -> Result<Id, Error> {
        let _named = self.named(parent, name);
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
            m.later()?;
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

    pub fn block_map(&self, id: Id, offset: u64, len: usize) -> Option<fs::Map> {
        if vol_of(id) == 0 {
            return None;
        }
        self.on(id, |m| {
            let ino = self.ino(m, id)?;
            Ok(m.fs.block_map(ino, offset, len))
        })
        .ok()
        .flatten()
    }

    pub fn verify(&self, id: Id, offset: u64, data: &[u8]) -> bool {
        self.on(id, |m| {
            let ino = self.ino(m, id)?;
            Ok(m.fs.verify(ino, offset, data))
        })
        .unwrap_or(false)
    }

    pub fn read_at(&self, id: Id, offset: u64, buf: &mut [u8]) -> Result<usize, Error> {
        if let Some(r) = self.read_cached(id, offset, buf) {
            return r;
        }
        let n = self.read_raw(id, offset, buf)?;
        if let Some(o) = cached(id) {
            o.overlay(offset, &mut buf[..n]);
        }
        Ok(n)
    }

    pub fn read_raw(&self, id: Id, offset: u64, buf: &mut [u8]) -> Result<usize, Error> {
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

    fn read_cached(&self, id: Id, offset: u64, buf: &mut [u8]) -> Option<Result<usize, Error>> {
        if buf.is_empty() || !cacheable(id) || crate::swap::holds(id) {
            return None;
        }
        if let Some(p) = task::file_pages(id) {
            let mut done = 0;
            let quick = p.quick_read(offset, buf.len(), &mut |piece| {
                buf[done..done + piece.len()].copy_from_slice(piece);
                done += piece.len();
                true
            });
            if let Some(n) = quick {
                return Some(Ok(n));
            }
        }
        let n = self.node(id).filter(|n| n.kind == Kind::File)?;
        if cached(id).is_none() && !task::cache_fits(n.len) {
            return None;
        }
        let o = task::file_object(id, n.len).filter(|o| o.fits(n.len))?;
        o.read_through(offset, buf, &mut |at, page| self.read_raw(id, at, page), &mut |at, want| self.block_map(id, at, want), &mut |j, page| self.verify(id, j * task::PAGE, page))
    }

    pub fn write(&self, id: Id, data: &[u8], append: bool) -> Result<(), Error> {
        let r = self.write_quiet(id, data, append);
        let r = if append && data.is_empty() { r } else { self.told(r, id, notify::IN_MODIFY) };
        if append || !data.is_empty() { self.told(r, id, notify::IN_CLOSE_WRITE) } else { r }
    }

    fn write_quiet(&self, id: Id, data: &[u8], append: bool) -> Result<(), Error> {
        let _stale = names::Stale(id);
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
            m.later()
        })
        .inspect_err(|&e| stale(e, id))?;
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
        WPARTS[10].fetch_add(data.len() as u64, Ordering::Relaxed);
        if let Some(r) = self.write_cached(id, offset, data) {
            return r;
        }
        let t = timer::now();
        let r = self.store_at(id, offset, data).inspect_err(|&e| stale(e, inode(id)));
        wpart(8, t);
        r?;
        if let Some(o) = cached(id) {
            o.wrote(offset, data);
        }
        Ok(())
    }

    fn write_cached(&self, id: Id, offset: u64, data: &[u8]) -> Option<Result<(), Error>> {
        if data.is_empty() {
            return uncached(0);
        }
        if !cacheable(id) {
            return uncached(if vol_of(id) == 0 { 1 } else { 2 });
        }
        if crate::swap::holds(id) {
            return uncached(3);
        }
        if task::file_pages(id).is_some_and(|p| p.quick_write(offset, data).is_some()) {
            wpart(0, timer::now());
            return Some(Ok(()));
        }
        let (t0, a0) = (timer::now(), APPLY[2].load(Ordering::Relaxed));
        let len = self.attrs(id).filter(|a| a.kind == Kind::File && self.parent_of(id).is_ok())?.size;
        let end = offset.checked_add(data.len() as u64)?;
        if cached(id).is_none() && !task::cache_fits(len.max(end)) {
            return uncached(4);
        }
        let Some(o) = task::file_object(id, len).filter(|o| o.fits(len)) else { return uncached(5) };
        let t = timer::now();
        LOOK[0].fetch_add(1, Ordering::Relaxed);
        LOOK[1].fetch_add(t.saturating_sub(t0), Ordering::Relaxed);
        LOOK[3].fetch_add(data.len() as u64, Ordering::Relaxed);
        LOOK[4].fetch_add(APPLY[2].load(Ordering::Relaxed).saturating_sub(a0), Ordering::Relaxed);
        let d = block::device_ticks();
        let _g = Flushing::at(0);
        if o.crowded() {
            match self.queue_pages(id).filter(|_| task::pagein::allowed()) {
                None => {
                    if !task::flush_file(id, &mut |f, at, d| self.store_at(f, at, d).is_ok()) {
                        return None;
                    }
                }
                Some(pages) => {
                    if pages > 0 && task::flush_file_some(id, pages, &mut |f, at, d| self.store_at(f, at, d).is_ok()).is_none() {
                        return None;
                    }
                    if o.swamped() {
                        park(0);
                        return Some(Err(Error::Busy));
                    }
                }
            }
        }
        SHARE[0].fetch_add(block::device_ticks().saturating_sub(d), Ordering::Relaxed);
        let t = wpart(2, t);
        let fresh = o.clean();
        let _stale = names::Stale(id);
        let room = self
            .on(id, |m| {
                m.writable()?;
                let room = m.fs.usage()?.1;
                if room < WRITE_ROOM {
                    return Err(Error::NoSpace);
                }
                let ino = self.ino(m, id)?;
                if end > len {
                    m.fs.truncate(ino, end)?;
                } else if fresh {
                    m.fs.set_mtime(ino, clock::now())?;
                }
                Ok(room)
            })
            .inspect_err(|_| o.quick_writes(false, 0))
            .ok()?;
        let t = wpart(4, t);
        let d = block::device_ticks();
        let r = o.buffer(offset, data, &mut |at, page| self.read_raw(id, at, page));
        SHARE[2].fetch_add(block::device_ticks().saturating_sub(d), Ordering::Relaxed);
        let t = wpart(6, t);
        o.quick_writes(matches!(r, Some(Ok(()))) && room >= 2 * WRITE_ROOM, (room.saturating_sub(2 * WRITE_ROOM) / task::PAGE).min(QUICK_ROOM_PAGES));
        if matches!(r, Some(Err(_))) && end > o.size() {
            o.resize(end);
        }
        if matches!(r, Some(Ok(()))) && end > len {
            o.grant_window(QUICK_WINDOW_PAGES);
        }
        drop(_stale);
        LOOK[2].fetch_add(timer::now().saturating_sub(t), Ordering::Relaxed);
        r
    }

    pub fn ready_writes(&self, id: Id) {
        if !cacheable(id) || crate::swap::holds(id) {
            return;
        }
        let Some(n) = self.node(id).filter(|n| n.kind == Kind::File) else { return };
        if cached(id).is_none() && !task::cache_fits(n.len) {
            return;
        }
        let Some(o) = task::file_object(id, n.len).filter(|o| o.fits(n.len)) else { return };
        let Ok(room) = self.on(id, |m| {
            m.writable()?;
            Ok(m.fs.usage()?.1)
        }) else {
            return;
        };
        if room >= 2 * WRITE_ROOM {
            o.quick_writes(true, ((room - 2 * WRITE_ROOM) / task::PAGE).min(QUICK_ROOM_PAGES));
            o.grant_window(QUICK_WINDOW_PAGES);
        }
    }

    pub fn store_at(&self, id: Id, offset: u64, data: &[u8]) -> Result<(), Error> {
        let d0 = crate::fs::bfs::data_writes()[1];
        let r = self.store_at_inner(id, offset, data);
        let d1 = crate::fs::bfs::data_writes()[1];
        if d1 > d0 {
            DIRECTS[FLUSHING.load(Ordering::Relaxed).min(7)].fetch_add(d1 - d0, Ordering::Relaxed);
        }
        r
    }

    fn store_at_inner(&self, id: Id, offset: u64, data: &[u8]) -> Result<(), Error> {
        let _stale = names::Stale(id);
        if crate::swap::holds(id) {
            return Err(Error::Busy);
        }
        if vol_of(id) == 0 {
            ramfs::with(|fs| fs.write_at(id, offset, data)).unwrap_or(Err(Error::NotFound))?;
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

    pub fn closed(&self, id: Id) -> Result<(), Error> {
        self.apply_touched();
        let vol = self.vol_at(id);
        if vol != 0 && self.mounts.borrow().iter().any(|m| m.vol == vol && m.system) {
            return Ok(());
        }
        if vol_of(id) == 0 {
            return self.flush(id);
        }
        let g = Flushing::at(3);
        if !task::flush_file(id, &mut |f, at, d| self.store_at(f, at, d).is_ok()) {
            return Err(Error::Io);
        }
        drop(g);
        self.on(id, |m| {
            let ino = self.ino(m, id)?;
            if m.fs.settled(ino)? { Ok(()) } else { m.later() }
        })
    }

    pub fn flush(&self, id: Id) -> Result<(), Error> {
        self.apply_touched();
        let g = Flushing::at(4);
        if vol_of(id) != 0 && !task::flush_file(id, &mut |f, at, d| self.store_at(f, at, d).is_ok()) {
            return Err(Error::Io);
        }
        drop(g);
        match self.store_root() {
            Some(sr) if id == ROOT => self.on(sr, Mount::sync_now),
            _ if vol_of(id) == 0 => Ok(()),
            _ => self.on(id, Mount::sync_now),
        }
    }

    pub fn fsync(&self, id: Id, ticket: u64) -> Synced {
        let t = timer::now();
        FSYNCS[0].fetch_add(1, Ordering::Relaxed);
        if ticket != 0 && vol_of(id) != 0 {
            FSYNCS[1].fetch_add(1, Ordering::Relaxed);
            let r = self.on(id, |m| {
                if m.fs.durable()? >= ticket {
                    return Ok(true);
                }
                m.want = true;
                Ok(false)
            });
            return match r {
                Ok(true) => Synced::Done(Ok(())),
                Ok(false) => Synced::Ticket(timer::now() + timer::us_to_ticks(GROUP_US), ticket),
                Err(e) => Synced::Done(Err(e)),
            };
        }
        self.apply_touched();
        let d = block::device_ticks();
        let _g = Flushing::at(1);
        let flushed = match self.queue_pages(id) {
            None => task::flush_file(inode(id), &mut |f, at, d| self.store_at(f, at, d).is_ok()).then_some(true),
            Some(pages) => task::flush_file_some(inode(id), pages, &mut |f, at, d| self.store_at(f, at, d).is_ok()),
        };
        match flushed {
            None => return Synced::Done(Err(Error::Io)),
            Some(false) => {
                PARKS[1].fetch_add(1, Ordering::Relaxed);
                return Synced::Wait(timer::now() + timer::us_to_ticks(GROUP_US));
            }
            Some(true) => {}
        }
        SHARE[1].fetch_add(block::device_ticks().saturating_sub(d), Ordering::Relaxed);
        let t = fsync_part(2, t);
        if vol_of(id) == 0 {
            return Synced::Done(self.flush(id));
        }
        let r = self.on(id, |m| {
            let ino = self.ino(m, id)?;
            if m.fs.settled(ino)? {
                FSYNCS[4].fetch_add(1, Ordering::Relaxed);
                return Ok(None);
            }
            match m.fs.ticket(ino) {
                Some(k) => {
                    m.want = true;
                    FSYNCS[5].fetch_add(1, Ordering::Relaxed);
                    Ok(Some(k))
                }
                None => {
                    FSYNCS[6].fetch_add(1, Ordering::Relaxed);
                    m.sync_now().map(|_| None)
                }
            }
        });
        fsync_part(3, t);
        match r {
            Ok(Some(k)) => Synced::Ticket(timer::now() + timer::us_to_ticks(GROUP_US), k),
            Ok(None) => Synced::Done(Ok(())),
            Err(e) => Synced::Done(Err(e)),
        }
    }

    pub fn touch(&self, id: Id) {
        self.touch_quiet(id);
        self.tell(id, notify::IN_ATTRIB);
    }

    fn touch_quiet(&self, id: Id) {
        let _stale = names::Stale(id);
        if vol_of(id) == 0 {
            ramfs::with(|fs| fs.touch(id));
            return;
        }
        let _ = self.on(id, |m| {
            m.writable()?;
            let ino = self.ino(m, id)?;
            m.fs.set_mtime(ino, clock::now())?;
            m.later()
        });
    }

    /// Set the access and modification times of a node, leaving alone what is `None`. Unlike
    /// `touch`, a failure here is reported, because the caller is restoring timestamps it was told
    /// to restore and has to say so when it could not.
    pub fn set_times(&self, id: Id, atime: Option<u64>, mtime: Option<u64>) -> Result<(), Error> {
        self.told(self.set_times_quiet(id, atime, mtime), id, notify::IN_ATTRIB)
    }

    fn set_times_quiet(&self, id: Id, atime: Option<u64>, mtime: Option<u64>) -> Result<(), Error> {
        let _stale = names::Stale(id);
        if vol_of(id) == 0 {
            return ramfs::with(|fs| {
                fs.set_times(id, atime, mtime);
                Ok(())
            })
            .unwrap_or(Err(Error::NotFound));
        }
        self.on(id, |m| {
            m.writable()?;
            let ino = self.ino(m, id)?;
            m.fs.set_times(ino, atime, mtime)?;
            m.later()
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

    /// How many files the volume can hold and how many more fit. Zeroes for a
    /// card, whose formats have no such number.
    pub fn nodes(&self, id: Id) -> (u64, u64) {
        if vol_of(id) != 0 {
            return (0, 0);
        }
        let (_, _, count, most) = ramfs::with(|fs| fs.usage()).unwrap_or((0, 0, 0, 0));
        (most as u64, most.saturating_sub(count) as u64)
    }

    pub fn set_mode(&self, id: Id, mode: u16) -> Result<(), Error> {
        self.told(self.set_mode_quiet(id, mode), id, notify::IN_ATTRIB)
    }

    fn set_mode_quiet(&self, id: Id, mode: u16) -> Result<(), Error> {
        let _stale = names::Stale(id);
        if vol_of(id) == 0 {
            return ramfs::with(|fs| fs.set_mode(id, mode)).unwrap_or(Err(Error::NotFound));
        }
        self.on(id, |m| {
            let ino = self.ino(m, id)?;
            match m.fs.set_mode(ino, mode as u32 & 0o7777) {
                Err(Error::Unsupported) => Ok(()),
                r => r.and_then(|_| m.later()),
            }
        })
    }

    pub fn set_owner(&self, id: Id, uid: u32, gid: u32) -> Result<(), Error> {
        self.told(self.set_owner_quiet(id, uid, gid), id, notify::IN_ATTRIB)
    }

    fn set_owner_quiet(&self, id: Id, uid: u32, gid: u32) -> Result<(), Error> {
        let _stale = names::Stale(id);
        if vol_of(id) == 0 {
            return ramfs::with(|fs| fs.set_owner(id, uid, gid)).ok_or(Error::NotFound);
        }
        self.on(id, |m| {
            let ino = self.ino(m, id)?;
            match m.fs.set_owner(ino, uid, gid) {
                Err(Error::Unsupported) => Ok(()),
                r => r.and_then(|_| m.later()),
            }
        })
    }

    pub fn truncate(&self, id: Id, len: u64) -> Result<(), Error> {
        self.told(self.truncate_quiet(id, len), id, notify::IN_MODIFY)
    }

    fn truncate_quiet(&self, id: Id, len: u64) -> Result<(), Error> {
        let _stale = names::Stale(id);
        if crate::swap::holds(id) {
            return Err(Error::Busy);
        }
        if vol_of(id) == 0 {
            if len > RAM_FILE_MAX && self.node(id).is_some_and(|n| len > n.len) {
                return Err(Error::TooBig);
            }
            ramfs::with(|fs| fs.set_len(id, len)).unwrap_or(Err(Error::NotFound))?;
            if let Some(o) = cached(id) {
                o.resize(len);
            }
            return Ok(());
        }
        self.on(id, |m| {
            m.writable()?;
            let ino = self.ino(m, id)?;
            m.fs.truncate(ino, len)
        })
        .inspect_err(|&e| stale(e, id))?;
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
        let at = self.named_at(id);
        let r = self.remove_told(id, recursive);
        if r.is_ok()
            && let Some((parent, name)) = at
        {
            self.after_names(parent, &name);
        }
        r
    }

    fn remove_told(&self, id: Id, recursive: bool) -> Result<(), Error> {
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
        let _named = (vol_of(id) != 0).then(|| self.node(id).map(|n| self.named(n.parent, &n.name))).flatten();
        let _removed = names::Removed(id);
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
        if !n.is_dir() {
            if n.nlink > 1 || !task::only_cached(id) || HELD.lock().get(&id).is_some_and(|h| h.0 > 1) {
                task::flush_file(id, &mut |f, at, d| self.store_at(f, at, d).is_ok());
            }
            task::forget_files(|f| f == id);
        }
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
                        return m.later();
                    }
                    Err(Error::Unsupported) if !m.system && matches!(m.fs.kind(), "vfat" | "exfat") => {
                        m.move_aside(id, dir, &name)?;
                        orphaned(id, Gone::Moved);
                        return m.later();
                    }
                    Err(Error::Unsupported) => {}
                    Err(e) => return Err(e),
                }
            }
            m.fs.remove(dir, &name)?;
            if n.is_dir() || n.nlink <= 1 {
                m.forget(id);
            }
            m.later()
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
                        names::forget_name(m.root(), HIDDEN);
                        names::forget_dir(d.parent);
                        let (name, hide) = (d.name.clone(), m.dent(d.parent).map(|h| h.ino));
                        let hide = hide?;
                        let r = m.fs.remove(hide, &name);
                        let root = m.fs.root();
                        let _ = m.fs.remove(root, HIDDEN);
                        r
                    }
                };
                m.forget(id);
                r.and_then(|_| m.later())
            });
        }
    }

    fn prune(&self) {
        if task::caching() {
            task::prune_files(|id| self.known(id));
        }
    }

    fn known(&self, id: Id) -> bool {
        if vol_of(id) == 0 {
            return self.node(id).is_some_and(|n| !n.is_dir());
        }
        self.mounts.borrow().iter().find(|m| m.vol == vol_of(id)).is_some_and(|m| m.dent(id).is_ok())
    }

    pub fn rename(&self, id: Id, parent: Id, name: &str) -> Result<(), Error> {
        let at = self.named_at(id);
        let r = self.rename_told(id, parent, name);
        if r.is_ok() {
            if let Some((from, old)) = at {
                self.after_names(from, &old);
            }
            self.after_names(parent, name);
        }
        r
    }

    fn rename_told(&self, id: Id, parent: Id, name: &str) -> Result<(), Error> {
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
        let _from = (vol_of(id) != 0).then(|| self.node(id).map(|n| self.named(n.parent, &n.name))).flatten();
        let _to = self.named(parent, name);
        let _stale = names::Stale(id);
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
        if !n.is_dir() {
            let _g = Flushing::at(2);
            match self.queue_pages(id).filter(|_| task::pagein::allowed()) {
                None => {
                    if !task::flush_file(inode(id), &mut |f, at, d| self.store_at(f, at, d).is_ok()) {
                        return Err(Error::Io);
                    }
                }
                Some(pages) => match task::flush_file_some(inode(id), pages, &mut |f, at, d| self.store_at(f, at, d).is_ok()) {
                    None => return Err(Error::Io),
                    Some(false) => {
                        park(2);
                        return Err(Error::Busy);
                    }
                    Some(true) => {}
                },
            }
        }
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
            m.later()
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
        for m in mounts.iter_mut().filter(|m| m.fs.kind() != fs::pkgimg::KIND) {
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
        #[cfg(feature = "wyse")]
        {
            let matched = Self::boot_partition(&info, &parts);
            // The one-line decision log: this line says, for every device
            // that reaches the attach, whether its boot partition was
            // claimed and, when it was not, why - so a log that shows the
            // device's partitions but no `mount:` line for it is explained
            // instead of guessed at. One line per attach, boot-time only.
            let why = match (&matched, crate::saved::known()) {
                (Some(p), _) => alloc::format!(
                    "matched partition {} at {} for {} blocks",
                    p.index,
                    p.start,
                    p.blocks
                ),
                (None, true) => alloc::format!(
                    "record kind {} number {} at {} for {} not in the table",
                    crate::saved::kind(),
                    crate::saved::number(),
                    crate::saved::range().0,
                    crate::saved::range().1
                ),
                (None, false) => alloc::format!(
                    "no boot record{}",
                    if info.removable { "" } else { ", and the device is not removable" }
                ),
            };
            crate::println!("mount: {}: boot decision: {}", info.name, why);
            if let Some(p) = matched {
            // The stick is the saved volume. Either the firmware's record
            // named this exact partition, or the table says the loader
            // booted from it (the ESP, or an MBR stick's first FAT
            // partition). p is the partition's own geometry, so every
            // write this mount does lands inside it and cannot reach any
            // other partition of the stick.
            debug_assert!(
                !crate::saved::known()
                    || (p.start == crate::saved::range().0 && p.blocks == crate::saved::range().1)
            );
            match fs::mount_any(dev.clone(), p.start, p.blocks, info.read_only) {
                Ok(f) => {
                    self.finish_system(dev, &info, f);
                    return;
                }
                Err(e) => {
                    println!("mount: {}: boot partition {}: {}", info.name, p.index, e.text());
                    crate::accounts::settle();
                }
            }
            }
        }
        // Only the partition the firmware started from is the system volume on the
        // Wyse (above). Any other disk in the machine is somebody's data: it is
        // mounted like a USB disk, never claimed, so no folder, account file or
        // swap file of Bramble's is written to it.
        #[cfg(not(feature = "wyse"))]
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

    /// The Wyse boot volume: the partition the firmware started from.
    /// First the BootInfo record, when it was handed over (`saved::known`):
    /// an exact LBA-range match, with the GPT number as a cross-check.
    /// Otherwise the derivation: the UEFI loader's default path
    /// `EFI/BOOT/BOOTX64.EFI` sits, by the UEFI spec, in the EFI System
    /// partition, so the ESP is the boot volume; a stick without a GPT has
    /// no type table and its first FAT partition is what firmware reads.
    /// Only a removable device can be the stick, so a fixed device is
    /// never claimed here, and a device with no table at all is not.
    /// Returns a copy: the caller only needs the geometry.
    #[cfg(feature = "wyse")]
    fn boot_partition(info: &block::Info, parts: &[part::Partition]) -> Option<part::Partition> {
        if let Some(i) = crate::saved::match_partition(parts) {
            return parts.get(i).cloned();
        }
        if !info.removable {
            return None;
        }
        parts
            .iter()
            .find(|p| p.kind == PartKind::Efi)
            .or_else(|| parts.iter().find(|p| matches!(p.kind, PartKind::Fat | PartKind::Exfat)))
            .cloned()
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
        let Some(fs) = found else {
            println!("mount: {}: no FAT partition, so settings and home folders are not saved", info.name);
            return;
        };
        self.finish_system(dev, info, fs);
    }

    /// Everything after the system partition is mounted, the same whether it
    /// was chosen as the first FAT partition (the Pi card) or as the boot
    /// partition the firmware started from (the Wyse stick).
    fn finish_system(&self, dev: block::Handle, info: &block::Info, mut fs: Box<dyn FileSystem>) {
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
        crate::accounts::settle();
        let store = match &homes {
            Ok((d, h)) => open_store(&mut *fs, *d, Some(*h), &dev, &info.name, read_only),
            Err(_) => None,
        };
        let devtools = open_devtools(&mut *fs, root, &dev, &info.name);
        packs::open(&mut *fs, root, &dev, &info.name);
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
            subs: Vec::new(),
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
                "mount: {} ({kind}, {}{}) keeps every folder on the {}: store {} with {} free; homes {}",
                info.name,
                human(size),
                if read_only { ", read-only" } else { "" },
                media_word(),
                human(total),
                human(free),
                if kept.is_empty() { "none".to_string() } else { kept.join(", ") }
            );
        } else {
            println!(
                "mount: {} ({kind}, {}{}) keeps settings and {} on the {}",
                info.name,
                human(size),
                if read_only { ", read-only" } else { "" },
                if kept.is_empty() { "no home folders".to_string() } else { kept.join(", ") },
                media_word()
            );
        }
        // The Wyse settings load, the persistence proof and the boot-log
        // save ride on the claim, but AFTER the claim's own VFS token is
        // back: this whole function runs with the file system in use on
        // the claiming core, so a `with`-based call made here would see
        // the token as taken and silently skip (the "found the file
        // system in use" line, no load, no save). The claim sets the
        // flag; `poll` runs the hook once the token is released, in the
        // same loop iteration. The stick enumerates from the run loop,
        // so it may be claimed long after `after_ready` ran, and the
        // proof must fire the moment the volume comes up, whichever
        // loop iteration that is. A read-only claim has nothing to
        // write, so it stays quiet. Pi boards load their settings in
        // the winserver, as before.
        #[cfg(feature = "wyse")]
        if !read_only {
            WYSE_POST_CLAIM.store(true, Ordering::Release);
        }
        changed();
    }

    // The post-claim hook: the settings load, the persistence proof and
    // the boot-log save, run by `poll` after the claim's VFS token has
    // been released, so the `with` calls inside see a free file system
    // instead of the claim's own token.
    #[cfg(feature = "wyse")]
    fn post_claim() {
        crate::prefs::load();
        crate::idle::set_deep(crate::prefs::get().deep_idle);
        // The stick is claimed from the run loop, after the boot path's own
        // restore_packages call (shell/wyse.rs) has already found no packs
        // open, so the preinstalled /usr package was never laid. Laying it
        // here, once the claim has opened bramble-packages.cpio, is metadata
        // only (the package mounts by FAT extent) and idempotent: a layer
        // that already exists returns at once.
        crate::shell::restore_packages();
        #[cfg(feature = "wyse-savetest")]
        {
            // The persistence check, in two phases on the serial line.
            // First this boot reports the value the load above read
            // from the stick (on the second boot of the check that is
            // the value the first boot wrote). Then it changes the
            // setting, saves it, forces the layer commit the clean
            // shutdown path takes (`sync_everything`, the same call
            // `power::poweroff` runs), and reads the file back through
            // the VFS before saying it is on the stick — so the line
            // is a durability proof, and a power cut right after it
            // cannot leave a half-written file being reported as saved.
            crate::println!("savetest: after load, dock_size {}",
                            crate::prefs::get().dock_size);
            crate::prefs::update(|p| p.dock_size = 0.8);
            crate::prefs::save_at_exit();
            let committed =
                with(|v| v.sync_everything()).is_some_and(|r| r.is_ok());
            // "settings.txt" is the prefs module's private FILE.
            let readback = with(|v| v.load_saved("settings.txt", |d| {
                core::str::from_utf8(d).is_ok_and(|t| {
                    t.lines().any(|l| l.trim() == "end")
                })
            }))
            .flatten()
            .and_then(|d| {
                let t = core::str::from_utf8(&d).ok()?;
                Some(crate::prefs::from_text(t).0.dock_size)
            });
            if committed && readback.is_some_and(|v| (v - 0.8).abs() < f32::EPSILON) {
                crate::println!("savetest: dock_size 0.8 written to the stick");
            } else {
                crate::println!("savetest: save FAILED (commit or readback)");
            }
        }
        crate::save_log();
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
        changed();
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
        self.note_sub();
        changed();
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
        changed();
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
        changed();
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
            self.note_sub();
            kept.push(home);
        }
        if let Some(s) = self.system.borrow_mut().as_mut() {
            s.bound.extend(kept.iter().copied());
        }
        if !kept.is_empty() {
            changed();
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
            soon: None,
            want: false,
        };
        let root = m.fs.root();
        m.dents.push(None);
        m.by_ino.insert(root, 0);
        if !system && !read_only && matches!(m.fs.kind(), "vfat" | "exfat") {
            m.sweep_aside();
        }
        if named_kind(m.fs.kind()) {
            NAMED.lock().push(vol);
        }
        names::clear();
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
        names::clear();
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
        names::clear();
        let sys = self.system.borrow();
        let s = sys.as_ref().ok_or(Error::NotFound)?;
        if s.read_only {
            return Err(Error::ReadOnly);
        }
        let dev = block::open(s.block).ok_or(Error::Gone)?;
        let mut fs = s.fs.take().ok_or(Error::Busy)?;
        let _ = fs.remove(s.dir, SWAPFILE_NEW);
        let free = fs.usage().map_or(0, |u| u.1);
        let fits = |size: u64| size == bytes || (size >= smallest && size < bytes && size >= bytes.min((free + size) / 4) & !((1 << 20) - 1));
        let found = fs.lookup(s.dir, SWAPFILE).ok().filter(|&i| !fresh && fs.meta(i).is_ok_and(|m| if exact { fits(m.size) } else { m.size >= smallest }));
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
        let r = {
            let sys = self.system.borrow();
            let s = sys.as_ref().ok_or(Error::NotFound)?;
            if s.read_only {
                return Err(Error::ReadOnly);
            }
            let mut fs = s.fs.take().ok_or(Error::Busy)?;
            write_whole(&mut **fs, s.dir, name, data)
        };
        self.after_raw();
        r
    }

    /// The size of a file on the volume this machine started from, in bytes.
    /// The install engine asks for each payload file before planning a volume
    /// around it, and never has the mount for the stick under its path.
    #[cfg(feature = "wyse")]
    pub fn boot_size(&self, path: &str) -> Result<Option<u64>, ()> {
        let sys = self.system.borrow();
        let Some(s) = sys.as_ref() else { return Ok(None) };
        let Some(mut fs) = s.fs.take() else { return Err(()) };
        let root = fs.root();
        let ino = follow(&mut **fs, root, path);
        let size = ino.and_then(|i| fs.meta(i).ok()).map(|m| m.size);
        Ok(size)
    }

    /// Read part of a file on the volume this machine started from. The read is
    /// bounded by the FAT driver's own maximum, so one call is one device
    /// command; the install engine calls it once per pass.
    #[cfg(feature = "wyse")]
    pub fn boot_read(&self, path: &str, off: u64, buf: &mut [u8]) -> Result<Result<usize, String>, ()> {
        let sys = self.system.borrow();
        let Some(s) = sys.as_ref() else {
            return Ok(Err(String::from("the volume this machine started from is gone")));
        };
        let Some(mut fs) = s.fs.take() else { return Err(()) };
        let root = fs.root();
        let r = follow(&mut **fs, root, path)
            .ok_or_else(|| String::from("no such file on the volume this machine started from"))
            .and_then(|ino| fs.read(ino, off, buf).map_err(|e| e.text().to_string()));
        drop(fs);
        match r {
            Err(e) => Ok(Err(e)),
            Ok(got) if got < buf.len() => Ok(Err(String::from("the file ended in the middle of a read"))),
            Ok(got) => Ok(Ok(got)),
        }
    }

    /// The block device the volume this machine started from is on.
    pub fn boot_block(&self) -> Option<u32> {
        self.system.borrow().as_ref().map(|s| s.block)
    }

    /// The label of the volume this machine started from, for the log line.
    #[cfg(feature = "wyse")]
    pub fn boot_label(&self) -> String {
        self.system.borrow().as_ref().map(|s| s.label.clone()).unwrap_or_default()
    }

    /// Eject every volume on one disk, for an install that is about to erase it.
    /// Refused if the system keeps files on any of them.
    #[cfg(feature = "wyse")]
    pub fn release_disk(&self, block_id: u32) -> Result<(), Error> {
        if self.disk_mounts().iter().any(|m| m.block == block_id && m.open.is_some()) {
            return Err(Error::Busy);
        }
        let here: Vec<(Id, bool)> = {
            let mounts = self.mounts.borrow();
            mounts.iter().filter(|m| m.block == block_id).map(|m| (m.root(), m.system || Some(m.vol) == self.store.get())).collect()
        };
        if self.boot_block() == Some(block_id) || here.iter().any(|&(_, held)| held) {
            return Err(Error::Busy);
        }
        // `eject` takes all the volumes of a disk together.
        here.first().map_or(Ok(()), |&(id, _)| self.eject(id).map(|_| ()))
    }

    /// The mount points of one disk, by block id, as paths. The same facts as
    /// the wyse-only [`disk_mounts`] but for any board, and the answer an
    /// explicit attach reports back.
    fn mounted_paths(&self, block_id: u32) -> Vec<String> {
        let mut out = Vec::new();
        for m in self.mounts.borrow().iter() {
            if m.block != block_id {
                continue;
            }
            let path = if vol_of(m.point) == 0 {
                ramfs::with(|fs| fs.path(m.point)).unwrap_or_default()
            } else {
                String::new()
            };
            if !path.is_empty() {
                out.push(if path.starts_with('/') { path } else { format!("/{path}") });
            }
        }
        out
    }

    /// Explicitly scan a disk and mount whatever data it now holds, the way a
    /// plug-in would, and report where it came up. The volume this machine runs
    /// from is never one: a machine does not ask to attach the disk it is on.
    /// A disk with no volumes up is read fresh; one already mounted is reported
    /// as it is, untouched.
    fn attach_disk(&self, block_id: u32) -> Result<String, String> {
        let dev = block::open(block_id).ok_or_else(|| format!("no disk {block_id} is attached"))?;
        let info = dev.info.clone();
        let parts = part::scan(&dev);
        // The firmware's record names the boot partition by its range and GUID.
        // The guess `attach` falls back on, any stick with a FAT partition,
        // would refuse the very disks this is for.
        #[cfg(feature = "wyse")]
        if crate::saved::match_partition(&parts).is_some() {
            return Err(String::from("that is the volume this machine starts from"));
        }
        #[cfg(not(feature = "wyse"))]
        if info.system {
            return Err(String::from("that is the volume this machine starts from"));
        }
        let already = self.mounted_paths(block_id);
        if !already.is_empty() {
            return Ok(already.join(", "));
        }
        for p in parts {
            if p.kind == PartKind::Efi {
                continue;
            }
            if let Ok(f) = fs::mount_any(dev.clone(), p.start, p.blocks, info.read_only) {
                self.mount(f, &info);
            }
        }
        let here = self.mounted_paths(block_id);
        if here.is_empty() {
            Err(String::from("the disk has no volume this machine can read"))
        } else {
            Ok(here.join(", "))
        }
    }

    /// Every mounted volume: the block device it is on, where it is mounted,
    /// and whether the system itself keeps files on it.
    #[cfg(feature = "wyse")]
    pub fn disk_mounts(&self) -> Vec<DiskMount> {
        let mut out = Vec::new();
        let mut vols = Vec::new();
        for m in self.mounts.borrow().iter() {
            let path = if vol_of(m.point) == 0 {
                ramfs::with(|fs| fs.path(m.point)).unwrap_or_default()
            } else {
                String::new()
            };
            vols.push(m.vol);
            out.push(DiskMount {
                block: m.block,
                path: if path.starts_with('/') { path } else { format!("/{path}") },
                held: m.system || Some(m.vol) == self.store.get(),
                open: None,
            });
        }
        // The path of an open file is looked up in the list of mounts, so the walk is over by now.
        for (m, vol) in out.iter_mut().zip(vols) {
            m.open = self.open_on(|v| v == vol);
        }
        out
    }

    /// The path of a file that something has open on one of these volumes.
    #[cfg(feature = "wyse")]
    fn open_on(&self, vol: impl Fn(usize) -> bool) -> Option<String> {
        let id = HELD.lock().iter().find(|(id, h)| h.0 > 0 && vol(vol_of(**id))).map(|(id, _)| *id)?;
        Some(self.path(id))
    }

    pub fn boot_files<R>(&self, f: impl FnOnce(&mut dyn FileSystem, Ino, bool) -> R) -> Option<R> {
        let r = {
            let sys = self.system.borrow();
            let s = sys.as_ref()?;
            let mut fs = s.fs.take()?;
            let root = fs.root();
            f(&mut **fs, root, s.read_only)
        };
        self.after_raw();
        Some(r)
    }

    fn note_sub(&self) {
        let vol = self.mounts.borrow().last().map(|m| m.vol);
        if let Some(vol) = vol
            && let Some(s) = self.system.borrow_mut().as_mut()
        {
            s.subs.push(vol);
        }
    }

    fn after_raw(&self) {
        names::clear();
        let vols = self.system.borrow().as_ref().map(|s| s.subs.clone()).unwrap_or_default();
        if vols.is_empty() {
            return;
        }
        let pick = |f: usize| vols.contains(&vol_of(f));
        task::flush_files(pick, &mut |f, at, d| self.store_at(f, at, d).is_ok());
        task::unmirror_files(pick);
        task::forget_files(|f| pick(f) && cached(f).is_none_or(|o| o.settle_clean()));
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
        changed();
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
            forget_vol(vol);
            overlay::forget(vol);
            layers::forget(vol);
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
            changed();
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
        changed();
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
        REMOTE.lock().push(self.next.get());
        self.add_mount(fs, point, name.clone(), &info, false, None, read_only);
        if let Some(m) = self.mounts.borrow_mut().last_mut() {
            m.made = true;
        }
        changed();
        Ok(format!("{VOLUMES}/{name}"))
    }

    pub fn eject_block(&self, block: u32) -> Result<String, Error> {
        let id = self.mounts.borrow().iter().find(|m| m.block == block && !m.system).map(Mount::root).ok_or(Error::NotFound)?;
        self.eject(id)
    }

    pub fn sync_all(&self) {
        let _ = self.sync_everything();
    }

    fn queued_on(&self, pick: impl Fn(usize) -> bool) -> Option<u64> {
        let mut until = None;
        for m in self.mounts.borrow_mut().iter_mut().filter(|m| pick(m.vol)) {
            if let Some(t) = m.fs.queued() {
                until = Some(until.map_or(t, |u: u64| u.max(t)));
            }
        }
        if pick(0)
            && let Some(s) = self.system.borrow().as_ref()
            && let Some(mut fs) = s.fs.take()
            && let Some(t) = fs.queued()
        {
            until = Some(until.map_or(t, |u: u64| u.max(t)));
        }
        until
    }

    pub fn sync_parked(&self) -> Synced {
        self.apply_touched();
        if !self.flush_volumes(|_| true) {
            return Synced::Done(Err(Error::Io));
        }
        match self.queued_on(|_| true) {
            Some(until) => Synced::Wait(until),
            None => Synced::Done(self.sync_everything()),
        }
    }

    pub fn unmount_ready(&self, root: Id) -> Option<u64> {
        self.apply_touched();
        let vol = vol_of(root);
        self.flush_volumes(|v| v == vol);
        self.queued_on(|v| v == vol)
    }

    pub fn sync_everything(&self) -> Result<(), Error> {
        self.apply_touched();
        let g = Flushing::at(5);
        let mut r = if task::flush_files(|_| true, &mut |id, at, data| self.store_at(id, at, data).is_ok()) { Ok(()) } else { Err(Error::Io) };
        drop(g);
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
        let _g = Flushing::at(5);
        task::flush_files(|id| pick(vol_of(id)), &mut |id, at, data| self.store_at(id, at, data).is_ok())
    }

    fn commit_wanted(&self) {
        let mut done = false;
        for m in self.mounts.borrow_mut().iter_mut().filter(|m| m.want) {
            match m.fs.start_sync() {
                Ok(fs::Started::Later) => continue,
                Ok(fs::Started::Done) | Err(_) => done = true,
                Ok(fs::Started::Flying) => {}
            }
            GROUPS.fetch_add(1, Ordering::Relaxed);
            m.want = false;
            m.dirty = None;
            m.soon = None;
        }
        if done {
            block::nudge();
        }
    }

    fn writeback(&self) {
        let now = timer::now();
        if now < NEXT_FLUSH.load(Ordering::Relaxed) {
            return;
        }
        let room = self.mounts.borrow_mut().iter_mut().filter_map(|m| m.fs.room()).min();
        let budget = room.map_or(FLUSH_PAGES, |r| FLUSH_PAGES.min(r * task::JOB_PAGES));
        if budget == 0 {
            return;
        }
        let charge = if room.is_some() { task::JOB_PAGES } else { 0 };
        let _g = Flushing::at(6);
        let more = task::flush_due(budget, charge, |id| vol_of(id) != 0, &mut |id, at, data| self.store_at(id, at, data).is_ok());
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
        changed();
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
        changed();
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
        changed();
        Ok(())
    }

    pub fn unmount(&self, root: Id, lazy: bool) -> Result<String, Error> {
        self.apply_touched();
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
        forget_vol(vol);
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
        changed();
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
        changed();
        Ok(())
    }
}

pub fn sync_all() {
    with(|fs: &mut Vfs| fs.sync_all());
}

pub fn sync() -> Result<(), Error> {
    let start = timer::now();
    loop {
        let late = timer::ticks_to_us(timer::now().saturating_sub(start)) > SYNC_PATIENCE_US;
        match with(|fs: &mut Vfs| if late { Synced::Done(fs.sync_everything()) } else { fs.sync_parked() }) {
            None => return Err(Error::Busy),
            Some(Synced::Done(r)) => return r,
            Some(Synced::Wait(until) | Synced::Ticket(until, _)) if crate::fiber::wait(until) => {}
            Some(Synced::Wait(_) | Synced::Ticket(..)) => return with(|fs: &mut Vfs| fs.sync_everything()).unwrap_or(Err(Error::Busy)),
        }
    }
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
            VOLUMES_ID.store(id, Ordering::Relaxed);
            let _ = r.set_mode(id, 0o755);
        }
    });
}

/// The Wyse storage slot, called from `devices::after_ready` on core 0
/// once, after the ready line. It processes the block events queued up
/// to the ready line: a stick that enumerated during the device phase
/// is claimed here, and its claim (`finish_system`) runs the settings
/// load, the persistence proof and the boot-log save. A stick that
/// enumerates later, from the run loop, is claimed by the run loop's
/// `poll` the same way - this slot exists for the early case only.
///
/// Cost: the partition scan (a handful of sector reads), once per boot
/// per device that was present at the ready line; a boot with no stick
/// does one scan per device and mounts nothing.
#[cfg(feature = "wyse")]
pub fn after_ready() {
    poll();
}

// Set by the system claim (finish_system) and consumed by poll: the
// post-claim work (the settings load, the savetest proof, the boot-log
// save) runs here, after the claim's VFS token is released, because a
// with-based call made while the claim still holds the token sees the
// file system as in use and skips (no load, no save).
#[cfg(feature = "wyse")]
static WYSE_POST_CLAIM: AtomicBool = AtomicBool::new(false);

/// The size of a file on the volume this machine started from. The install
/// engine plans a volume around the payload before it has any of it open.
#[cfg(feature = "wyse")]
pub fn boot_size(path: &str) -> Result<Option<u64>, ()> {
    VFS.take().map(|vfs| vfs.boot_size(path)).unwrap_or(Err(()))
}

/// Read part of a file on the volume this machine started from. Bounded by the
/// file system driver's own maximum, so one call is one device request.
#[cfg(feature = "wyse")]
pub fn boot_read(path: &str, off: u64, buf: &mut [u8]) -> Result<Result<usize, String>, ()> {
    VFS.take().map(|vfs| vfs.boot_read(path, off, buf)).unwrap_or(Err(()))
}

/// The block device the volume this machine started from is on.
pub fn boot_block() -> Option<u32> {
    VFS.take().and_then(|vfs| vfs.boot_block())
}

/// The label of the volume this machine started from, trimmed.
#[cfg(feature = "wyse")]
pub fn boot_label() -> String {
    VFS.take().map(|vfs| vfs.boot_label()).unwrap_or_default()
}

/// One mounted volume, as an install sees it.
#[cfg(feature = "wyse")]
pub struct DiskMount {
    pub block: u32,
    pub path: String,
    /// The system keeps files on it, so it cannot be ejected.
    pub held: bool,
    /// A file on it that a program has open.
    pub open: Option<String>,
}

/// Every mounted volume of every disk.
#[cfg(feature = "wyse")]
pub fn disk_mounts() -> Vec<DiskMount> {
    VFS.take().map(|vfs| vfs.disk_mounts()).unwrap_or_default()
}

/// Eject every volume on one disk, for an install that is about to erase it.
#[cfg(feature = "wyse")]
pub fn release_disk(block: u32) -> Result<(), &'static str> {
    match VFS.take() {
        Some(vfs) => vfs.release_disk(block).map_err(|e| e.text()),
        None => Err("the file system is busy; try again"),
    }
}

/// Mount a disk's volumes at the next poll, when the file system is free.
#[cfg(feature = "wyse")]
pub fn attach_later(block: u32) {
    FRESH.lock().push(block);
}

/// Mount a disk's volumes, on request. Says where they are.
pub fn attach(block: u32) -> Result<String, String> {
    match VFS.take() {
        Some(vfs) => vfs.attach_disk(block),
        None => Err(String::from("the file system is busy; try again")),
    }
}

pub fn poll() {
    let t = timer::now();
    block::poll();
    let t = ppart(0, t);
    crate::swap::poll();
    task::trim_files();
    let t = ppart(1, t);
    {
        let Some(v) = VFS.take() else { return };
        let mut block_changed = false;
        for e in block::take_events() {
            block_changed = true;
            match e {
                block::Event::Added(id) => v.attach(id),
                block::Event::Removed(id) => v.detach(id, false),
            }
        }
        // A disk that comes or goes without a volume changes the list too.
        if block_changed {
            changed();
        }
        #[cfg(feature = "wyse")]
        for id in core::mem::take(&mut *FRESH.lock()) {
            match v.attach_disk(id) {
                Ok(at) => println!("mount: the erased disk is mounted at {at}"),
                Err(e) => println!("mount: the erased disk was not mounted: {e}"),
            }
        }
        v.drop_orphans();
        v.sweep_layers();
        let t = ppart(2, t);
        if timer::now() >= NEXT_FLUSH.load(Ordering::Relaxed) {
            v.apply_touched();
        }
        let t = ppart(3, t);
        v.commit_wanted();
        let t = ppart(4, t);
        v.writeback();
        let t = ppart(5, t);
        v.check();
        ppart(6, t);
    }
    // The token is released here; the claim's post work can use it.
    #[cfg(feature = "wyse")]
    if WYSE_POST_CLAIM.swap(false, Ordering::AcqRel) {
        Vfs::post_claim();
    }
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
        if r.is_ok() {
            self.after_names(parent, name);
        }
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
            let t = timer::now();
            more |= fs.background(CHECK_BUDGET_US);
            ppart(7, t);
        }
        let after = timer::us_to_ticks(SYNC_AFTER_US);
        let now = timer::now();
        for m in self.mounts.borrow_mut().iter_mut() {
            if m.dirty.is_some_and(|t| now.saturating_sub(t) >= after) || m.soon.is_some_and(|d| now >= d) {
                TIMED.fetch_add(1, Ordering::Relaxed);
                let _ = m.sync_now();
            }
        }
        for m in self.mounts.borrow_mut().iter_mut().filter(|m| !m.system || m.union) {
            more |= m.fs.background(CHECK_BUDGET_US);
        }
        if CHECKING.swap(more, Ordering::Relaxed) && !more {
            changed();
            #[cfg(feature = "qemu-exit")]
            println!("vfs: background checks finished");
        }
    }
}
