
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::alloc::Layout;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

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
    fn queues(&self) -> bool {
        false
    }
    fn queue(&mut self, _req: u64, _runs: &[(u64, u64, usize)], _write: bool) -> bool {
        false
    }
    fn room(&self) -> usize {
        0
    }
    fn depth(&self) -> usize {
        0
    }
    fn progress(&mut self, _done: &mut dyn FnMut(u64, bool)) {}
}

pub struct Buffer {
    at: usize,
    layout: Layout,
}

unsafe impl Send for Buffer {}

impl Buffer {
    pub fn new(len: usize) -> Option<Self> {
        let layout = Layout::from_size_align(len.max(1).next_multiple_of(4096), 4096).ok()?;
        let p = unsafe { alloc::alloc::alloc(layout) };
        (!p.is_null()).then_some(Buffer { at: p as usize, layout })
    }

    pub fn len(&self) -> usize {
        self.layout.size()
    }

    pub fn bytes(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.at as *const u8, self.len()) }
    }

    #[allow(dead_code)]
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.at as *mut u8, self.len()) }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe { alloc::alloc::dealloc(self.at as *mut u8, self.layout) }
    }
}

pub enum Finished {
    Read(Buffer),
    #[allow(dead_code)]
    Wrote(Buffer),
    Failed,
}

struct Request {
    id: u64,
    dev: Arc<Owned<Box<dyn Device>>>,
    buf: Buffer,
    jobs: usize,
    failed: bool,
    abandoned: bool,
    bytes: u64,
    began: u64,
    write: bool,
}

static REQUESTS: SpinLock<Vec<Request>> = SpinLock::new(Vec::new());
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);
static TICKS_PER_KB: AtomicU64 = AtomicU64::new(0);
static COMPLETIONS: AtomicU64 = AtomicU64::new(0);
const SLOWEST_KB_US: u64 = 40;
const SOONEST_US: u64 = 100;

static DEV: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

fn dev_part(i: usize, since: u64) {
    DEV[2 * i].fetch_add(1, Ordering::Relaxed);
    DEV[2 * i + 1].fetch_add(crate::timer::now().saturating_sub(since), Ordering::Relaxed);
}

pub fn device_ticks() -> u64 {
    (0..5).map(|i| DEV[2 * i + 1].load(Ordering::Relaxed)).sum()
}

pub fn dev_parts() -> [u64; 10] {
    core::array::from_fn(|i| if i % 2 == 1 { crate::timer::ticks_to_us(DEV[i].load(Ordering::Relaxed)) } else { DEV[i].load(Ordering::Relaxed) })
}

pub fn completions() -> u64 {
    COMPLETIONS.load(Ordering::Acquire)
}

pub fn nudge() {
    COMPLETIONS.fetch_add(1, Ordering::AcqRel);
}

pub fn busy() -> bool {
    REQUESTS.lock().iter().any(|r| r.jobs > 0)
}

pub fn poll() {
    let devs: Vec<Arc<Owned<Box<dyn Device>>>> = {
        let reqs = REQUESTS.lock();
        let mut devs: Vec<Arc<Owned<Box<dyn Device>>>> = Vec::new();
        for r in reqs.iter().filter(|r| r.jobs > 0) {
            if !devs.iter().any(|d| Arc::ptr_eq(d, &r.dev)) {
                devs.push(r.dev.clone());
            }
        }
        devs
    };
    let mut finished: Vec<(u64, bool)> = Vec::new();
    for d in devs {
        if let Some(mut dev) = d.take() {
            let t = crate::timer::now();
            dev.progress(&mut |req, ok| finished.push((req, ok)));
            dev_part(4, t);
        }
    }
    if finished.is_empty() {
        return;
    }
    let now = crate::timer::now();
    let mut reqs = REQUESTS.lock();
    for (req, ok) in finished {
        if let Some(r) = reqs.iter_mut().find(|r| r.id == req && r.jobs > 0) {
            r.jobs -= 1;
            r.failed |= !ok;
            if r.jobs == 0 && ok && !r.write {
                let per = now.saturating_sub(r.began) * 1024 / r.bytes.max(1);
                let old = TICKS_PER_KB.load(Ordering::Relaxed);
                TICKS_PER_KB.store(if old == 0 { per } else { (old * 7 + per) / 8 }, Ordering::Relaxed);
            }
        }
    }
    reqs.retain(|r| r.jobs > 0 || !r.abandoned);
    COMPLETIONS.fetch_add(1, Ordering::Release);
}

pub fn finished(id: u64) -> Option<Finished> {
    let mut reqs = REQUESTS.lock();
    let i = match reqs.iter().position(|r| r.id == id) {
        Some(i) if reqs[i].jobs > 0 => return None,
        Some(i) => i,
        None => return Some(Finished::Failed),
    };
    let r = reqs.swap_remove(i);
    Some(match (r.failed, r.write) {
        (true, _) => Finished::Failed,
        (false, false) => Finished::Read(r.buf),
        (false, true) => Finished::Wrote(r.buf),
    })
}

