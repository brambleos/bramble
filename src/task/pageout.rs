use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::rc::{Rc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use super::{BLOCK, DIRTY, ENTRIES, FILES, Fault, GIB, Mm, MmCell, MmMut, Object, PAGE, PROT_EXEC, SWAPPED, Space, entry_for, frame_of, free_frame, free_frames, index, live_page, new_frame, page_bytes, publish, table};
use crate::sync::SpinLock;
use crate::{cache, mmu, swap, timer};

const SCAN: usize = 1 << 20;
const OBJECT_SCAN: usize = 1 << 14;
const TRIES: usize = 16;
const AHEAD: usize = 16;
const FILE_REST_US: u64 = 200_000;
const COLD_US: u64 = 2_000_000;

struct Spaces {
    list: Vec<Weak<MmCell>>,
    hand: usize,
}

unsafe impl Send for Spaces {}

struct Objects {
    list: Vec<Weak<Object>>,
    hand: usize,
}

unsafe impl Send for Objects {}

struct Cow {
    refs: Refs,
    cache: BTreeMap<u64, u64>,
    slots: BTreeMap<u64, u64>,
}

static SPACES: SpinLock<Spaces> = SpinLock::new(Spaces { list: Vec::new(), hand: 0 });
static OBJECTS: SpinLock<Objects> = SpinLock::new(Objects { list: Vec::new(), hand: 0 });
static FILE_HAND: AtomicUsize = AtomicUsize::new(0);
static FILE_REST: AtomicU64 = AtomicU64::new(0);
static OBJECTS_FIRST: AtomicBool = AtomicBool::new(false);
static COW: SpinLock<Cow> = SpinLock::new(Cow { refs: Refs(BTreeMap::new()), cache: BTreeMap::new(), slots: BTreeMap::new() });

const RUN: u64 = 512;

struct Run {
    live: u32,
    refs: [u32; RUN as usize],
}

struct Refs(BTreeMap<u64, Box<Run>>);

impl Refs {
    fn count(&self, frame: u64) -> u32 {
        let k = frame / PAGE;
        self.0.get(&(k / RUN)).map_or(0, |r| r.refs[(k % RUN) as usize])
    }

    fn add(&mut self, frame: u64) -> bool {
        let k = frame / PAGE;
        let Some(run) = self.0.get_mut(&(k / RUN)) else { return false };
        let n = &mut run.refs[(k % RUN) as usize];
        if *n == 0 {
            run.live += 1;
            *n = 1;
        }
        *n += 1;
        true
    }

    fn release(&mut self, frame: u64) -> bool {
        let k = frame / PAGE;
        let Some(run) = self.0.get_mut(&(k / RUN)) else { return false };
        let n = &mut run.refs[(k % RUN) as usize];
        if *n == 0 {
            return false;
        }
        *n -= 1;
        if *n <= 1 {
            *n = 0;
            run.live -= 1;
            if run.live == 0 {
                self.0.remove(&(k / RUN));
            }
        }
        true
    }
}

fn new_run() -> Option<Box<Run>> {
    let layout = core::alloc::Layout::new::<Run>();
    let p = unsafe { alloc::alloc::alloc_zeroed(layout) } as *mut Run;
    (!p.is_null()).then(|| unsafe { Box::from_raw(p) })
}

#[derive(Clone, Copy, PartialEq)]
enum Pick {
    Clean,
    Anon,
    Dirty,
}

#[derive(Clone, Copy, PartialEq)]
enum How {
    Skip,
    Zero,
    Write,
    Move,
    Share,
    Shared,
}

struct Victim {
    pte: *mut u64,
    entry: u64,
    frame: u64,
    slot: u64,
    how: How,
    mm: *mut Mm,
    /// The write is in flight: the frame belongs to the request, which frees it.
    charged: bool,
}

struct Gone {
    object: Rc<Object>,
    index: usize,
    frame: u64,
    ptes: Vec<(usize, *mut u64)>,
}

pub(super) fn track(mm: &Rc<MmCell>) {
    let mut s = SPACES.lock();
    s.list.retain(|w| w.strong_count() > 0);
    if s.list.try_reserve(1).is_ok() {
        s.list.push(Rc::downgrade(mm));
    }
}

pub(super) fn track_object(o: &Rc<Object>) {
    let mut s = OBJECTS.lock();
    s.list.retain(|w| w.strong_count() > 0);
    if s.list.try_reserve(1).is_ok() {
        s.list.push(Rc::downgrade(o));
    }
}

pub(super) fn slot_of(entry: u64) -> u64 {
    (entry & !mmu::SW_SWAP) >> 12
}

fn swap_entry(slot: u64) -> u64 {
    mmu::SW_SWAP | (slot << 12)
}

fn cow(entry: u64) -> u64 {
    mmu::read_only(entry) | mmu::SW_COW
}

pub(super) fn share_all(frames: &[u64]) -> Result<(), String> {
    if frames.is_empty() {
        return Ok(());
    }
    let mut c = COW.lock();
    let mut from = 0;
    loop {
        match frames[from..].iter().position(|&f| !c.refs.0.contains_key(&(f / PAGE / RUN))) {
            Some(p) => from += p,
            None if from == 0 => break,
            None => {
                from = 0;
                continue;
            }
        }
        drop(c);
        let run = new_run().ok_or_else(|| String::from("not enough memory"))?;
        c = COW.lock();
        c.refs.0.entry(frames[from] / PAGE / RUN).or_insert(run);
    }
    for &f in frames {
        c.refs.add(f);
    }
    Ok(())
}

fn shared(frame: u64) -> bool {
    COW.lock().refs.count(frame) != 0
}

pub(super) fn put(frame: u64) -> bool {
    let mut c = COW.lock();
    if c.refs.release(frame) {
        return false;
    }
    let slot = c.cache.remove(&frame);
    if let Some(s) = slot {
        c.slots.remove(&s);
    }
    drop(c);
    if let Some(s) = slot {
        swap::free(s);
    }
    true
}

fn uncache(frame: u64) -> Option<u64> {
    let mut c = COW.lock();
    let s = c.cache.remove(&frame)?;
    c.slots.remove(&s);
    Some(s)
}

fn keep(frame: u64, slot: u64) {
    let mut c = COW.lock();
    c.cache.insert(frame, slot);
    c.slots.insert(slot, frame);
}

fn drop_clean(want: usize, victims: &[Victim]) -> usize {
    let mut gone = Vec::new();
    if gone.try_reserve(want).is_err() {
        return 0;
    }
    {
        let mut c = COW.lock();
        let Cow { refs, cache, slots } = &mut *c;
        for (&f, &s) in cache.iter() {
            if gone.len() >= want {
                break;
            }
            if refs.count(f) == 0 && !victims.iter().any(|v| v.frame == f) {
                gone.push((f, s));
            }
        }
        for &(f, s) in &gone {
            cache.remove(&f);
            slots.remove(&s);
        }
    }
    for &(_, s) in &gone {
        swap::free(s);
    }
    gone.len()
}

fn cached_slot(frame: u64) -> Option<u64> {
    COW.lock().cache.get(&frame).copied()
}

fn cached_frame(slot: u64) -> Option<u64> {
    COW.lock().slots.get(&slot).copied()
}

pub(super) fn cached(entry: u64) -> bool {
    cached_frame(slot_of(entry)).is_some()
}

pub fn swap_cached() -> u64 {
    COW.lock().cache.len() as u64 * PAGE
}

fn pte(space: &Space, va: u64) -> Option<*mut u64> {
    let (_, _, i3) = index(va)?;
    space.l3(va).map(|t| &mut t[i3] as *mut u64)
}

fn next_entry(space: &Space, mut at: u64, end: u64) -> Option<(u64, *mut u64)> {
    while at < end {
        let (slot, i2, i3) = index(at)?;
        let Some(l2) = mmu::next_table(table(space.dir.addr())[slot]) else {
            at = (at | (GIB - 1)) + 1;
            continue;
        };
        let Some(l3) = mmu::next_table(table(l2)[i2]) else {
            at = (at | (BLOCK - 1)) + 1;
            continue;
        };
        let t = table(l3);
        let stop = ((end - at).div_ceil(PAGE) as usize).min(ENTRIES - i3);
        for k in 0..stop {
            let e = &mut t[i3 + k];
            if *e != 0 {
                return Some((at + k as u64 * PAGE, e as *mut u64));
            }
        }
        at = (at | (BLOCK - 1)) + 1;
    }
    None
}

pub(super) fn frame(mut current: Option<&mut Mm>) -> Option<u64> {
    let (min, low, _) = swap::marks();
    let mut free = swap::free_memory();
    if free < low {
        swap::wake();
    }
    if free < min && super::pagecache::shrink(((min - free) / PAGE) as usize + swap::BATCH) > 0 {
        free = swap::free_memory();
    }
    let mut tries = 0;
    while free < min && tries < TRIES && !swap::futile() {
        if reclaim_for(swap::BATCH, current.as_deref_mut()) == (0, false) {
            swap::found_nothing();
            break;
        }
        free = swap::free_memory();
        tries += 1;
    }
    if free < min / 2 {
        return None;
    }
    new_frame()
}

pub fn reclaim(want: usize) -> (usize, bool) {
    reclaim_for(want, None)
}

fn reclaim_for(want: usize, current: Option<&mut Mm>) -> (usize, bool) {
    let kept = super::pagecache::shrink(want);
    if kept >= want {
        return (kept, false);
    }
    let rcs: Vec<Rc<MmCell>> = SPACES.lock().list.iter().filter_map(Weak::upgrade).collect();
    let cur = current.map(|m| m as *mut Mm);
    let mut guards: Vec<MmMut> = Vec::new();
    let mut mms: Vec<*mut Mm> = Vec::new();
    let mut busy = false;
    if guards.try_reserve(rcs.len()).is_err() || mms.try_reserve(rcs.len() + 1).is_err() {
        return (kept, false);
    }
    for r in &rcs {
        if let Some(c) = cur.filter(|&c| c == r.as_ptr()) {
            mms.push(c);
            continue;
        }
        match r.try_borrow_mut() {
            Ok(mut g) => {
                mms.push(&mut *g as *mut Mm);
                guards.push(g);
            }
            Err(_) => busy = true,
        }
    }
    if let Some(c) = cur
        && !mms.contains(&c)
    {
        mms.push(c);
    }
    let (mut freed, mut aged) = (kept, false);
    let mut add = |(n, a): (usize, bool)| {
        freed += n;
        aged |= a;
        freed
    };
    let files = !busy && timer::now() >= FILE_REST.load(Ordering::Relaxed);
    let mut got = if files { add(objects(want - kept, &mms, Pick::Clean)) } else { kept };
    if files && got == kept {
        FILE_REST.store(timer::deadline_us(FILE_REST_US), Ordering::Relaxed);
    }
    if (swap::active() || swap_cached() > 0) && got < want {
        let first = !busy && OBJECTS_FIRST.fetch_xor(true, Ordering::Relaxed);
        if first {
            got = add(objects(want - got, &mms, Pick::Anon));
        }
        if got < want {
            got = add(private(want - got, &mms, cur));
        }
        if !first && !busy && got < want {
            got = add(objects(want - got, &mms, Pick::Anon));
        }
    }
    if files && got < want {
        add(objects(want - got, &mms, Pick::Dirty));
    }
    drop(guards);
    (freed, aged)
}

fn scan(mm: &mut Mm, want: usize, take: bool, victims: &mut Vec<Victim>, scanned: &mut usize, aged: &mut bool) -> bool {
    let mut i = mm.vmas.partition_point(|v| v.end() <= mm.cursor);
    while i < mm.vmas.len() {
        let (va, end, skip) = {
            let v = &mm.vmas[i];
            (v.va, v.end(), v.object.is_some() || v.locked)
        };
        if !skip {
            let mut at = mm.cursor.max(va);
            while let Some((p, pte)) = next_entry(&mm.space, at, end) {
                at = p + PAGE;
                *scanned += 1;
                if *scanned & 255 == 0 {
                    let until = SCAN_UNTIL.load(Ordering::Relaxed);
                    if until != 0 && crate::cpu::core_id() == 0 && timer::now() >= until {
                        // Out of time, not out of pages: say that something was done so
                        // the caller does not take this for a scan that found nothing.
                        mm.cursor = at;
                        *aged = true;
                        return false;
                    }
                }
                let e = unsafe { *pte };
                if e & mmu::SW_OWNED != 0
                    && let Some(f) = mmu::page_frame(e)
                    && !mm.held(p)
                {
                    if mmu::page_young(e) {
                        unsafe { *pte = mmu::old(e) };
                        *aged = true;
                    } else if take {
                        victims.push(Victim { pte, entry: e, frame: f, slot: 0, how: How::Skip, mm: mm as *mut Mm, charged: false });
                    }
                }
                if victims.len() >= want || *scanned >= SCAN {
                    mm.cursor = at;
                    return false;
                }
            }
        }
        mm.cursor = end;
        i += 1;
    }
    mm.cursor = 0;
    mm.swept = timer::now();
    true
}

/// Ticks after which the page scan hands the core back, or 0 for no limit. Core 0's
/// background reclaim sets it for the length of one poll: a scan over a large,
/// recently used address space ran for 20 ms or more in one go, which is a run of
/// dropped frames, and the cursor it leaves behind lets the next poll carry on.
static SCAN_UNTIL: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn scan_budget(us: u64) {
    SCAN_UNTIL.store(if us == 0 { 0 } else { timer::deadline_us(us) }, Ordering::Relaxed);
}

fn private(want: usize, mms: &[*mut Mm], hot: Option<*mut Mm>) -> (usize, bool) {
    let n = mms.len();
    let mut victims: Vec<Victim> = Vec::new();
    let mut order: Vec<usize> = Vec::new();
    if n == 0 || victims.try_reserve(want).is_err() || order.try_reserve(n).is_err() {
        return (0, false);
    }
    let mut scanned = 0;
    let mut aged = false;
    let start = SPACES.lock().hand % n;
    order.extend((start..start + n).map(|j| j % n).filter(|&j| Some(mms[j]) != hot));
    order.extend((0..n).filter(|&j| Some(mms[j]) == hot));
    let (now, cold) = (timer::now(), timer::us_to_ticks(COLD_US));
    let mut k = 0;
    while k < 3 * n && victims.len() < want && scanned < SCAN {
        let at = mms[order[k % n]];
        let mm = unsafe { &mut *at };
        let warm = k < n && Some(at) != hot && now.saturating_sub(mm.swept) < cold;
        if !warm && !scan(mm, want, k >= 2 * n || !mm.system, &mut victims, &mut scanned, &mut aged) {
            break;
        }
        k += 1;
    }
    SPACES.lock().hand = order[k % n];
    for v in &victims {
        unsafe { *v.pte = 0 };
    }
    if aged || !victims.is_empty() {
        mmu::flush_tlb();
    }
    if victims.is_empty() {
        return (0, aged);
    }
    for i in 0..victims.len() {
        let f = victims[i].frame;
        if victims[..i].iter().any(|v| v.frame == f) {
            unsafe { *victims[i].pte = victims[i].entry };
            continue;
        }
        let (how, slot) = if victims[i].entry & mmu::SW_COW == 0 {
            (if zero(f) { How::Zero } else { How::Write }, 0)
        } else {
            match (shared(f), cached_slot(f)) {
                (true, Some(s)) => (How::Shared, s),
                (true, None) => (How::Share, 0),
                (false, Some(s)) => (How::Move, s),
                (false, None) => (How::Write, 0),
            }
        };
        victims[i].how = how;
        victims[i].slot = slot;
    }
    // A page that other programs still map (How::Share) is written once and its slot
    // kept as a swap cache for all of them; the frame stays, so nothing here could
    // serve a fault on the slot from RAM while the write is in flight, and a read
    // that went to the device would see the old contents. The background poll
    // leaves those pages alone: reclaim for a fault, which waits for its frames
    // anyway, takes them, and writes them synchronously as before.
    if swap::background() {
        for v in victims.iter_mut().filter(|v| v.how == How::Share) {
            unsafe { *v.pte = v.entry };
            v.how = How::Skip;
        }
    }
    let writes = |v: &Victim| matches!(v.how, How::Write | How::Share);
    let need = victims.iter().filter(|v| writes(v)).count();
    let mut slots = Vec::new();
    let mut frames = Vec::new();
    if slots.try_reserve(need).is_err() || frames.try_reserve(need).is_err() {
        for v in &victims {
            unsafe { *v.pte = v.entry };
        }
        return (0, aged);
    }
    let mut got = swap::alloc(need, &mut slots);
    if got < need && drop_clean(need - got, &victims) > 0 {
        got += swap::alloc(need - got, &mut slots);
    }
    let mut j = 0;
    for v in victims.iter_mut().filter(|v| writes(v)) {
        if j < got {
            v.slot = slots[j];
            frames.push(v.frame);
            j += 1;
        } else {
            unsafe { *v.pte = v.entry };
            v.how = How::Skip;
        }
    }
    // Core 0's background reclaim hands the private pages to the device and goes
    // on; the frames stay with the
    // request until the write lands. Everything the device did not take, and every
    // page when a thread reclaims for itself, is written here and now, as before.
    // How::Write on a copy-on-write entry is a page nobody else maps any more
    // (the shared and cached cases are classified above), so it goes to the device
    // like any private page; `put` below still settles its count.
    let plain = |v: &Victim| v.how == How::Write && v.slot != 0;
    let pairs: Vec<(u64, u64)> = victims.iter().filter(|v| plain(v)).map(|v| (v.slot, v.frame)).collect();
    if !pairs.is_empty() {
        let issued = swap::write_async(&pairs);
        for (v, &ok) in victims.iter_mut().filter(|v| plain(v)).zip(&issued) {
            v.charged = ok;
        }
    }
    let direct = |v: &Victim| writes(v) && !v.charged;
    let (mut slots, mut frames): (Vec<u64>, Vec<u64>) = (Vec::new(), Vec::new());
    if slots.try_reserve(need).is_err() || frames.try_reserve(need).is_err() {
        // No room to list the rest: put every page the device did not take back.
        for v in victims.iter_mut().filter(|v| direct(v) && v.slot != 0) {
            unsafe { *v.pte = v.entry };
            swap::free(v.slot);
            v.how = How::Skip;
        }
    } else {
        for v in victims.iter().filter(|v| direct(v) && v.slot != 0) {
            slots.push(v.slot);
            frames.push(v.frame);
        }
    }
    if !slots.is_empty() && !swap::write(&slots, &frames) {
        for v in victims.iter_mut().filter(|v| direct(v) && v.slot != 0) {
            unsafe { *v.pte = v.entry };
            swap::free(v.slot);
            v.how = How::Skip;
        }
    }
    frames.clear();
    let batch = frames.try_reserve(victims.len()).is_ok();
    let mut freed = 0;
    for v in &victims {
        let gone = match v.how {
            How::Skip => continue,
            How::Zero => {
                unsafe { (&mut *v.mm).space.used -= PAGE };
                if batch {
                    frames.push(v.frame);
                } else {
                    free_frame(v.frame);
                }
                freed += 1;
                continue;
            }
            How::Write => v.entry & mmu::SW_COW == 0 || put(v.frame),
            How::Move => {
                uncache(v.frame);
                true
            }
            How::Share => {
                keep(v.frame, v.slot);
                swap::dup(v.slot);
                put(v.frame)
            }
            How::Shared => {
                swap::dup(v.slot);
                put(v.frame)
            }
        };
        unsafe { *v.pte = swap_entry(v.slot) };
        if v.charged {
            // The request owns the frame now and frees it when the write lands.
            freed += 1;
            continue;
        }
        if gone && batch {
            frames.push(v.frame);
        } else if gone {
            free_frame(v.frame);
        }
        freed += gone as usize;
    }
    free_frames(&mut frames);
    (freed, aged)
}

fn zero(frame: u64) -> bool {
    let words = unsafe { core::slice::from_raw_parts(frame as *const u64, (PAGE / 8) as usize) };
    words.iter().all(|&w| w == 0)
}

fn objects(want: usize, mms: &[*mut Mm], pick: Pick) -> (usize, bool) {
    let mut all: Vec<Rc<Object>> = Vec::new();
    match pick {
        Pick::Anon => all.extend(OBJECTS.lock().list.iter().filter_map(Weak::upgrade)),
        Pick::Clean | Pick::Dirty => all.extend(FILES.lock().map.values().filter_map(Weak::upgrade)),
    }
    if all.is_empty() {
        return (0, false);
    }
    let start = if pick == Pick::Anon { OBJECTS.lock().hand } else { FILE_HAND.load(Ordering::Relaxed) } % all.len();
    let mut victims: Vec<Gone> = Vec::new();
    let mut aged = false;
    let mut looked = 0;
    let mut k = 0;
    while k < all.len() && victims.len() < want && looked < OBJECT_SCAN {
        let o = &all[(start + k) % all.len()];
        if !o.pinned.get() {
            visit(o, want, mms, &mut victims, (&mut looked, &mut aged), pick != Pick::Clean);
        }
        if victims.len() >= want {
            break;
        }
        k += 1;
    }
    if pick == Pick::Anon {
        OBJECTS.lock().hand = (start + k) % all.len();
    } else {
        FILE_HAND.store((start + k) % all.len(), Ordering::Relaxed);
    }
    for g in &victims {
        for &(m, pte) in &g.ptes {
            let mm = unsafe { &mut *mms[m] };
            unsafe { *pte = 0 };
            mm.space.used -= PAGE;
        }
    }
    if aged || !victims.is_empty() {
        mmu::flush_tlb();
    }
    let mut freed = 0;
    let mut done: Vec<u64> = Vec::new();
    let batch = done.try_reserve(victims.len()).is_ok();
    let mut drop_frame = |f: u64| if batch { done.push(f) } else { free_frame(f) };
    let anon: Vec<&Gone> = victims.iter().filter(|g| g.object.file().is_none()).collect();
    if !anon.is_empty() {
        let mut slots = Vec::new();
        let mut frames = Vec::new();
        if slots.try_reserve(anon.len()).is_ok() && frames.try_reserve(anon.len()).is_ok() {
            let got = swap::alloc(anon.len(), &mut slots);
            frames.extend(anon[..got].iter().map(|g| g.frame));
            if swap::write(&slots, &frames) {
                for (g, &s) in anon[..got].iter().zip(&slots) {
                    {
                        let mut st = g.object.pages.lock();
                        st.slots[g.index] = (s << 12) | SWAPPED;
                        st.resident = st.resident.saturating_sub(1);
                    }
                    drop_frame(g.frame);
                    freed += 1;
                }
            } else {
                for &s in &slots {
                    swap::free(s);
                }
            }
        }
    }
    for g in victims.iter().filter(|g| g.object.file().is_some()) {
        let Some(slot) = g.object.pages.try_lock().map(|st| st.slot(g.index as u64)) else { continue };
        if frame_of(slot) != g.frame || (slot & DIRTY != 0 && !write_back(&g.object, g.index)) {
            continue;
        }
        {
            let Some(mut st) = g.object.pages.try_lock() else { continue };
            let now = st.slot(g.index as u64);
            if frame_of(now) != g.frame || now & (DIRTY | SWAPPED) != 0 {
                continue;
            }
            st.slots[g.index] = 0;
            st.resident = st.resident.saturating_sub(1);
        }
        drop_frame(g.frame);
        freed += 1;
    }
    free_frames(&mut done);
    (freed, aged)
}

fn visit(o: &Rc<Object>, want: usize, mms: &[*mut Mm], victims: &mut Vec<Gone>, (looked, aged): (&mut usize, &mut bool), dirty: bool) {
    let mut maps: Vec<(usize, u64, u64, u64, bool)> = Vec::new();
    for (m, &p) in mms.iter().enumerate() {
        let mm = unsafe { &*p };
        for v in mm.vmas.iter() {
            if v.object.as_ref().is_some_and(|s| Rc::ptr_eq(&s.0, o)) {
                maps.push((m, v.va, v.offset, v.len, v.locked));
            }
        }
    }
    let Some(len) = o.pages.try_lock().map(|st| st.slots.len()) else { return };
    let mut i = o.hand.get();
    let mut seen = 0;
    while seen < len && victims.len() < want && *looked < OBJECT_SCAN {
        if i >= len {
            i = 0;
        }
        let at = i;
        i += 1;
        seen += 1;
        *looked += 1;
        let Some(slot) = o.pages.try_lock().map(|st| st.slot(at as u64)) else { continue };
        if slot == 0 || slot & SWAPPED != 0 || (!dirty && slot & DIRTY != 0) {
            continue;
        }
        let f = frame_of(slot);
        let off = at as u64 * PAGE;
        let mut ptes = Vec::new();
        let mut young = false;
        let mut held = false;
        for &(m, va, offset, span, locked) in &maps {
            if off < offset || off - offset >= span {
                continue;
            }
            let mm = unsafe { &*mms[m] };
            let va = va + (off - offset);
            if locked || mm.held(va) {
                held = true;
                break;
            }
            let Some(pte) = pte(&mm.space, va) else { continue };
            let e = unsafe { *pte };
            if e == 0 || mmu::page_frame(e) != Some(f) {
                continue;
            }
            if mmu::page_young(e) {
                unsafe { *pte = mmu::old(e) };
                *aged = true;
                young = true;
            }
            if ptes.try_reserve(1).is_err() {
                held = true;
                break;
            }
            ptes.push((m, pte));
        }
        if held || young {
            continue;
        }
        victims.push(Gone { object: o.clone(), index: at, frame: f, ptes });
    }
    o.hand.set(i);
}

fn write_back(o: &Object, i: usize) -> bool {
    let at = i as u64 * PAGE;
    o.file.get().is_some() && o.writeback(at, at + PAGE)
}

/// Give a frame back that a finished swap write held. Called by the swap layer.
pub fn release_frame(frame: u64) {
    free_frame(frame);
}

pub(super) fn peek(entry: u64, out: &mut [u8]) -> bool {
    let slot = slot_of(entry);
    match cached_frame(slot) {
        // A cached frame is a frame a slot names, and a slot can name a swapped-out
        // page: this reads the contents to hand to a caller, so it asks first.
        Some(f) => match live_page(f) {
            Some(p) => {
                out.copy_from_slice(p);
                true
            }
            None => false,
        },
        None => out.len() == PAGE as usize && swap::read(slot, out.as_mut_ptr() as u64),
    }
}

pub(super) fn swap_in(mm: &mut Mm, page: u64, e: u64, prot: u64, write: bool) -> Fault {
    let slot = slot_of(e);
    if let Some(f) = cached_frame(slot) {
        if share_all(&[f]).is_err() {
            return Fault::NoMemory;
        }
        swap::free(slot);
        let _ = mm.space.map(page, cow(entry_for(f, prot)) | mmu::SW_OWNED);
        publish();
        return Fault::Done;
    }
    // A slot whose write is still in flight (or failed) has no valid copy on the
    // device: the page is read from the frame the write was made from. The page is
    // mapped as the process's own copy and this reference to the slot is dropped;
    // it is never kept in the swap cache, which would claim the device holds it.
    if swap::inflight_any() && swap::held(slot) {
        let Some(f) = frame(Some(mm)) else { return Fault::NoMemory };
        if swap::copy_held(slot, page_bytes(f)) {
            if prot & PROT_EXEC != 0 {
                cache::sync_code(f as usize, PAGE as usize);
            }
            swap::free(slot);
            let _ = mm.space.map(page, entry_for(f, prot) | mmu::SW_OWNED);
            publish();
            return Fault::Done;
        }
        free_frame(f);
    }
    let fwd = neighbours(mm, page, slot, 1, AHEAD - 1);
    let back = neighbours(mm, page, slot, -1, AHEAD - 1 - fwd);
    let loaded = match super::pagein::fetch_swap(slot - back as u64, (back + 1 + fwd) as u64, slot) {
        super::pagein::Got::Wait => return Fault::Denied,
        super::pagein::Got::Data(d) => Some(d),
        super::pagein::Got::No => None,
    };
    let (fwd, back) = match &loaded {
        Some(d) => (fwd.min((d.last - slot) as usize), back.min((slot - d.first) as usize)),
        None => (fwd, back),
    };
    let Some(f) = frame(Some(mm)) else { return Fault::NoMemory };
    let mut extra = [0u64; AHEAD];
    let mut n = 0;
    let (min, _, _) = swap::marks();
    while n < fwd + back && swap::free_memory() >= min + 2 * PAGE {
        let Some(g) = new_frame() else { break };
        extra[n] = g;
        n += 1;
    }
    let fwd = fwd.min(n);
    let back = back.min(n - fwd);
    let mut frames = [0u64; AHEAD];
    frames[..back].copy_from_slice(&extra[fwd..fwd + back]);
    frames[back] = f;
    frames[back + 1..back + 1 + fwd].copy_from_slice(&extra[..fwd]);
    let count = back + 1 + fwd;
    let (first, at) = (slot - back as u64, page - back as u64 * PAGE);
    let got = match &loaded {
        Some(d) => {
            for (k, &g) in frames[..count].iter().enumerate() {
                d.page(first + k as u64, page_bytes(g));
            }
            count
        }
        None => swap::read_many(first, &frames[..count]),
    };
    let (lo, hi) = if got > back {
        (0, got)
    } else if swap::read(slot, f) {
        (back, back + 1)
    } else {
        (back, back)
    };
    for (k, &g) in frames[..count].iter().enumerate() {
        if g != f && !(lo..hi).contains(&k) {
            free_frame(g);
        }
    }
    if lo == hi {
        free_frame(f);
        return Fault::Denied;
    }
    if prot & PROT_EXEC != 0 {
        for &g in &frames[lo..hi] {
            cache::sync_code(g as usize, PAGE as usize);
        }
    }
    let roomy = swap::roomy();
    for k in (lo..hi).filter(|&k| k != back) {
        let (g, s, va) = (frames[k], first + k as u64, at + k as u64 * PAGE);
        if roomy {
            keep(g, s);
            let _ = mm.space.map(va, cow(entry_for(g, prot)) | mmu::SW_OWNED);
        } else {
            swap::free(s);
            let _ = mm.space.map(va, entry_for(g, prot) | mmu::SW_OWNED);
        }
    }
    let entry = if swap::count(slot) > 1 || (!write && roomy) {
        keep(f, slot);
        cow(entry_for(f, prot)) | mmu::SW_OWNED
    } else {
        swap::free(slot);
        entry_for(f, prot) | mmu::SW_OWNED
    };
    let _ = mm.space.map(page, entry);
    publish();
    Fault::Done
}

fn neighbours(mm: &Mm, page: u64, slot: u64, step: i64, room: usize) -> usize {
    let Some(i) = mm.vma(page) else { return 0 };
    let (start, end) = (mm.vmas[i].va, mm.vmas[i].end());
    let mut n = 0;
    while n < room {
        let k = (n as i64 + 1) * step;
        let (va, s) = (page.wrapping_add_signed(k * PAGE as i64), slot.wrapping_add_signed(k));
        let next = mm.space.entry(va).filter(|&e| e & mmu::SW_SWAP != 0 && slot_of(e) == s);
        if va < start || va >= end || next.is_none() || swap::count(s) != 1 || cached_frame(s).is_some() || swap::held(s) {
            break;
        }
        n += 1;
    }
    n
}

pub(super) fn unshare(mm: &mut Mm, page: u64, e: u64, prot: u64) -> Fault {
    let Some(f) = mmu::page_frame(e) else { return Fault::Denied };
    if shared(f) {
        mm.pin = page;
        let copy = frame(Some(mm));
        mm.pin = 0;
        let Some(n) = copy else { return Fault::NoMemory };
        // The source is an entry we just read; the destination is this call's own
        // allocation. One check, on the half that came from somebody's page table.
        match live_page(f) {
            Some(p) => page_bytes(n).copy_from_slice(p),
            None => return Fault::Denied,
        }
        mm.space.take(page);
        mmu::flush_tlb_range(page, PAGE);
        let _ = mm.space.map(page, entry_for(n, prot) | mmu::SW_OWNED);
        if put(f) {
            // The old shared page is no longer mapped here and this fault held the last
            // reference to it. It went out of a live mapping, so it waits for the answer
            // of the address space it came out of rather than going straight to the heap,
            // where another core's stale translation would write into it.
            let mut one = [f, 0];
            crate::heap::free_site(crate::heap::site::EVICT);
            mmu::reclaim(&mut one[..1]);
        }
    } else {
        if let Some(s) = uncache(f) {
            swap::free(s);
        }
        let _ = mm.space.map(page, entry_for(f, prot) | mmu::SW_OWNED);
        mmu::flush_tlb_range(page, PAGE);
    }
    publish();
    Fault::Done
}

/// [`unshare`] for a core other than 0: a plain frame, no reclaim, no waiting.
/// False when memory is short, and the copy then answers as it did before.
pub(super) fn quick_unshare(mm: &mut Mm, page: u64, e: u64, prot: u64) -> bool {
    let Some(f) = mmu::page_frame(e) else { return false };
    if shared(f) {
        if crate::swap::free_memory() < crate::swap::marks().1 {
            return false;
        }
        let Some(from) = live_page(f) else { return false };
        let Some(n) = super::raw_frame() else { return false };
        page_bytes(n).copy_from_slice(from);
        mm.space.take(page);
        mmu::flush_tlb_range(page, PAGE);
        let _ = mm.space.map(page, entry_for(n, prot) | mmu::SW_OWNED);
        if put(f) {
            // As in `unshare`: another core running this program may still
            // read the old page through a stale translation.
            let mut one = [f];
            crate::heap::free_site(crate::heap::site::EVICT);
            mmu::reclaim(&mut one);
        }
    } else {
        if let Some(s) = uncache(f) {
            swap::free(s);
        }
        let _ = mm.space.map(page, entry_for(f, prot) | mmu::SW_OWNED);
        mmu::flush_tlb_range(page, PAGE);
    }
    publish();
    true
}

pub fn swap_off(area: usize) -> Result<(), &'static str> {
    let rcs: Vec<Rc<MmCell>> = SPACES.lock().list.iter().filter_map(Weak::upgrade).collect();
    for r in &rcs {
        let Ok(mut g) = r.try_borrow_mut() else { return Err("a program's memory is in use; try again") };
        let mm = &mut *g;
        let mut i = 0;
        while i < mm.vmas.len() {
            let (va, end, prot, plain) = {
                let v = &mm.vmas[i];
                (v.va, v.end(), v.prot, v.object.is_none())
            };
            i += 1;
            if !plain {
                continue;
            }
            let mut at = va;
            while let Some((p, pte)) = next_entry(&mm.space, at, end) {
                at = p + PAGE;
                let e = unsafe { *pte };
                if e & mmu::SW_SWAP == 0 || swap::area_of(slot_of(e)) != area {
                    continue;
                }
                if !matches!(swap_in(mm, p, e, prot, false), Fault::Done) {
                    return Err("there is not enough memory to bring every page back");
                }
            }
            crate::power::watchdog_pet(crate::WATCHDOG_SECONDS);
        }
    }
    drop(rcs);
    let objects: Vec<Rc<Object>> = OBJECTS.lock().list.iter().filter_map(Weak::upgrade).collect();
    for o in &objects {
        let len = o.pages.lock().slots.len();
        for i in 0..len {
            let s = o.pages.lock().slot(i as u64);
            if s & SWAPPED == 0 || swap::area_of(s >> 12) != area {
                continue;
            }
            if i as u64 >= o.size().div_ceil(PAGE) {
                o.pages.lock().slots[i] = 0;
                swap::free(s >> 12);
            } else if o.frame(i as u64).is_none() {
                return Err("there is not enough memory to bring every page back");
            }
        }
    }
    let held: Vec<u64> = COW.lock().cache.iter().filter(|(_, s)| swap::area_of(**s) == area).map(|(f, _)| *f).collect();
    for f in held {
        if let Some(s) = uncache(f) {
            swap::free(s);
        }
    }
    Ok(())
}
