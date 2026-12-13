use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::block::{self, Buffer, Finished};
use crate::sync::SpinLock;
use crate::{smp, timer};

const MAX_LOADS: usize = 16;
const STALE_US: u64 = 5_000_000;
const PAGE: u64 = 4096;
const RETRY_US: u64 = 1_000;
const SAY_EVERY_US: u64 = 1_000_000;

#[derive(Clone, Copy, PartialEq)]
enum Key {
    File(usize),
    Swap,
}

struct Load {
    key: Key,
    first: u64,
    last: u64,
    req: u64,
    skip: usize,
    len: usize,
    issued: u64,
}

pub struct Data {
    pub buf: Buffer,
    pub first: u64,
    pub last: u64,
    skip: usize,
    len: usize,
}

impl Data {
    pub fn page(&self, j: u64, out: &mut [u8]) {
        let off = ((j - self.first) * PAGE) as usize;
        let n = self.len.saturating_sub(off).min(out.len());
        out[..n].copy_from_slice(&self.buf.bytes()[self.skip + off..self.skip + off + n]);
        out[n..].fill(0);
    }
}

pub enum Got {
    Data(Data),
    Wait,
    No,
}

static LOADS: SpinLock<Vec<Load>> = SpinLock::new(Vec::new());
static COUNT: AtomicUsize = AtomicUsize::new(0);
static ALLOWED: AtomicBool = AtomicBool::new(false);
static WAIT: AtomicU64 = AtomicU64::new(0);
static SEEN: AtomicU64 = AtomicU64::new(0);
static ISSUED: AtomicU64 = AtomicU64::new(0);
static WAITS: AtomicU64 = AtomicU64::new(0);
static CLAIMED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);

static WAIT_TICKS: AtomicU64 = AtomicU64::new(0);
static SWAP_ISSUED: AtomicU64 = AtomicU64::new(0);
static FELL_BACK: AtomicU64 = AtomicU64::new(0);
static SAID: AtomicU64 = AtomicU64::new(0);

pub fn fell_back(why: &str) {
    let n = FELL_BACK.fetch_add(1, Ordering::Relaxed) + 1;
    let now = timer::now().max(1);
    let last = SAID.load(Ordering::Relaxed);
    if last != 0 && now.saturating_sub(last) < timer::us_to_ticks(SAY_EVERY_US) {
        return;
    }
    SAID.store(now, Ordering::Relaxed);
    crate::println!("pagein: {why}; reading directly instead ({n} so far)");
}

pub fn fallbacks() -> u64 {
    FELL_BACK.load(Ordering::Relaxed)
}

pub fn stats() -> [u64; 6] {
    [ISSUED.load(Ordering::Relaxed), WAITS.load(Ordering::Relaxed), CLAIMED.load(Ordering::Relaxed), FAILED.load(Ordering::Relaxed), timer::ticks_to_us(WAIT_TICKS.load(Ordering::Relaxed)), SWAP_ISSUED.load(Ordering::Relaxed)]
}

pub fn spent(ticks: u64) {
    WAIT_TICKS.fetch_add(ticks, Ordering::Relaxed);
}

pub fn allow(on: bool) {
    if smp::core_id() == 0 {
        WAIT.store(0, Ordering::Relaxed);
        ALLOWED.store(on, Ordering::Relaxed);
    }
}

pub fn waiting() -> bool {
    smp::core_id() == 0 && WAIT.load(Ordering::Relaxed) != 0
}

pub fn allowed() -> bool {
    smp::core_id() == 0 && ALLOWED.load(Ordering::Relaxed)
}

pub fn retry_soon() {
    if smp::core_id() == 0 && WAIT.load(Ordering::Relaxed) == 0 {
        SEEN.store(block::completions(), Ordering::Relaxed);
        WAIT.store(timer::deadline_us(RETRY_US), Ordering::Relaxed);
    }
}

pub fn take_wait() -> Option<(u64, u64)> {
    if smp::core_id() != 0 {
        return None;
    }
    match WAIT.swap(0, Ordering::Relaxed) {
        0 => None,
        t => Some((t, SEEN.load(Ordering::Relaxed))),
    }
}

fn wait(until: u64) -> Got {
    WAITS.fetch_add(1, Ordering::Relaxed);
    SEEN.store(block::completions(), Ordering::Relaxed);
    WAIT.store(until.max(1), Ordering::Relaxed);
    Got::Wait
}

