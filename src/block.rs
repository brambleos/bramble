
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::sync::{Owned, SpinLock};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Error {
    Gone,
    Io,
    ReadOnly,
    Range,
    Busy,
}

impl Error {
    pub fn text(self) -> &'static str {
        match self {
            Error::Gone => "the device was removed",
            Error::Io => "input/output error",
            Error::ReadOnly => "the device is write-protected",
            Error::Range => "block outside the device",
            Error::Busy => "the device is busy",
        }
    }
}

pub trait Device: Send {
    fn block_size(&self) -> usize;
    fn blocks(&self) -> u64;
    fn read_only(&self) -> bool;
    fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), Error>;
    fn write(&mut self, lba: u64, buf: &[u8]) -> Result<(), Error>;
    fn flush(&mut self) -> Result<(), Error> {
        Ok(())
    }
}

#[derive(Clone)]
pub struct Info {
    pub id: u32,
    pub name: String,
    pub model: String,
    pub removable: bool,
    pub system: bool,
    pub block_size: usize,
    pub blocks: u64,
    pub read_only: bool,
}

impl Info {
    pub fn bytes(&self) -> u64 {
        self.blocks * self.block_size as u64
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Event {
    Added(u32),
    Removed(u32),
}

struct Entry {
    info: Info,
    dev: Arc<Owned<Box<dyn Device>>>,
    gone: Arc<AtomicBool>,
}

struct Registry {
    next: u32,
    entries: Vec<Entry>,
    events: VecDeque<Event>,
}

static REGISTRY: SpinLock<Registry> = SpinLock::new(Registry { next: 1, entries: Vec::new(), events: VecDeque::new() });

#[derive(Clone)]
pub struct Handle {
    pub info: Info,
    dev: Arc<Owned<Box<dyn Device>>>,
    gone: Arc<AtomicBool>,
}

impl Handle {
    fn check(&self, lba: u64, len: usize) -> Result<u64, Error> {
        if self.gone.load(Ordering::Acquire) {
            return Err(Error::Gone);
        }
        let bs = self.info.block_size;
        if len == 0 || !len.is_multiple_of(bs) {
            return Err(Error::Range);
        }
        let n = (len / bs) as u64;
        if lba.checked_add(n).is_none_or(|end| end > self.info.blocks) {
            return Err(Error::Range);
        }
        Ok(n)
    }

    pub fn read(&self, lba: u64, buf: &mut [u8]) -> Result<(), Error> {
        self.check(lba, buf.len())?;
        self.dev.take().ok_or(Error::Busy)?.read(lba, buf)
    }

    pub fn write(&self, lba: u64, buf: &[u8]) -> Result<(), Error> {
        self.check(lba, buf.len())?;
        if self.info.read_only {
            return Err(Error::ReadOnly);
        }
        self.dev.take().ok_or(Error::Busy)?.write(lba, buf)
    }

    pub fn flush(&self) -> Result<(), Error> {
        if self.gone.load(Ordering::Acquire) {
            return Err(Error::Gone);
        }
        self.dev.take().ok_or(Error::Busy)?.flush()
    }
}

pub const RAM_BASE: u32 = 0x746d_0000;
const RAM_BLOCK: usize = 4096;

static RAM_NEXT: AtomicU32 = AtomicU32::new(RAM_BASE);

struct Ram {
    blocks: u64,
    data: BTreeMap<u64, Box<[u8]>>,
}

impl Device for Ram {
    fn block_size(&self) -> usize {
        RAM_BLOCK
    }

    fn blocks(&self) -> u64 {
        self.blocks
    }

    fn read_only(&self) -> bool {
        false
    }

    fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), Error> {
        for (i, chunk) in buf.chunks_mut(RAM_BLOCK).enumerate() {
            match self.data.get(&(lba + i as u64)) {
                Some(b) => chunk.copy_from_slice(&b[..chunk.len()]),
                None => chunk.fill(0),
            }
        }
        Ok(())
    }

    fn write(&mut self, lba: u64, buf: &[u8]) -> Result<(), Error> {
        for (i, chunk) in buf.chunks(RAM_BLOCK).enumerate() {
            let at = lba + i as u64;
            if chunk.iter().all(|&b| b == 0) {
                self.data.remove(&at);
            } else {
                self.data.entry(at).or_insert_with(|| alloc::vec![0u8; RAM_BLOCK].into_boxed_slice())[..chunk.len()].copy_from_slice(chunk);
            }
        }
        Ok(())
    }
}

pub fn ram(name: &str, bytes: u64) -> Handle {
    let id = RAM_NEXT.fetch_add(1, Ordering::Relaxed);
    let blocks = bytes / RAM_BLOCK as u64;
    let dev: Box<dyn Device> = Box::new(Ram { blocks, data: BTreeMap::new() });
    let info = Info { id, name: String::from(name), model: String::from("RAM"), removable: false, system: false, block_size: RAM_BLOCK, blocks, read_only: false };
    Handle { info, dev: Arc::new(Owned::new(dev)), gone: Arc::new(AtomicBool::new(false)) }
}

pub fn add(name: &str, model: &str, removable: bool, dev: Box<dyn Device>) -> u32 {
    insert(name, model, removable, false, dev)
}

pub fn add_system(name: &str, model: &str, dev: Box<dyn Device>) -> u32 {
    insert(name, model, false, true, dev)
}

fn insert(name: &str, model: &str, removable: bool, system: bool, dev: Box<dyn Device>) -> u32 {
    let mut r = REGISTRY.lock();
    let id = r.next;
    r.next += 1;
    let info = Info {
        id,
        name: String::from(name),
        model: String::from(model),
        removable,
        system,
        block_size: dev.block_size(),
        blocks: dev.blocks(),
        read_only: dev.read_only(),
    };
    r.entries.push(Entry { info, dev: Arc::new(Owned::new(dev)), gone: Arc::new(AtomicBool::new(false)) });
    r.events.push_back(Event::Added(id));
    id
}

pub fn size_text(bytes: u128) -> String {
    for (unit, name) in [(1_000_000_000_000u128, "TB"), (1_000_000_000, "GB"), (1_000_000, "MB"), (1_000, "kB")] {
        if bytes >= unit {
            let tenths = (bytes * 10 + unit / 2) / unit;
            return alloc::format!("{}.{} {name}", tenths / 10, tenths % 10);
        }
    }
    alloc::format!("{bytes} bytes")
}

pub fn remove(id: u32) {
    let mut r = REGISTRY.lock();
    if let Some(i) = r.entries.iter().position(|e| e.info.id == id) {
        let e = r.entries.remove(i);
        e.gone.store(true, Ordering::Release);
        r.events.push_back(Event::Removed(id));
    }
}

pub fn take_events() -> Vec<Event> {
    REGISTRY.lock().events.drain(..).collect()
}

pub fn list() -> Vec<Info> {
    REGISTRY.lock().entries.iter().map(|e| e.info.clone()).collect()
}

pub fn open(id: u32) -> Option<Handle> {
    let r = REGISTRY.lock();
    let e = r.entries.iter().find(|e| e.info.id == id)?;
    Some(Handle { info: e.info.clone(), dev: e.dev.clone(), gone: e.gone.clone() })
}
