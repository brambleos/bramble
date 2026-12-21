mod area;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

pub use area::{Kind, MIN_PAGES, PAGE, header};
use area::Area;

use crate::process::{self, Process};
use crate::sync::{Owned, SpinLock};
use crate::{block, heap, println, timer, vfs};

pub const BATCH: usize = 32;
pub const CONF: &str = "swap.conf";
const AREAS: usize = 8;
const SHIFT: u32 = 32;
const LOW_SHIFT: u64 = 7;
const MIN_FLOOR: u64 = 2 << 20;
const MIN_CEILING: u64 = 16 << 20;
const DYING_US: u64 = 3_000_000;
/// How long one background poll may spend looking for pages to evict.
const SCAN_BUDGET_US: u64 = 1_200;
const FUTILE_US: u64 = 50_000;
const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
const SMALLEST: u64 = 64 << 20;
const YIELD_US: u64 = 10_000_000;
/// How long a synchronous transfer waits for a device another core is inside, before
/// it reports the failure. A device that is merely busy is not a failed area.
const BUSY_US: u64 = 1_000_000;

struct Areas {
    list: [Option<Area>; AREAS],
    next: i32,
}

static LIST: SpinLock<Areas> = SpinLock::new(Areas { list: [const { None }; AREAS], next: -1 });
static STAGE: Owned<Vec<u8>> = Owned::new(Vec::new());
/// Staging buffers for asynchronous writes: a pool of two, each one batch. A write
/// takes one into its block request and the completion returns it, so at most two
/// batches (64 pages) are ever in flight and the pool is the bound on the queue.
static STAGES: SpinLock<Vec<block::Buffer>> = SpinLock::new(Vec::new());
static STAGES_TOTAL: AtomicUsize = AtomicUsize::new(0);
/// A slot whose data is also in RAM: the frame it was written from. While `writing`
/// the write is in flight and the frame belongs to that request, which frees it on
/// completion; a fault on the slot copies from the frame, never from the device,
/// which has not got the data yet. After a failed write `writing` is false and the
/// frame is the slot's only copy: it stays until the slot's last reference goes.
struct Held {
    frame: u64,
    writing: bool,
}

/// Lock order: `LIST` (the slot table), then `HELD`. `FLIGHTS` is taken first, around
/// the submit, and nothing takes it inside either of the other two.
static HELD: SpinLock<BTreeMap<u64, Held>> = SpinLock::new(BTreeMap::new());
static HELD_N: AtomicUsize = AtomicUsize::new(0);
/// Writes in flight, by block request id: the slots each carries.
static FLIGHTS: SpinLock<BTreeMap<u64, Vec<u64>>> = SpinLock::new(BTreeMap::new());
/// Set by `poll` while core 0 reclaims in the background. Only then may a write be
/// handed to the device and left in flight: a thread that is short of memory
/// itself needs the frames back now, so it writes and waits, as before.
static ASYNC_OK: AtomicBool = AtomicBool::new(false);
static BUSY: AtomicBool = AtomicBool::new(false);
static FUTILE: AtomicU64 = AtomicU64::new(0);
static DYING: SpinLock<Option<(u32, u64)>> = SpinLock::new(None);
static PROTECTED: SpinLock<Vec<u32>> = SpinLock::new(Vec::new());
static WARNED: AtomicBool = AtomicBool::new(false);
static ASKING: AtomicU32 = AtomicU32::new(0);
static IO: AtomicU64 = AtomicU64::new(0);
static GATE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Setting {
    Auto,
    Off,
    Size(u64),
}

pub struct Shown {
    pub name: String,
    pub partition: bool,
    pub size: u64,
    pub used: u64,
    pub priority: i32,
    pub failed: bool,
}

fn split(slot: u64) -> (usize, u64) {
    ((slot >> SHIFT) as usize, slot & ((1 << SHIFT) - 1))
}

pub fn area_of(slot: u64) -> usize {
    split(slot).0
}

pub fn free_memory() -> u64 {
    let (used, size) = heap::usage();
    size.saturating_sub(used) as u64
}

pub fn marks() -> (u64, u64, u64) {
    let (_, size) = heap::usage();
    let min = (size as u64 >> LOW_SHIFT).clamp(MIN_FLOOR, MIN_CEILING);
    (min, min * 2, min * 4)
}

pub fn roomy() -> bool {
    let (total, free) = totals();
    free * 2 > total
}

