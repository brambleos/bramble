use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::sync::SpinLock;

const BUCKETS: usize = 256;
const IDLE: u32 = 0;
const QUEUED: u32 = 1;
const WOKEN: u32 = 2;
pub const ALL_BITS: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub space: u64,
    pub addr: u64,
}

impl Key {
    pub fn private(space: u64, addr: u64) -> Self {
        Key { space, addr }
    }

    pub fn shared(key: u64) -> Self {
        Key { space: 0, addr: key }
    }

    pub fn is_shared(&self) -> bool {
        self.space == 0
    }

    fn bucket(&self) -> usize {
        let mixed = (self.addr >> 2) ^ self.space.rotate_left(17);
        (mixed.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as usize % BUCKETS
    }
}

pub struct Sleeper {
    state: AtomicU32,
    bits: AtomicU32,
    space: AtomicU64,
    addr: AtomicU64,
    core: AtomicUsize,
}

impl Sleeper {
    pub fn new() -> Arc<Sleeper> {
        Arc::new(Sleeper { state: AtomicU32::new(IDLE), bits: AtomicU32::new(ALL_BITS), space: AtomicU64::new(0), addr: AtomicU64::new(0), core: AtomicUsize::new(0) })
    }

    pub fn woken(&self) -> bool {
        self.state.load(Ordering::SeqCst) == WOKEN
    }

    pub fn hand_to_core0(&self) -> bool {
        self.core.store(0, Ordering::SeqCst);
        !self.woken()
    }

