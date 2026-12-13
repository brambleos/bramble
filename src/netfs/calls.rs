use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use super::engine::Op;
use crate::fs::{Ino, Meta};
use crate::sync::SpinLock;
use crate::vfs::Error;
use crate::{fiber, smp, timer};

const STALE_US: u64 = 300_000_000;
const KERNEL: u64 = 1 << 63;
const POLL_US: u64 = 1_000;

#[derive(Clone, PartialEq, Debug)]
pub enum Key {
    Meta(Ino),
    List(Ino),
    Lookup(Ino, String),
    Read(Ino, u64, usize),
    Write(Ino, u64, usize),
    Truncate(Ino, u64),
    Create(Ino, String, u32),
    Remove(Ino, String),
    Rename(Ino, String, Ino, String),
    SetMtime(Ino, u64),
    SetMode(Ino, u32),
    SetOwner(Ino, u32, u32),
    Symlink(Ino, String, String),
    Readlink(Ino),
    Link(Ino, Ino, String),
    Usage,
}

#[derive(Clone, Debug)]
pub enum Out {
    Meta(Meta),
    List(Vec<(String, Ino)>),
    Ino(Ino),
    Data(Vec<u8>),
    Size(usize),
    Text(String),
    Usage(u64, u64),
    Unit,
}

struct Call {
    sig: u64,
    journal: Vec<(u32, Key, Result<Out, Error>)>,
    at: usize,
    pending: Vec<(u32, Op, usize, u64)>,
    since: u64,
}

static CALLER: AtomicU64 = AtomicU64::new(0);
static SIG: AtomicU64 = AtomicU64::new(0);
static BLOCKED: AtomicBool = AtomicBool::new(false);
static TOUCHED: AtomicBool = AtomicBool::new(false);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static NEXT_KERNEL: AtomicU64 = AtomicU64::new(1);
static CALLS: SpinLock<BTreeMap<u64, Call>> = SpinLock::new(BTreeMap::new());
static DROPPED: SpinLock<Vec<(u32, u64)>> = SpinLock::new(Vec::new());

pub fn signature(number: u64, args: &[u64], pc: u64) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ pc;
    for v in core::iter::once(number).chain(args.iter().copied()) {
        h = (h ^ v).wrapping_mul(0x100_0000_01b3).rotate_left(17);
    }
    h
}

pub struct Gate(u64, u64, bool, bool);

pub fn enter(who: u64, sig: u64) -> Gate {
    let before = Gate(CALLER.load(Ordering::Relaxed), SIG.load(Ordering::Relaxed), BLOCKED.load(Ordering::Relaxed), TOUCHED.load(Ordering::Relaxed));
    if smp::core_id() != 0 {
        return before;
    }
    CALLER.store(who, Ordering::Relaxed);
    SIG.store(sig, Ordering::Relaxed);
    BLOCKED.store(false, Ordering::Relaxed);
    TOUCHED.store(false, Ordering::Relaxed);
    if LIVE.load(Ordering::Relaxed) == 0 {
        return before;
    }
    let mut calls = CALLS.lock();
    let reset = match calls.get_mut(&who) {
        Some(c) if c.sig == sig => {
            c.at = 0;
            false
        }
        Some(_) => true,
        None => false,
    };
    if reset && let Some(c) = calls.remove(&who) {
        retire(c);
    }
    LIVE.store(calls.len(), Ordering::Relaxed);
    before
}

pub fn leave(gate: Gate, can_block: bool) -> bool {
    if smp::core_id() != 0 {
        return false;
    }
    let who = CALLER.swap(gate.0, Ordering::Relaxed);
    SIG.store(gate.1, Ordering::Relaxed);
    let blocked = BLOCKED.swap(gate.2, Ordering::Relaxed);
    let touched = TOUCHED.swap(gate.3, Ordering::Relaxed);
    if who == 0 || !touched {
        return false;
    }
    if blocked && can_block {
        return true;
    }
    let mut calls = CALLS.lock();
    if let Some(c) = calls.remove(&who) {
        retire(c);
    }
    LIVE.store(calls.len(), Ordering::Relaxed);
    false
}