pub fn active() -> bool {
    LIST.lock().list.iter().flatten().any(Area::usable)
}

pub fn totals() -> (u64, u64) {
    let l = LIST.lock();
    l.list.iter().flatten().fold((0, 0), |(t, f), a| (t + (a.pages - 1) * PAGE, f + if a.failed { 0 } else { a.free() * PAGE }))
}

pub fn list() -> Vec<Shown> {
    LIST.lock()
        .list
        .iter()
        .flatten()
        .map(|a| Shown { name: a.name.clone(), partition: a.kind == Kind::Partition, size: (a.pages - 1) * PAGE, used: a.used * PAGE, priority: a.priority, failed: a.failed })
        .collect()
}

pub fn process_limit(free: u64) -> u64 {
    match totals() {
        (0, _) => free / 2,
        (_, swap_free) => heap::usage().1 as u64 + swap_free,
    }
}

pub fn holds(id: usize) -> bool {
    LIST.lock().list.iter().flatten().any(|a| a.file == Some(id))
}

pub fn files() -> Vec<usize> {
    LIST.lock().list.iter().flatten().filter_map(|a| a.file).collect()
}

pub fn uses_block(block: u32) -> bool {
    LIST.lock().list.iter().flatten().any(|a| a.dev.info.id == block)
}

pub fn alloc(want: usize, out: &mut Vec<u64>) -> usize {
    let mut l = LIST.lock();
    let mut got = 0;
    while got < want {
        let best = l.list.iter().enumerate().filter_map(|(i, a)| a.as_ref().filter(|a| a.usable()).map(|a| (i, a.priority))).max_by_key(|&(i, p)| (p, usize::MAX - i));
        let Some((i, _)) = best else { break };
        let Some(a) = l.list[i].as_mut() else { break };
        let n = a.take(want - got, (i as u64) << SHIFT, out);
        if n == 0 {
            break;
        }
        got += n;
    }
    got
}

pub fn dup(slot: u64) {
    let (i, p) = split(slot);
    if let Some(Some(a)) = LIST.lock().list.get_mut(i) {
        a.dup(p);
    }
}

