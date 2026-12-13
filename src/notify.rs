use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::sync::SpinLock;

pub const IN_ACCESS: u32 = 0x1;
pub const IN_MODIFY: u32 = 0x2;
pub const IN_ATTRIB: u32 = 0x4;
pub const IN_CLOSE_WRITE: u32 = 0x8;
pub const IN_CLOSE_NOWRITE: u32 = 0x10;
pub const IN_OPEN: u32 = 0x20;
pub const IN_MOVED_FROM: u32 = 0x40;
pub const IN_MOVED_TO: u32 = 0x80;
pub const IN_CREATE: u32 = 0x100;
pub const IN_DELETE: u32 = 0x200;
pub const IN_DELETE_SELF: u32 = 0x400;
pub const IN_MOVE_SELF: u32 = 0x800;
pub const IN_UNMOUNT: u32 = 0x2000;
pub const IN_Q_OVERFLOW: u32 = 0x4000;
pub const IN_IGNORED: u32 = 0x8000;
pub const IN_ONLYDIR: u32 = 0x0100_0000;
pub const IN_DONT_FOLLOW: u32 = 0x0200_0000;
pub const IN_EXCL_UNLINK: u32 = 0x0400_0000;
pub const IN_MASK_CREATE: u32 = 0x1000_0000;
pub const IN_MASK_ADD: u32 = 0x2000_0000;
pub const IN_ISDIR: u32 = 0x4000_0000;
pub const IN_ONESHOT: u32 = 0x8000_0000;
pub const ALL_EVENTS: u32 = 0xfff;
const FLAGS: u32 = IN_ONLYDIR | IN_DONT_FOLLOW | IN_EXCL_UNLINK | IN_MASK_CREATE | IN_MASK_ADD | IN_ONESHOT;
const QUEUE_MAX: usize = 16384;
const WATCHES_MAX: usize = 8192;
const INSTANCES_MAX: usize = 128;
const HEAD: usize = 16;

const EINVAL: i64 = -22;
const EEXIST: i64 = -17;
const EMFILE: i64 = -24;
const ENOSPC: i64 = -28;

struct Watch {
    wd: i32,
    id: usize,
    mask: u32,
}

struct Pending {
    wd: i32,
    mask: u32,
    cookie: u32,
    name: String,
}

impl Pending {
    fn size(&self) -> usize {
        HEAD + if self.name.is_empty() { 0 } else { (self.name.len() + 1).next_multiple_of(HEAD) }
    }
}

struct Instance {
    key: u64,
    next: i32,
    watches: Vec<Watch>,
    queue: VecDeque<Pending>,
}

impl Instance {
    fn push(&mut self, wd: i32, mask: u32, cookie: u32, name: &str) {
        if self.queue.back().is_some_and(|t| t.wd == wd && t.mask == mask && t.cookie == cookie && t.name == name) {
            return;
        }
        if self.queue.len() >= QUEUE_MAX {
            if !self.queue.back().is_some_and(|t| t.mask == IN_Q_OVERFLOW) {
                self.queue.push_back(Pending { wd: -1, mask: IN_Q_OVERFLOW, cookie: 0, name: String::new() });
            }
            return;
        }
        self.queue.push_back(Pending { wd, mask, cookie, name: String::from(name) });
    }

    fn drop_where(&mut self, keep: impl Fn(&Watch) -> bool, first: u32) -> usize {
        let mut gone = 0;
        let mut k = 0;
        while k < self.watches.len() {
            if keep(&self.watches[k]) {
                k += 1;
                continue;
            }
            let w = self.watches.remove(k);
            if first != 0 && (first == IN_UNMOUNT || w.mask & first != 0) {
                self.push(w.wd, first, 0, "");
            }
            self.push(w.wd, IN_IGNORED, 0, "");
            gone += 1;
        }
        gone
    }
}

struct Registry {
    list: Vec<Instance>,
    key: u64,
    cookie: u32,
}

static REGISTRY: SpinLock<Registry> = SpinLock::new(Registry { list: Vec::new(), key: 0, cookie: 0 });
static WATCHED: AtomicUsize = AtomicUsize::new(0);
static EVENTS: AtomicU64 = AtomicU64::new(0);

pub fn events() -> u64 {
    EVENTS.load(Ordering::Relaxed)
}

fn woke() {
    EVENTS.fetch_add(1, Ordering::Relaxed);
}

pub fn active() -> bool {
    WATCHED.load(Ordering::Relaxed) > 0
}

pub fn watched(id: usize) -> bool {
    active() && REGISTRY.lock().list.iter().any(|i| i.watches.iter().any(|w| w.id == id))
}

pub fn ids() -> Vec<usize> {
    let mut out: Vec<usize> = REGISTRY.lock().list.iter().flat_map(|i| i.watches.iter().map(|w| w.id)).collect();
    out.sort_unstable();
    out.dedup();
    out
}

pub fn cookie() -> u32 {
    let mut r = REGISTRY.lock();
    r.cookie = r.cookie.wrapping_add(1).max(1);
    r.cookie
}

pub fn event(id: usize, mask: u32, cookie: u32, name: &str) {
    if !active() {
        return;
    }
    let mut r = REGISTRY.lock();
    let mut hit = false;
    let mut gone = 0;
    for inst in r.list.iter_mut() {
        let mut k = 0;
        while k < inst.watches.len() {
            let w = &inst.watches[k];
            if w.id != id || w.mask & mask & ALL_EVENTS == 0 {
                k += 1;
                continue;
            }
            let (wd, once) = (w.wd, w.mask & IN_ONESHOT != 0);
            inst.push(wd, mask, cookie, name);
            hit = true;
            if once {
                inst.watches.remove(k);
                inst.push(wd, IN_IGNORED, 0, "");
                gone += 1;
            } else {
                k += 1;
            }
        }
    }
    drop(r);
    WATCHED.fetch_sub(gone, Ordering::Relaxed);
    if hit {
        woke();
    }
}