pub fn kernel_id(tag: u64) -> u64 {
    KERNEL | (tag & !KERNEL)
}

pub fn attempt<R>(who: u64, f: impl FnOnce() -> R) -> Option<R> {
    let gate = enter(who, 1);
    let r = f();
    if leave(gate, true) { None } else { Some(r) }
}

pub fn abandon(who: u64) {
    let mut calls = CALLS.lock();
    if let Some(c) = calls.remove(&who) {
        retire(c);
    }
    LIVE.store(calls.len(), Ordering::Relaxed);
}

pub fn patient<R>(mut f: impl FnMut() -> R) -> R {
    if smp::core_id() != 0 || caller().is_some() {
        return f();
    }
    let who = kernel_id(NEXT_KERNEL.fetch_add(1, Ordering::Relaxed));
    loop {
        if let Some(r) = attempt(who, &mut f) {
            return r;
        }
        let until = timer::deadline_us(POLL_US);
        if !fiber::wait(until) {
            super::quiet(until);
        }
    }
}

fn retire(c: Call) {
    if c.pending.is_empty() {
        return;
    }
    let mut d = DROPPED.lock();
    d.extend(c.pending.into_iter().map(|(m, _, _, id)| (m, id)));
}

pub fn dropped(mount: u32) -> Vec<u64> {
    let mut d = DROPPED.lock();
    if d.is_empty() {
        return Vec::new();
    }
    let mine = d.iter().filter(|(m, _)| *m == mount).map(|(_, id)| *id).collect();
    d.retain(|(m, _)| *m != mount);
    mine
}

pub fn caller() -> Option<u64> {
    if smp::core_id() != 0 {
        return None;
    }
    let who = CALLER.load(Ordering::Relaxed);
    (who != 0).then_some(who)
}

pub fn blocked() -> bool {
    BLOCKED.load(Ordering::Relaxed)
}

pub fn block() {
    BLOCKED.store(true, Ordering::Relaxed);
}

fn with<R>(who: u64, f: impl FnOnce(&mut Call) -> R) -> R {
    TOUCHED.store(true, Ordering::Relaxed);
    let mut calls = CALLS.lock();
    let now = timer::now();
    if calls.len() > 64 {
        let old = timer::us_to_ticks(STALE_US);
        let gone: Vec<u64> = calls.iter().filter(|(_, c)| now.saturating_sub(c.since) > old).map(|(k, _)| *k).collect();
        for k in gone {
            if let Some(c) = calls.remove(&k) {
                retire(c);
            }
        }
    }
    let c = calls.entry(who).or_insert_with(|| Call { sig: SIG.load(Ordering::Relaxed), journal: Vec::new(), at: 0, pending: Vec::new(), since: now });
    let r = f(c);
    LIVE.store(calls.len(), Ordering::Relaxed);
    r
}

pub fn replay(who: u64, mount: u32, key: &Key) -> Option<Result<Out, Error>> {
    with(who, |c| {
        if c.at >= c.journal.len() {
            return None;
        }
        let (m, k, r) = &c.journal[c.at];
        if *m == mount && k == key {
            c.at += 1;
            return Some(r.clone());
        }
        c.journal.truncate(c.at);
        None
    })
}

pub fn record(who: u64, mount: u32, key: Key, r: &Result<Out, Error>) {
    with(who, |c| {
        c.journal.truncate(c.at);
        c.journal.push((mount, key, r.clone()));
        c.at = c.journal.len();
    });
}

pub fn pending(who: u64, mount: u32, op: &Op, len: usize) -> Option<u64> {
    with(who, |c| c.pending.iter().find(|(m, o, n, _)| *m == mount && *n == len && o == op).map(|p| p.3))
}

pub fn wait_for(who: u64, mount: u32, op: Op, len: usize, id: u64) {
    with(who, |c| c.pending.push((mount, op, len, id)));
}

pub fn got(who: u64, id: u64) {
    with(who, |c| c.pending.retain(|p| p.3 != id));
}