pub fn free(slot: u64) {
    crate::task::pagein::forget_swap(slot);
    let (i, p) = split(slot);
    let mut frame = None;
    // The slot table's lock is held across the look at HELD, so a completion cannot
    // run between the read of `writing` and the count change: it needs the same lock
    // to settle the slot.
    if let Some(Some(a)) = LIST.lock().list.get_mut(i) {
        let held = HELD_N.load(Ordering::Relaxed) > 0;
        let writing = held && HELD.lock().get(&slot).is_some_and(|h| h.writing);
        a.put(p, writing);
        if held && !writing && a.is_free(p) {
            frame = HELD.lock().remove(&slot).map(|h| h.frame);
            if frame.is_some() {
                HELD_N.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
    if let Some(f) = frame {
        crate::task::release_frame(f);
    }
}

pub fn span(slot: u64, count: u64) -> Option<(alloc::sync::Arc<block::Handle>, u64, u64, u64)> {
    let (dev, lba, left, spp) = place(slot)?;
    Some((dev, lba, count.min(left).max(1), spp))
}

pub fn count(slot: u64) -> u16 {
    let (i, p) = split(slot);
    LIST.lock().list.get(i).and_then(Option::as_ref).map_or(0, |a| a.count(p))
}

fn place(slot: u64) -> Option<(alloc::sync::Arc<block::Handle>, u64, u64, u64)> {
    let (i, p) = split(slot);
    let l = LIST.lock();
    let a = l.list.get(i)?.as_ref()?;
    let (lba, left) = a.place(p)?;
    Some((a.dev.clone(), lba, left, a.spp()))
}

fn failed(slot: u64, why: block::Error) {
    let (i, _) = split(slot);
    let name = {
        let mut l = LIST.lock();
        let Some(Some(a)) = l.list.get_mut(i) else { return };
        if a.failed {
            return;
        }
        a.failed = true;
        a.name.clone()
    };
    println!("swap: {name}: {}; no more pages go there", why.text());
}

fn page(frame: u64) -> &'static [u8] {
    unsafe { core::slice::from_raw_parts(frame as *const u8, PAGE as usize) }
}

fn page_mut(frame: u64) -> &'static mut [u8] {
    unsafe { core::slice::from_raw_parts_mut(frame as *mut u8, PAGE as usize) }
}

fn retry<T>(mut f: impl FnMut() -> Result<T, block::Error>) -> Result<T, block::Error> {
    // The Wyse's USB stack hands a device to one core at a time, so a transfer that
    // meets another core inside it is told it is busy. That is not a failed area.
    // The Pi boards keep their one try.
    if !cfg!(feature = "wyse") {
        return f();
    }
    let until = timer::deadline_us(BUSY_US);
    loop {
        match f() {
            Err(block::Error::Busy) if timer::now() < until => core::hint::spin_loop(),
            r => return r,
        }
    }
}

fn timed<T>(f: impl FnOnce() -> T) -> T {
    timed_as(0, f)
}

/// `kind` 0 is a write, 1 a read: only for the counters below.
fn timed_as<T>(kind: usize, f: impl FnOnce() -> T) -> T {
    let began = timer::now();
    let r = f();
    let spent = timer::now().saturating_sub(began);
    IO.fetch_add(spent, Ordering::Relaxed);
    if crate::cpu::core_id() == 0 {
        // Writes made by the background reclaim in `poll` are counted apart from
        // the ones a thread on core 0 makes because it is short of memory itself.
        let bucket = if kind == 1 { 2 } else { usize::from(IN_POLL.load(Ordering::Relaxed)) ^ 1 };
        WAIT0[bucket].fetch_add(spent, Ordering::Relaxed);
        WAIT0[3 + bucket].fetch_max(spent, Ordering::Relaxed);
    }
    r
}

/// Core 0's swap cost, for `/proc/bramble/speed`: ticks core 0 spent inside
/// `poll` once it decided to reclaim, the worst single pass, and the pages reclaim
/// handed back; then the ticks core 0 spent waiting for the swap device in a
/// synchronous call, by kind (a write inside `poll`, a write by a thread that is
/// short of memory, a read), and the worst single wait of each. Counted only when
/// reclaim runs or a swap transfer is made, so an idle machine pays nothing.
static POLL0: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static WAIT0: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
static IN_POLL: AtomicBool = AtomicBool::new(false);

/// `(polls, poll_us, worst_poll_us, pages)` then `(sum_us, worst_us)` for a write in
/// `poll`, a demand write, and a read.
pub fn core0_cost() -> [u64; 10] {
    let us = timer::ticks_to_us;
    let w = |i: usize| us(WAIT0[i].load(Ordering::Relaxed));
    [
        POLL0[0].load(Ordering::Relaxed),
        us(POLL0[1].load(Ordering::Relaxed)),
        us(POLL0[2].load(Ordering::Relaxed)),
        POLL0[3].load(Ordering::Relaxed),
        w(0),
        w(3),
        w(1),
        w(4),
        w(2),
        w(5),
    ]
}

pub fn io_ticks() -> u64 {
    IO.load(Ordering::Relaxed)
}

pub fn paged(spent: u64) {
    if spent > 0 {
        GATE.fetch_max(timer::now() + spent, Ordering::Relaxed);
    }
}

pub fn gate() -> Option<u64> {
    let (now, at) = (timer::now(), GATE.load(Ordering::Relaxed));
    // The Wyse stack has no HID front yet (input reads the Pi USB pipes),
    // so there is no "user active" signal: treated as idle, the safe
    // direction for the swap yield.
    // Stage 2: must read the x86 input (USB keyboard over xHCI PCI) once the
    // HID front is wired, or idle-time swap will fight live typing.
    #[cfg(feature = "wyse")]
    let used = false;
    #[cfg(not(feature = "wyse"))]
    let used = crate::input::last_activity().is_some_and(|t| now.saturating_sub(t) < timer::us_to_ticks(YIELD_US));
    (now < at && used).then_some(at)
}

pub fn write(slots: &[u64], frames: &[u64]) -> bool {
    timed(|| write_runs(slots, frames))
}

fn write_runs(slots: &[u64], frames: &[u64]) -> bool {
    let mut stage = STAGE.take();
    let mut i = 0;
    while i < slots.len() {
        let Some((dev, lba, left, spp)) = place(slots[i]) else { return false };
        let mut n = 1;
        while i + n < slots.len() && (n as u64) < left && slots[i + n] == slots[i] + n as u64 {
            n += 1;
        }
        let r = match stage.as_mut().filter(|s| n > 1 && s.len() >= n * PAGE as usize) {
            Some(buf) => {
                for k in 0..n {
                    buf[k * PAGE as usize..(k + 1) * PAGE as usize].copy_from_slice(page(frames[i + k]));
                }
                retry(|| dev.write(lba, &buf[..n * PAGE as usize]))
            }
            None => (0..n).try_for_each(|k| retry(|| dev.write(lba + k as u64 * spp, page(frames[i + k])))),
        };
        if let Err(e) = r {
            failed(slots[i], e);
            return false;
        }
        i += n;
    }
    true
}

pub fn read(slot: u64, frame: u64) -> bool {
    timed_as(1, || read_one(slot, frame))
}

fn read_one(slot: u64, frame: u64) -> bool {
    if copy_held(slot, page_mut(frame)) {
        return true;
    }
    let Some((dev, lba, _, _)) = place(slot) else { return false };
    match retry(|| dev.read(lba, page_mut(frame))) {
        Ok(()) => true,
        Err(e) => {
            failed(slot, e);
            false
        }
    }
}

pub fn read_many(slot: u64, frames: &[u64]) -> usize {
    timed_as(1, || read_run(slot, frames))
}

fn read_run(slot: u64, frames: &[u64]) -> usize {
    // A page of the run that is still in RAM (its write is in flight, or failed) is
    // not on the device yet: take the run one page at a time, each from its own source.
    if HELD_N.load(Ordering::Relaxed) > 0 && (0..frames.len() as u64).any(|k| held(slot + k)) {
        let mut got = 0;
        for (k, &f) in frames.iter().enumerate() {
            if !read_one(slot + k as u64, f) {
                break;
            }
            got += 1;
        }
        return got;
    }
    let Some((dev, lba, left, _)) = place(slot) else { return 0 };
    let mut stage = STAGE.take();
    let Some(buf) = stage.as_mut().filter(|s| frames.len() > 1 && left > 1 && s.len() >= 2 * PAGE as usize) else {
        return read_one(slot, frames[0]) as usize;
    };
    let n = frames.len().min(left as usize).min(buf.len() / PAGE as usize);
    match retry(|| dev.read(lba, &mut buf[..n * PAGE as usize])) {
        Ok(()) => {
            for (k, &f) in frames[..n].iter().enumerate() {
                page_mut(f).copy_from_slice(&buf[k * PAGE as usize..(k + 1) * PAGE as usize]);
            }
            n
        }
        Err(e) => {
            failed(slot, e);
            0
        }
    }
}

/// Whether any slot's data is in RAM right now: one relaxed load, so the ordinary
/// swap-in path pays nothing when no write is in flight.
pub fn inflight_any() -> bool {
    HELD_N.load(Ordering::Relaxed) > 0
}

/// The slot's data is in RAM (write in flight, or failed and parked).
pub fn held(slot: u64) -> bool {
    HELD_N.load(Ordering::Relaxed) > 0 && HELD.lock().contains_key(&slot)
}

/// Copy the slot's page from its RAM frame. The copy is made under the lock that
/// the frame's release also needs, so the frame cannot go away mid-copy.
pub fn copy_held(slot: u64, out: &mut [u8]) -> bool {
    if HELD_N.load(Ordering::Relaxed) == 0 {
        return false;
    }
    let h = HELD.lock();
    let Some(e) = h.get(&slot) else { return false };
    out.copy_from_slice(page(e.frame));
    true
}

/// Nothing more can be handed to the device: both stage buffers are out, or its queue
/// is full. Reclaiming then would take victims it has nowhere to put.
fn stalled() -> bool {
    if STAGES_TOTAL.load(Ordering::Relaxed) == 0 {
        return false;
    }
    if STAGES.lock().is_empty() {
        return true;
    }
    LIST.lock().list.iter().flatten().any(|a| a.usable() && a.dev.queues() && a.dev.room() == 0)
}

/// Issue plain private pages as asynchronous writes: stage them, queue the request
/// and return, leaving the frames charged to the request. Returns, per pair, whether
/// it was issued; the caller writes the rest synchronously, as before. Only core 0's
/// background reclaim issues (`ASYNC_OK`): its job is to keep the loop turning.
/// Cost on core 0: one copy of the batch into the stage buffer (about 10 to 20
/// microseconds per 128 KiB) and one queue call, against a transfer of milliseconds.
/// Core 0's background poll is reclaiming, and may hand writes to the device.
pub fn background() -> bool {
    cfg!(feature = "wyse") && ASYNC_OK.load(Ordering::Relaxed) && crate::cpu::core_id() == 0
}

pub fn write_async(pairs: &[(u64, u64)]) -> Vec<bool> {
    let mut issued = alloc::vec![false; pairs.len()];
    if !cfg!(feature = "wyse") || !ASYNC_OK.load(Ordering::Relaxed) || crate::cpu::core_id() != 0 {
        return issued;
    }
    let mut i = 0;
    while i < pairs.len() {
        let Some((dev, lba, left, spp)) = place(pairs[i].0) else {
            i += 1;
            continue;
        };
        let mut n = 1;
        while i + n < pairs.len() && (n as u64) < left && pairs[i + n].0 == pairs[i].0 + n as u64 && n < BATCH {
            n += 1;
        }
        if dev.queues() && dev.room() > 0 {
            let Some(mut buf) = STAGES.lock().pop() else { break };
            if buf.len() < n * PAGE as usize {
                STAGES.lock().push(buf);
                break;
            }
            for k in 0..n {
                buf.bytes_mut()[k * PAGE as usize..(k + 1) * PAGE as usize].copy_from_slice(page(pairs[i + k].1));
            }
            // The slots are marked held before the request exists, and the flight is
            // entered under the same lock the completion takes, so a completion that
            // beats this thread to it finds both.
            let mut flights = FLIGHTS.lock();
            {
                let mut h = HELD.lock();
                for k in 0..n {
                    h.insert(pairs[i + k].0, Held { frame: pairs[i + k].1, writing: true });
                }
                HELD_N.fetch_add(n, Ordering::Relaxed);
            }
            match dev.swap_write_async(&[(lba, n as u64 * spp)], buf) {
                Ok(id) => {
                    flights.insert(id, (0..n).map(|k| pairs[i + k].0).collect());
                    for k in 0..n {
                        issued[i + k] = true;
                    }
                }
                Err(buf) => {
                    let mut h = HELD.lock();
                    for k in 0..n {
                        h.remove(&pairs[i + k].0);
                    }
                    HELD_N.fetch_sub(n, Ordering::Relaxed);
                    STAGES.lock().push(buf);
                }
            }
        }
        i += n;
    }
    issued
}

/// The block layer hands back a finished swap write, with its buffer. Per slot, in
/// one critical section on the slot table so a racing last reference is either seen
/// here or settles the slot itself:
///  - the write landed: the frame is released; a slot that waited for it is free.
///  - the write failed and the slot is still referenced: the frame is the only copy,
///    so it stays as the slot's (parked) data and is freed with the slot.
///  - the write failed and nothing references the slot: nobody will read it, so the
///    frame is released and the slot freed.
pub fn on_finished(id: u64, buf: block::Buffer, ok: bool) {
    STAGES.lock().push(buf);
    let Some(slots) = FLIGHTS.lock().remove(&id) else { return };
    if !ok {
        failed(slots[0], block::Error::Io);
    }
    let mut frames: Vec<u64> = Vec::with_capacity(slots.len());
    for &slot in &slots {
        let (i, p) = split(slot);
        let mut list = LIST.lock();
        let dead = match list.list.get_mut(i) {
            Some(Some(a)) => {
                let dead = a.is_free_on_done(p);
                if dead {
                    a.settle(p);
                }
                dead
            }
            _ => true,
        };
        let mut h = HELD.lock();
        if ok || dead {
            if let Some(e) = h.remove(&slot) {
                HELD_N.fetch_sub(1, Ordering::Relaxed);
                frames.push(e.frame);
            }
        } else if let Some(e) = h.get_mut(&slot) {
            e.writing = false;
        }
    }
    for f in frames {
        crate::task::release_frame(f);
    }
}

/// Pageout pushed free memory below its mark. On the Wyse, wake the run
/// loop too, so the first reclaim does not wait for the loop's own deadline.
/// Every frame allocated below the mark lands here, so only the edge that
/// sets BUSY sends the IPI, and core 0 never sends one to itself: one IPI
/// per reclaim episode, not one per page.
pub fn wake() {
    #[cfg(feature = "wyse")]
    {
        if !BUSY.swap(true, Ordering::Relaxed) && crate::cpu::core_id() != 0 {
            crate::irq::wake_main();
        }
    }
    #[cfg(not(feature = "wyse"))]
    BUSY.store(true, Ordering::Relaxed);
}

pub fn busy() -> bool {
    BUSY.load(Ordering::Relaxed)
}

pub fn futile() -> bool {
    timer::now() < FUTILE.load(Ordering::Relaxed)
}

pub fn found_nothing() {
    FUTILE.store(timer::deadline_us(FUTILE_US), Ordering::Relaxed);
}

fn changed() {
    FUTILE.store(0, Ordering::Relaxed);
}

pub fn poll() {
    let (_, low, high) = marks();
    let free = free_memory();
    let busy = BUSY.load(Ordering::Relaxed);
    if free >= if busy { high } else { low } || futile() {
        BUSY.store(false, Ordering::Relaxed);
        return;
    }
    if gate().is_some() || stalled() {
        // Both stage buffers are out, or the desktop is in use: nothing more can be
        // handed to the device until a write lands, and reclaiming now would only
        // find victims it has nowhere to put.
        BUSY.store(true, Ordering::Relaxed);
        return;
    }
    let io = io_ticks();
    let began = timer::now();
    IN_POLL.store(true, Ordering::Relaxed);
    ASYNC_OK.store(true, Ordering::Relaxed);
    if cfg!(feature = "wyse") {
        crate::task::scan_budget(SCAN_BUDGET_US);
    }
    let done = crate::task::reclaim(BATCH);
    crate::task::scan_budget(0);
    ASYNC_OK.store(false, Ordering::Relaxed);
    IN_POLL.store(false, Ordering::Relaxed);
    let spent = timer::now().saturating_sub(began);
    POLL0[0].fetch_add(1, Ordering::Relaxed);
    POLL0[1].fetch_add(spent, Ordering::Relaxed);
    POLL0[2].fetch_max(spent, Ordering::Relaxed);
    POLL0[3].fetch_add(done.0 as u64, Ordering::Relaxed);
    paged(io_ticks() - io);
    if done == (0, false) {
        found_nothing();
        BUSY.store(false, Ordering::Relaxed);
    } else {
        BUSY.store(true, Ordering::Relaxed);
    }
}

pub fn on(mut area: Area, priority: Option<i32>) -> Result<u64, String> {
    if let Some(mut s) = STAGE.take()
        && s.is_empty()
        && s.try_reserve_exact(BATCH * PAGE as usize).is_ok()
    {
        s.resize(BATCH * PAGE as usize, 0);
    }
    if cfg!(feature = "wyse") && area.dev.queues() {
        let mut st = STAGES.lock();
        while STAGES_TOTAL.load(Ordering::Relaxed) < 2 {
            let Some(b) = block::Buffer::new(BATCH * PAGE as usize) else { break };
            st.push(b);
            STAGES_TOTAL.fetch_add(1, Ordering::Relaxed);
        }
    }
    let mut l = LIST.lock();
    if l.list.iter().flatten().any(|a| a.name == area.name || (a.dev.info.id == area.dev.info.id && a.first_lba() == area.first_lba())) {
        return Err(String::from("it is already in use"));
    }
    let Some(i) = l.list.iter().position(Option::is_none) else { return Err(format!("at most {AREAS} swap areas can be on")) };
    area.priority = match priority {
        Some(p) => p,
        None => {
            let p = l.next;
            l.next -= 1;
            p
        }
    };
    let pages = area.pages;
    l.list[i] = Some(area);
    drop(l);
    changed();
    Ok(pages)
}

pub fn open_file(name: String, dev: block::Handle, extents: &[(u64, u64)], file: Option<usize>, system: bool) -> Result<Area, String> {
    let mut a = Area::new(name, Kind::File, dev, extents).map_err(String::from)?;
    a.file = file;
    a.system = system;
    Ok(a)
}

pub fn open_partition(name: String, dev: block::Handle, start: u64, blocks: u64) -> Result<Area, String> {
    Area::new(name, Kind::Partition, dev, &[(start, blocks)]).map_err(String::from)
}

pub fn off(name: &str) -> Result<(), String> {
    let (i, need) = {
        let l = LIST.lock();
        let i = l.list.iter().position(|a| a.as_ref().is_some_and(|a| a.name == name)).ok_or_else(|| String::from("it is not a swap area that is on"))?;
        let a = l.list[i].as_ref().ok_or_else(|| String::from("it is not on"))?;
        (i, a.used * PAGE)
    };
    let (_, _, high) = marks();
    let others: u64 = LIST.lock().list.iter().enumerate().filter(|(k, _)| *k != i).filter_map(|(_, a)| a.as_ref()).filter(|a| a.usable()).map(|a| a.free() * PAGE).sum();
    let room = free_memory().saturating_sub(high) + others;
    if need > room {
        return Err(format!("there is no room to bring {} MiB back into memory ({} MiB free)", need.div_ceil(MIB), room / MIB));
    }
    set_draining(i, true);
    let r = crate::task::swap_off(i);
    let left = LIST.lock().list[i].as_ref().map_or(0, |a| a.used);
    if let Err(why) = r {
        set_draining(i, false);
        return Err(String::from(why));
    }
    if left != 0 {
        set_draining(i, false);
        return Err(format!("{left} pages are still in use"));
    }
    LIST.lock().list[i] = None;
    changed();
    Ok(())
}

fn set_draining(i: usize, on: bool) {
    if let Some(Some(a)) = LIST.lock().list.get_mut(i) {
        a.draining = on;
    }
}

pub fn proc_swaps() -> String {
    let mut s = String::from("Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n");
    for a in list() {
        let name: String = a.name.chars().map(|c| if c == ' ' { '_' } else { c }).collect();
        let kind = if a.partition { "partition" } else { "file" };
        let _ = writeln!(s, "{name:<40}{kind}\t\t{}\t\t{}\t\t{}", a.size / 1024, a.used / 1024, a.priority);
    }
    s
}

pub fn parse_size(text: &str) -> Option<u64> {
    let t = text.trim();
    let (num, mult) = match t.char_indices().last()? {
        (i, 'k' | 'K') => (&t[..i], 1 << 10),
        (i, 'm' | 'M') => (&t[..i], MIB),
        (i, 'g' | 'G') => (&t[..i], GIB),
        _ => (t, 1),
    };
    num.parse::<u64>().ok()?.checked_mul(mult)
}

pub fn parse_setting(text: &str) -> Option<Setting> {
    match text.trim() {
        "auto" => Some(Setting::Auto),
        "off" => Some(Setting::Off),
        t => parse_size(t).filter(|&b| b >= SMALLEST).map(|b| Setting::Size(b & !(MIB - 1))),
    }
}

pub fn setting_text(s: Setting) -> String {
    match s {
        Setting::Auto => String::from("auto"),
        Setting::Off => String::from("off"),
        Setting::Size(b) => format!("{}M", b / MIB),
    }
}

pub fn default_setting() -> Setting {
    if cfg!(feature = "qemu") { Setting::Off } else { Setting::Auto }
}

pub fn setting() -> Setting {
    vfs::with(|v| v.load_saved(CONF, |d| core::str::from_utf8(d).ok().and_then(parse_setting).is_some()))
        .flatten()
        .and_then(|d| core::str::from_utf8(&d).ok().and_then(parse_setting))
        .unwrap_or_else(default_setting)
}

pub fn auto_size(ram: u64) -> u64 {
    match ram {
        r if r <= 2 * GIB => GIB,
        r if r <= 4 * GIB => GIB / 2,
        _ => GIB / 4,
    }
}

pub fn boot() {
    if LIST.lock().list.iter().flatten().any(|a| a.system) {
        return;
    }
    let (want, exact) = match setting() {
        Setting::Off => return,
        Setting::Auto => (auto_size(process::machine().1), false),
        Setting::Size(b) => (b, true),
    };
    for fresh in [false, true] {
        let made = vfs::with(|v| v.system_swap(want, exact, fresh, SMALLEST));
        let (dev, ext, name) = match made {
            Some(Ok(found)) => found,
            Some(Err(e)) => {
                println!("swap: no swap file on the {} ({})", if cfg!(feature = "wyse") { "disk" } else { "card" }, e.text());
                return;
            }
            None => return,
        };
        match open_file(name.clone(), dev, &ext, None, true).and_then(|a| on(a, None)) {
            Ok(pages) => {
                println!("swap: {name} on, {}", vfs::human((pages - 1) * PAGE));
                return;
            }
            Err(why) if !fresh => println!("swap: {name}: {why}; making it again"),
            Err(why) => println!("swap: {name}: {why}"),
        }
    }
}

pub fn asking(pid: u32) {
    ASKING.store(pid, Ordering::Relaxed);
}

pub fn protect(pid: u32) {
    let mut p = PROTECTED.lock();
    if p.len() >= 64 {
        p.remove(0);
    }
    p.push(pid);
}

fn system(p: &Process, all: &[Process], protected: &[u32]) -> bool {
    let launchd = |pid: u32| all.iter().any(|q| q.pid == pid && q.name == "launchd");
    matches!(p.kind, process::Kind::Kernel | process::Kind::Shell) || p.zombie || p.name == "launchd" || protected.contains(&p.pid) || (p.uid == 0 && launchd(p.ppid))
}

fn measure(all: &[Process], own: u64) {
    let (used, size) = heap::usage();
    let (largest, pages, kept, frames) = heap::holes();
    let (min, low, high) = marks();
    let (swap, swap_free) = totals();
    let mut s = format!(
        "swap: at the kill: {} KiB free of a {} MiB heap, {} MiB of RAM outside it (marks {}/{}/{} KiB), {} pages placeable, largest hole {} KiB, {} KiB on size lists, {} on the frame list; swap {} of {} MiB used, {} KiB swap-cached; page cache {} KiB; {}; the faulting program {} MiB;",
        (size - used) >> 10,
        size >> 20,
        process::machine().1.saturating_sub(size as u64) >> 20,
        min >> 10,
        low >> 10,
        high >> 10,
        pages,
        largest >> 10,
        kept >> 10,
        frames,
        (swap - swap_free) >> 20,
        swap >> 20,
        crate::task::swap_cached() >> 10,
        crate::task::cache_bytes() >> 10,
        if futile() { "reclaim futile" } else { "reclaim not futile" },
        own >> 20
    );
    let mut big: Vec<&Process> = all.iter().collect();
    big.sort_unstable_by_key(|p| core::cmp::Reverse(p.mem));
    for p in big.iter().take(8) {
        let _ = write!(s, " {} {} {} MiB,", p.pid, p.name, p.mem >> 20);
    }
    let sum: u64 = all.iter().map(|p| p.mem).sum();
    let _ = write!(s, " all processes {} MiB", sum >> 20);
    println!("{s}");
}

pub fn oom(own: u64, exe: &str) -> bool {
    let now = timer::now();
    let pending = *DYING.lock();
    if let Some((pid, until)) = pending {
        // The victim leaves the list before its address space is torn down, and
        // frames held for writes in flight are still counted as used. Until the
        // memory it held is back (or the window is over) the asking program waits
        // and asks again, instead of being killed for memory that is on its way.
        if now < until && (process::exists(pid) || HELD_N.load(Ordering::Relaxed) > 0 || free_memory() < marks().0) {
            return true;
        }
        *DYING.lock() = None;
    }
    let protected = PROTECTED.lock().clone();
    let all = process::list();
    measure(&all, own);
    let victim = all.iter().filter(|p| !system(p, &all, &protected) && p.mem > own).max_by_key(|p| p.mem);
    if let Some(v) = victim {
        println!("swap: out of memory: killed {} ({}), {} MiB", v.pid, v.name, v.mem.div_ceil(MIB));
        if v.kind == process::Kind::Window {
            crate::shell::procfs::signal("oom", 0, 0, v.pid as i64, 9);
        } else {
            process::post(v.pid, 9, 0, 0);
        }
        *DYING.lock() = Some((v.pid, timer::deadline_us(DYING_US)));
        return true;
    }
    let name = exe.rsplit('/').next().unwrap_or(exe);
    let name = name.strip_suffix(".app").filter(|n| !n.is_empty()).unwrap_or(name);
    let asking = ASKING.load(Ordering::Relaxed);
    match all.iter().find(|p| p.pid == asking && p.name == name) {
        Some(p) => {
            println!("swap: out of memory: killed {} ({name}), {} MiB", p.pid, own.div_ceil(MIB));
            // The asker is the victim here, and its memory comes back only after it is
            // gone: the next program to ask must wait for that, not be killed in turn.
            *DYING.lock() = Some((p.pid, timer::deadline_us(DYING_US)));
        }
        None => println!("swap: out of memory: killed {name}, {} MiB", own.div_ceil(MIB)),
    }
    if totals().0 == 0 && !WARNED.swap(true, Ordering::Relaxed) {
        println!("swap: no swap is on; turn it on with swapctl default auto");
    }
    false
}