fn begin(key: Key, index: u64) -> Option<Got> {
    if smp::core_id() != 0 || !ALLOWED.load(Ordering::Relaxed) {
        return Some(Got::No);
    }
    let now = timer::now();
    {
        let mut loads = LOADS.lock();
        let stale = timer::us_to_ticks(STALE_US);
        let before = loads.len();
        loads.retain(|l| {
            let old = now.saturating_sub(l.issued) > stale;
            if old {
                block::abandon(l.req);
            }
            !old
        });
        COUNT.store(loads.len(), Ordering::Relaxed);
        before != loads.len()
    }
    .then(|| fell_back("a queued read took over 5 s and was dropped"));
    if COUNT.load(Ordering::Relaxed) > 0 {
        block::poll();
    }
    if let Some(got) = look(key, index) {
        return Some(got);
    }
    (LOADS.lock().len() >= MAX_LOADS).then_some(Got::No)
}

fn issue(key: Key, index: u64, dev: &block::Handle, runs: &[(u64, u64)], load: (u64, u64, usize, usize)) -> Got {
    if !dev.queues() {
        return Got::No;
    }
    let bytes: u64 = runs.iter().map(|r| r.1).sum::<u64>() * dev.info.block_size as u64;
    let Some(buf) = Buffer::new(bytes as usize) else {
        fell_back("no memory for a queued read");
        return Got::No;
    };
    let Ok(req) = dev.read_async(runs, buf) else {
        fell_back("the disk refused a queued read");
        return Got::No;
    };
    let (first, last, skip, len) = load;
    {
        let mut loads = LOADS.lock();
        loads.push(Load { key, first, last, req, skip, len, issued: timer::now() });
        COUNT.store(loads.len(), Ordering::Relaxed);
    }
    ISSUED.fetch_add(1, Ordering::Relaxed);
    if key == Key::Swap {
        SWAP_ISSUED.fetch_add(1, Ordering::Relaxed);
    }
    block::poll();
    look(key, index).unwrap_or(Got::No)
}

pub fn fetch(id: usize, index: u64, first: u64, last: u64) -> Got {
    fetch_mapped(id, index, first, last, &mut |at, want| crate::vfs::with(|v| v.block_map(id, at, want)).flatten())
}

pub fn fetch_mapped(id: usize, index: u64, first: u64, last: u64, map: &mut dyn FnMut(u64, usize) -> Option<crate::fs::Map>) -> Got {
    if let Some(got) = begin(Key::File(id), index) {
        return got;
    }
    let want = ((last - first + 1) * PAGE) as usize;
    let Some(map) = map(first * PAGE, want) else { return Got::No };
    issue(Key::File(id), index, &map.dev, &map.runs, (first, last, map.skip, map.len))
}

pub fn fetch_swap(first: u64, count: u64, slot: u64) -> Got {
    if let Some(got) = begin(Key::Swap, slot) {
        return got;
    }
    let Some((dev, lba, pages, spp)) = crate::swap::span(first, count) else { return Got::No };
    issue(Key::Swap, slot, &dev, &[(lba, pages * spp)], (first, first + pages - 1, 0, (pages * PAGE) as usize))
}

pub fn forget_swap(slot: u64) {
    if COUNT.load(Ordering::Relaxed) == 0 {
        return;
    }
    let mut loads = LOADS.lock();
    loads.retain(|l| {
        let hit = l.key == Key::Swap && (l.first..=l.last).contains(&slot);
        if hit {
            block::abandon(l.req);
        }
        !hit
    });
    COUNT.store(loads.len(), Ordering::Relaxed);
}

fn look(key: Key, index: u64) -> Option<Got> {
    let (l, done) = {
        let mut loads = LOADS.lock();
        let i = loads.iter().position(|l| l.key == key && (l.first..=l.last).contains(&index))?;
        match block::finished(loads[i].req) {
            None => {
                return Some(wait(block::eta(loads[i].req)));
            }
            Some(done) => {
                let l = loads.swap_remove(i);
                COUNT.store(loads.len(), Ordering::Relaxed);
                (l, done)
            }
        }
    };
    Some(match done {
        Finished::Read(buf) => {
            CLAIMED.fetch_add(1, Ordering::Relaxed);
            Got::Data(Data { buf, first: l.first, last: l.last, skip: l.skip, len: l.len })
        }
        Finished::Failed | Finished::Wrote(_) => {
            FAILED.fetch_add(1, Ordering::Relaxed);
            fell_back("a queued read failed");
            Got::No
        }
    })
}
