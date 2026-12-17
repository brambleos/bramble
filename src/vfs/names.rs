use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use super::{GENERATION, Id, Kind};
use crate::sync::SpinLock;

const MOST: usize = 16384;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Attrs {
    pub id: Id,
    pub kind: Kind,
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub nlink: u32,
    pub size: u64,
    pub atime: u64,
    pub mtime: u64,
    pub ctime: u64,
    pub crosses: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Entry {
    Found(Attrs),
    Missing,
}

struct Name {
    name: Box<str>,
    to: Option<Id>,
}

struct Names {
    generation: u64,
    stamp: u64,
    names: BTreeMap<(Id, u64), Name>,
    attrs: BTreeMap<Id, Attrs>,
    verdicts: BTreeMap<Id, Option<bool>>,
}

static NAMES: SpinLock<Names> = SpinLock::new(Names { generation: 0, stamp: 0, names: BTreeMap::new(), attrs: BTreeMap::new(), verdicts: BTreeMap::new() });
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

fn hash(name: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in name.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

impl Names {
    fn current(&self) -> bool {
        self.generation == GENERATION.load(Ordering::Acquire)
    }

    fn name(&self, dir: Id, name: &str) -> Option<&Name> {
        self.names.get(&(dir, hash(name))).filter(|n| &*n.name == name)
    }

    fn changed(&mut self) {
        self.stamp = self.stamp.wrapping_add(1);
    }

    fn sync(&mut self) {
        let now = GENERATION.load(Ordering::Acquire);
        if self.generation != now {
            self.names.clear();
            self.attrs.clear();
            self.verdicts.clear();
            self.generation = now;
            self.changed();
        }
    }
}

fn counted<T>(found: Option<T>) -> Option<T> {
    let c = if found.is_some() { &HITS } else { &MISSES };
    c.fetch_add(1, Ordering::Relaxed);
    found
}

pub fn lookup(dir: Id, name: &str) -> Option<Entry> {
    let n = NAMES.lock();
    if !n.current() {
        return None;
    }
    let e = n.name(dir, name)?;
    match e.to {
        None => Some(Entry::Missing),
        Some(id) => n.attrs.get(&id).map(|a| Entry::Found(*a)),
    }
}

pub fn attrs(id: Id) -> Option<Attrs> {
    let n = NAMES.lock();
    counted(if n.current() { n.attrs.get(&id).copied() } else { None })
}

pub fn stamp() -> u64 {
    let mut n = NAMES.lock();
    n.sync();
    n.stamp
}

pub(super) fn find(dir: Id, name: &str) -> Option<Option<Id>> {
    let n = NAMES.lock();
    counted(if n.current() { n.name(dir, name).map(|e| e.to) } else { None })
}

pub(super) fn put_name(stamp: u64, dir: Id, name: &str, to: Option<Id>) {
    let mut n = NAMES.lock();
    n.sync();
    if n.stamp != stamp {
        return;
    }
    if n.names.len() >= MOST {
        n.names.clear();
    }
    n.names.insert((dir, hash(name)), Name { name: Box::from(name), to });
}

pub(super) fn put_attrs(stamp: u64, a: Attrs) {
    let mut n = NAMES.lock();
    n.sync();
    if n.stamp != stamp {
        return;
    }
    if n.attrs.len() >= MOST {
        n.attrs.clear();
    }
    n.attrs.insert(a.id, a);
}

pub fn forget_name(dir: Id, name: &str) {
    let mut n = NAMES.lock();
    n.changed();
    let key = (dir, hash(name));
    n.names.remove(&key);
}

pub fn forget_attrs(id: Id) {
    let mut n = NAMES.lock();
    n.changed();
    n.attrs.remove(&id);
    n.verdicts.remove(&id);
}

pub fn verdict(id: Id) -> Option<bool> {
    let n = NAMES.lock();
    if n.current() { n.verdicts.get(&id).copied().flatten() } else { None }
}

pub fn begin_verdict(id: Id) {
    let mut n = NAMES.lock();
    n.sync();
    if n.verdicts.len() >= MOST {
        n.verdicts.clear();
    }
    n.verdicts.insert(id, None);
}

pub fn keep_verdict(id: Id, v: bool) -> bool {
    let mut n = NAMES.lock();
    if n.current()
        && let Some(slot) = n.verdicts.get_mut(&id)
        && slot.is_none()
    {
        *slot = Some(v);
        return true;
    }
    false
}

pub fn forget_dir(dir: Id) {
    let mut n = NAMES.lock();
    n.changed();
    n.attrs.remove(&dir);
    n.verdicts.remove(&dir);
    let keys: Vec<(Id, u64)> = n.names.range((dir, 0)..=(dir, u64::MAX)).map(|(k, _)| *k).collect();
    for k in keys {
        n.names.remove(&k);
    }
}

pub fn clear() {
    let mut n = NAMES.lock();
    n.changed();
    n.names.clear();
    n.attrs.clear();
    n.verdicts.clear();
}

pub fn usage() -> (usize, usize, u64, u64) {
    let n = NAMES.lock();
    (n.names.len(), n.attrs.len(), HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

pub(super) struct Stale(pub(super) Id);

impl Drop for Stale {
    fn drop(&mut self) {
        forget_attrs(self.0);
    }
}

pub(super) struct Named {
    dirs: [Option<Id>; 2],
    name: Box<str>,
}

impl Named {
    pub(super) fn new(dirs: [Option<Id>; 2], name: &str) -> Named {
        Named { dirs, name: Box::from(name) }
    }
}

impl Drop for Named {
    fn drop(&mut self) {
        for d in self.dirs.into_iter().flatten() {
            forget_name(d, &self.name);
            forget_attrs(d);
        }
    }
}

pub(super) struct Removed(pub(super) Id);

impl Drop for Removed {
    fn drop(&mut self) {
        forget_dir(self.0);
    }
}