    fn key(&self) -> Key {
        Key { space: self.space.load(Ordering::Relaxed), addr: self.addr.load(Ordering::Relaxed) }
    }
}

struct Bucket(Vec<Arc<Sleeper>>);

static TABLE: [SpinLock<Bucket>; BUCKETS] = [const { SpinLock::new(Bucket(Vec::new())) }; BUCKETS];
static WAKES: AtomicU64 = AtomicU64::new(0);
pub const WOKE_RING: usize = 256;
static WOKE: AtomicU64 = AtomicU64::new(0);
static WOKE_KEYS: [AtomicUsize; WOKE_RING] = [const { AtomicUsize::new(0) }; WOKE_RING];
static WOKE_SEQS: [AtomicU64; WOKE_RING] = [const { AtomicU64::new(0) }; WOKE_RING];

fn record_woken(s: &Arc<Sleeper>) {
    let n = WOKE.fetch_add(1, Ordering::AcqRel);
    let i = n as usize % WOKE_RING;
    WOKE_KEYS[i].store(Arc::as_ptr(s) as usize, Ordering::Release);
    WOKE_SEQS[i].store(n + 1, Ordering::Release);
}

pub fn woke() -> u64 {
    WOKE.load(Ordering::Acquire)
}

pub fn woke_at(n: u64) -> Option<usize> {
    let i = n as usize % WOKE_RING;
    let seq = WOKE_SEQS[i].load(Ordering::Acquire);
    let key = WOKE_KEYS[i].load(Ordering::Acquire);
    (seq == n + 1 && WOKE_SEQS[i].load(Ordering::Acquire) == seq).then_some(key)
}

pub enum Queued {
    Yes,
    Changed,
    Fault,
    NoMemory,
}

pub fn wait(me: &Arc<Sleeper>, key: Key, bits: u32, expect: u32, core: usize, read: impl FnOnce() -> Option<u32>) -> Queued {
    finish(me);
    let mut b = TABLE[key.bucket()].lock();
    match read() {
        None => return Queued::Fault,
        Some(v) if v != expect => return Queued::Changed,
        Some(_) => {}
    }
    if b.0.try_reserve(1).is_err() {
        return Queued::NoMemory;
    }
    me.space.store(key.space, Ordering::Relaxed);
    me.addr.store(key.addr, Ordering::Relaxed);
    me.bits.store(bits, Ordering::Relaxed);
    me.core.store(core, Ordering::SeqCst);
    me.state.store(QUEUED, Ordering::SeqCst);
    b.0.push(me.clone());
    Queued::Yes
}

fn take(b: &mut Bucket, key: Key, bits: u32, limit: u32, core0: &mut bool) -> u32 {
    let mut n = 0;
    let mut i = 0;
    while i < b.0.len() && n < limit {
        let s = &b.0[i];
        if s.key() != key || s.bits.load(Ordering::Relaxed) & bits == 0 {
            i += 1;
            continue;
        }
        let s = b.0.remove(i);
        s.state.store(WOKEN, Ordering::SeqCst);
        if s.core.load(Ordering::SeqCst) == 0 {
            *core0 = true;
            record_woken(&s);
        }
        n += 1;
    }
    n
}

fn notify(core0: bool) {
    WAKES.fetch_add(1, Ordering::Relaxed);
    if core0 {
        crate::smp::note();
    }
    crate::smp::signal();
}

pub fn wake(key: Key, limit: u32, bits: u32) -> u32 {
    if limit == 0 {
        return 0;
    }
    let mut core0 = false;
    let n = {
        let mut b = TABLE[key.bucket()].lock();
        take(&mut b, key, bits, limit, &mut core0)
    };
    if n > 0 {
        notify(core0);
    }
    n
}

/// Takes one named thread off the waiters of a key. A priority-inheriting lock
/// goes to the best of the threads waiting, not to whichever the hash meets
/// first, so the one to wake is known by then and only that one is stirred.
/// The cost is a wake of one, and a program that never asks for the protocol
/// never comes here.
pub fn wake_one(key: Key, me: &Arc<Sleeper>) -> bool {
    let mut core0 = false;
    let found = {
        let mut b = TABLE[key.bucket()].lock();
        let Some(at) = b.0.iter().position(|s| s.key() == key && Arc::ptr_eq(s, me)) else { return false };
        let s = b.0.remove(at);
        s.state.store(WOKEN, Ordering::SeqCst);
        if s.core.load(Ordering::SeqCst) == 0 {
            core0 = true;
            record_woken(&s);
        }
        true
    };
    if found {
        notify(core0);
    }
    found
}

pub fn requeue(from: Key, to: Key, wake: u32, limit: u32, check: Option<(u32, &dyn Fn() -> Option<u32>)>) -> Result<(u32, u32), Queued> {
    let (a, b) = (from.bucket(), to.bucket());
    let mut core0 = false;
    let result = if a == b {
        let mut one = TABLE[a].lock();
        if let Some((expect, read)) = check {
            match read() {
                None => return Err(Queued::Fault),
                Some(v) if v != expect => return Err(Queued::Changed),
                Some(_) => {}
            }
        }
        let woke = take(&mut one, from, ALL_BITS, wake, &mut core0);
        let mut moved = 0;
        for s in one.0.iter() {
            if moved >= limit {
                break;
            }
            if s.key() == from {
                s.space.store(to.space, Ordering::Relaxed);
                s.addr.store(to.addr, Ordering::Relaxed);
                moved += 1;
            }
        }
        (woke, moved)
    } else {
        let (mut first, mut second) = if a < b { (TABLE[a].lock(), TABLE[b].lock()) } else { (TABLE[b].lock(), TABLE[a].lock()) };
        let (src, dst) = if a < b { (&mut *first, &mut *second) } else { (&mut *second, &mut *first) };
        if let Some((expect, read)) = check {
            match read() {
                None => return Err(Queued::Fault),
                Some(v) if v != expect => return Err(Queued::Changed),
                Some(_) => {}
            }
        }
        let woke = take(src, from, ALL_BITS, wake, &mut core0);
        let mut moved = 0;
        let mut i = 0;
        while i < src.0.len() && moved < limit {
            if src.0[i].key() != from || dst.0.try_reserve(1).is_err() {
                i += 1;
                continue;
            }
            let s = src.0.remove(i);
            s.space.store(to.space, Ordering::Relaxed);
            s.addr.store(to.addr, Ordering::Relaxed);
            dst.0.push(s);
            moved += 1;
        }
        (woke, moved)
    };
    if result.0 > 0 {
        notify(core0);
    }
    Ok(result)
}

pub fn finish(me: &Sleeper) -> bool {
    loop {
        match me.state.load(Ordering::SeqCst) {
            IDLE => return false,
            WOKEN => {
                me.state.store(IDLE, Ordering::SeqCst);
                return true;
            }
            _ => {}
        }
        let key = me.key();
        let mut b = TABLE[key.bucket()].lock();
        if me.key() != key {
            continue;
        }
        match me.state.load(Ordering::SeqCst) {
            QUEUED => {
                let Some(at) = b.0.iter().position(|s| core::ptr::eq(&**s, me)) else { continue };
                drop(b.0.remove(at));
                me.state.store(IDLE, Ordering::SeqCst);
                return false;
            }
            WOKEN => {
                me.state.store(IDLE, Ordering::SeqCst);
                return true;
            }
            _ => return false,
        }
    }
}

pub fn wakes() -> u64 {
    WAKES.load(Ordering::Relaxed)
}