pub fn gone(id: usize) {
    drop_matching(|w| w != id, IN_DELETE_SELF);
}

pub fn unmount(lost: impl Fn(usize) -> bool) {
    drop_matching(|w| !lost(w), IN_UNMOUNT);
}

fn drop_matching(keep: impl Fn(usize) -> bool, first: u32) {
    if !active() {
        return;
    }
    let mut r = REGISTRY.lock();
    let gone: usize = r.list.iter_mut().map(|i| i.drop_where(|w| keep(w.id), first)).sum();
    drop(r);
    if gone > 0 {
        WATCHED.fetch_sub(gone, Ordering::Relaxed);
        woke();
    }
}

pub fn rekey(old: usize, new: usize) {
    if !active() {
        return;
    }
    for inst in REGISTRY.lock().list.iter_mut() {
        for w in inst.watches.iter_mut().filter(|w| w.id == old) {
            w.id = new;
        }
    }
}

pub fn valid(mask: u32) -> bool {
    mask & (ALL_EVENTS | FLAGS | IN_UNMOUNT | IN_Q_OVERFLOW | IN_IGNORED | IN_ISDIR) != 0 && (mask & IN_MASK_ADD == 0 || mask & IN_MASK_CREATE == 0)
}

pub struct Handle(u64);

#[derive(Clone, Copy)]
pub struct HandleRef(u64);

impl HandleRef {
    pub fn ready(&self) -> Option<bool> {
        REGISTRY.lock().list.iter().find(|i| i.key == self.0).map(|i| !i.queue.is_empty())
    }
}

impl Handle {
    pub fn quick(&self) -> HandleRef {
        HandleRef(self.0)
    }

    pub fn new() -> Result<Handle, i64> {
        let mut r = REGISTRY.lock();
        if r.list.len() >= INSTANCES_MAX {
            return Err(EMFILE);
        }
        r.key += 1;
        let key = r.key;
        r.list.push(Instance { key, next: 1, watches: Vec::new(), queue: VecDeque::new() });
        Ok(Handle(key))
    }

    fn with<R>(&self, f: impl FnOnce(&mut Instance) -> R) -> Option<R> {
        REGISTRY.lock().list.iter_mut().find(|i| i.key == self.0).map(f)
    }

    pub fn add(&self, id: usize, mask: u32) -> Result<i32, i64> {
        if !valid(mask) {
            return Err(EINVAL);
        }
        let keep = mask & (ALL_EVENTS | IN_ONESHOT | IN_EXCL_UNLINK);
        let total: usize = REGISTRY.lock().list.iter().map(|i| i.watches.len()).sum();
        let r = self.with(|i| {
            if let Some(w) = i.watches.iter_mut().find(|w| w.id == id) {
                if mask & IN_MASK_CREATE != 0 {
                    return Err(EEXIST);
                }
                w.mask = if mask & IN_MASK_ADD != 0 { w.mask | keep } else { keep };
                return Ok((w.wd, false));
            }
            if total >= WATCHES_MAX {
                return Err(ENOSPC);
            }
            let wd = i.next;
            i.next = i.next.wrapping_add(1).max(1);
            i.watches.push(Watch { wd, id, mask: keep });
            Ok((wd, true))
        });
        let (wd, made) = r.unwrap_or(Err(EINVAL))?;
        if made {
            WATCHED.fetch_add(1, Ordering::Relaxed);
        }
        Ok(wd)
    }

    pub fn remove(&self, wd: i32) -> Result<(), i64> {
        let gone = self.with(|i| i.drop_where(|w| w.wd != wd, 0)).unwrap_or(0);
        if gone == 0 {
            return Err(EINVAL);
        }
        WATCHED.fetch_sub(gone, Ordering::Relaxed);
        woke();
        Ok(())
    }

    pub fn queued(&self) -> usize {
        self.with(|i| i.queue.iter().map(Pending::size).sum()).unwrap_or(0)
    }

    pub fn ready(&self) -> bool {
        self.with(|i| !i.queue.is_empty()).unwrap_or(false)
    }

    pub fn take(&self, room: usize) -> Result<Vec<u8>, i64> {
        self.with(|i| {
            let mut out = Vec::new();
            while let Some(e) = i.queue.front() {
                let size = e.size();
                if out.len() + size > room {
                    break;
                }
                out.extend_from_slice(&e.wd.to_le_bytes());
                out.extend_from_slice(&e.mask.to_le_bytes());
                out.extend_from_slice(&e.cookie.to_le_bytes());
                out.extend_from_slice(&((size - HEAD) as u32).to_le_bytes());
                out.extend_from_slice(e.name.as_bytes());
                out.resize(out.len() + size - HEAD - e.name.len(), 0);
                i.queue.pop_front();
            }
            if out.is_empty() && !i.queue.is_empty() { Err(EINVAL) } else { Ok(out) }
        })
        .unwrap_or(Ok(Vec::new()))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let mut r = REGISTRY.lock();
        let Some(at) = r.list.iter().position(|i| i.key == self.0) else { return };
        let inst = r.list.remove(at);
        drop(r);
        WATCHED.fetch_sub(inst.watches.len(), Ordering::Relaxed);
    }
}
