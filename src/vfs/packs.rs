use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{OnceCell, RefCell};

use super::human;
use crate::fs::cpio::{self, Cpio};
use crate::fs::pkgimg::Span;
use crate::fs::{FileSystem, Ino, bfs};
use crate::sync::SpinLock;
use crate::{block, println};

pub const PACKS: &str = "bramble-packages.cpio";
const CHUNK: usize = 4 << 20;

static OPENED: SpinLock<Option<(Cpio, Option<Span>)>> = SpinLock::new(None);

pub(super) fn open(fat: &mut dyn FileSystem, root: Ino, dev: &block::Handle, device: &str) {
    *OPENED.lock() = None;
    let Ok(ino) = fat.lookup(root, PACKS) else {
        // A whole sentence per board: the Pi prints the line it always has.
        if cfg!(feature = "wyse") {
            println!("mount: {device}: no {PACKS} on the disk, so it brings no packages to install");
        } else {
            println!("mount: {device}: no {PACKS} on the card, so it brings no packages to install");
        }
        return;
    };
    let size = fat.meta(ino).map(|m| m.size).unwrap_or(0);
    let ext = fat.extents(ino);
    let span = ext.as_ref().ok().and_then(|e| Span::new(dev.clone(), e, 0, size).ok());
    let opened = ext.and_then(|ext| bfs::Dev::new(dev.clone(), &ext)).and_then(|d| cpio::mount(d, size, "Packages"));
    let mut packs = match opened {
        Ok(p) => p,
        Err(e) => {
            if cfg!(feature = "wyse") {
                println!("mount: {device}: {PACKS} could not be read ({}), so the disk brings no packages to install", e.text());
            } else {
                println!("mount: {device}: {PACKS} could not be read ({}), so the card brings no packages to install", e.text());
            }
            return;
        }
    };
    let root = packs.root();
    let count = packs.lookup(root, "preinstall").and_then(|d| packs.list(d)).map_or(0, |l| l.iter().filter(|(n, _)| n.ends_with(".app")).count());
    println!("mount: {device}: {PACKS} holds {count} packages ({})", human(size));
    *OPENED.lock() = Some((packs, span));
}

pub struct Packed {
    packs: Rc<RefCell<Cpio>>,
    whole: Option<Span>,
    ino: Ino,
    size: u64,
    name: String,
    data: OnceCell<&'static [u8]>,
}

pub fn packed(dir: &str) -> BTreeMap<String, Packed> {
    let mut found = BTreeMap::new();
    let Some((mut packs, whole)) = OPENED.lock().take() else { return found };
    let root = packs.root();
    let Ok(list) = packs.lookup(root, dir.trim_end_matches('/')).and_then(|d| packs.list(d)) else { return found };
    let sizes: Vec<(String, Ino, u64)> = list.into_iter().filter_map(|(n, ino)| packs.meta(ino).ok().filter(|m| !m.dir).map(|m| (n, ino, m.size))).collect();
    let packs = Rc::new(RefCell::new(packs));
    for (name, ino, size) in sizes {
        found.insert(name.clone(), Packed { packs: packs.clone(), whole: whole.clone(), ino, size, name, data: OnceCell::new() });
    }
    found
}

impl Packed {
    fn fill(&self, buf: &mut [u8]) -> bool {
        let mut packs = self.packs.borrow_mut();
        let mut at = 0;
        while at < buf.len() {
            let end = (at + CHUNK).min(buf.len());
            match packs.read(self.ino, at as u64, &mut buf[at..end]) {
                Ok(n) if n == end - at => at = end,
                Ok(_) => {
                    println!("pkg: {} in {PACKS} ends early", self.name);
                    return false;
                }
                Err(e) => {
                    println!("pkg: {} could not be read from {PACKS} ({})", self.name, e.text());
                    return false;
                }
            }
            crate::power::watchdog_pet(crate::WATCHDOG_SECONDS);
        }
        true
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn span(&self) -> Option<Span> {
        let (at, size) = self.packs.borrow().place(self.ino)?;
        self.whole.as_ref()?.part(at, size).filter(|s| s.len() == self.size)
    }

    pub fn read_at(&self, at: u64, buf: &mut [u8]) -> bool {
        self.packs.borrow_mut().read(self.ino, at, buf).is_ok_and(|n| n == buf.len())
    }

    pub fn head(&self, len: usize) -> Vec<u8> {
        let mut buf = alloc::vec![0u8; len.min(self.size as usize)];
        if self.fill(&mut buf) { buf } else { Vec::new() }
    }

    pub fn read(&self) -> Option<Vec<u8>> {
        let mut buf = Vec::new();
        if buf.try_reserve_exact(self.size as usize).is_err() {
            println!("pkg: {} in {PACKS} needs {} of memory, more than is free", self.name, human(self.size));
            return None;
        }
        buf.resize(self.size as usize, 0);
        self.fill(&mut buf).then_some(buf)
    }

    pub fn data(&self) -> &'static [u8] {
        self.data.get_or_init(|| self.read().map_or(&[][..], |v| v.leak()))
    }
}