pub fn abandon(id: u64) {
    let mut reqs = REQUESTS.lock();
    if let Some(r) = reqs.iter_mut().find(|r| r.id == id) {
        r.abandoned = true;
    }
    reqs.retain(|r| r.jobs > 0 || !r.abandoned);
}

pub fn eta(id: u64) -> u64 {
    let reqs = REQUESTS.lock();
    let per = match TICKS_PER_KB.load(Ordering::Relaxed) {
        0 => crate::timer::us_to_ticks(SLOWEST_KB_US),
        t => t,
    };
    let mut ahead = 0;
    let mut began = crate::timer::now();
    for r in reqs.iter().filter(|r| r.jobs > 0) {
        ahead += r.bytes;
        if r.id == id {
            began = r.began;
            break;
        }
    }
    let soonest = crate::timer::now() + crate::timer::us_to_ticks(SOONEST_US);
    (began + ahead * per / 1024).max(soonest)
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
        let t = crate::timer::now();
        let r = self.dev.take().ok_or(Error::Busy)?.read(lba, buf);
        dev_part(0, t);
        r
    }

    pub fn write(&self, lba: u64, buf: &[u8]) -> Result<(), Error> {
        self.check(lba, buf.len())?;
        if self.info.read_only {
            return Err(Error::ReadOnly);
        }
        let mut dev = self.dev.take().ok_or(Error::Busy)?;
        #[cfg(feature = "qemu-exit")]
        trip(self.info.id, &mut **dev, lba, buf, self.info.block_size);
        let t = crate::timer::now();
        let r = dev.write(lba, buf);
        dev_part(1, t);
        r
    }

    pub fn flush(&self) -> Result<(), Error> {
        if self.gone.load(Ordering::Acquire) {
            return Err(Error::Gone);
        }
        let t = crate::timer::now();
        let r = self.dev.take().ok_or(Error::Busy)?.flush();
        dev_part(2, t);
        r
    }

    pub fn queues(&self) -> bool {
        !self.gone.load(Ordering::Acquire) && self.dev.take().is_some_and(|d| d.queues())
    }

    pub fn room(&self) -> usize {
        if self.gone.load(Ordering::Acquire) { 0 } else { self.dev.take().map_or(0, |d| d.room()) }
    }

    pub fn depth(&self) -> usize {
        if self.gone.load(Ordering::Acquire) { 0 } else { self.dev.take().map_or(0, |d| d.depth()) }
    }

    pub fn read_async(&self, runs: &[(u64, u64)], buf: Buffer) -> Result<u64, Buffer> {
        self.submit(runs, buf, false)
    }

    #[allow(dead_code)]
    pub fn write_async(&self, runs: &[(u64, u64)], buf: Buffer) -> Result<u64, Buffer> {
        if self.info.read_only {
            return Err(buf);
        }
        self.submit(runs, buf, true)
    }

    fn submit(&self, runs: &[(u64, u64)], buf: Buffer, write: bool) -> Result<u64, Buffer> {
        let bs = self.info.block_size;
        let total: u64 = runs.iter().map(|r| r.1).sum();
        if self.gone.load(Ordering::Acquire) || runs.is_empty() || total as usize * bs > buf.len() || runs.iter().any(|&(lba, n)| self.check(lba, n as usize * bs).is_err()) {
            return Err(buf);
        }
        let mut jobs = Vec::new();
        let mut at = buf.at;
        for &(lba, n) in runs {
            jobs.push((lba, n, at));
            at += n as usize * bs;
        }
        let id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
        let Some(mut dev) = self.dev.take() else { return Err(buf) };
        #[cfg(feature = "qemu-exit")]
        if write {
            for &(lba, n, at) in &jobs {
                trip(self.info.id, &mut **dev, lba, unsafe { core::slice::from_raw_parts(at as *const u8, n as usize * bs) }, bs);
            }
        }
        let t = crate::timer::now();
        let queued = dev.queue(id, &jobs, write);
        dev_part(3, t);
        if !queued {
            return Err(buf);
        }
        REQUESTS.lock().push(Request {
            id,
            dev: self.dev.clone(),
            buf,
            jobs: 1,
            failed: false,
            abandoned: false,
            bytes: total * bs as u64,
            began: crate::timer::now(),
            write,
        });
        drop(dev);
        Ok(id)
    }
}

#[cfg(feature = "qemu-exit")]
pub static TRIP: SpinLock<(u32, u64, u64)> = SpinLock::new((0, 0, 0));

#[cfg(feature = "qemu-exit")]
fn trip(id: u32, dev: &mut dyn Device, lba: u64, buf: &[u8], bs: usize) {
    let mut t = TRIP.lock();
    if t.0 != id {
        return;
    }
    t.1 += 1;
    if t.1 == t.2 {
        let keep = buf.len() / bs / 2 * bs;
        if keep > 0 {
            let _ = dev.write(lba, &buf[..keep]);
        }
        crate::println!("block: power cut at write {} ({} of {} blocks at {lba} reached the card)", t.1, keep / bs, buf.len() / bs);
        crate::semihost::exit(7);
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
