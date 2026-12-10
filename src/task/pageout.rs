use alloc::collections::BTreeMap;
use alloc::rc::{Rc, Weak};
use alloc::vec::Vec;
use core::cell::{RefCell, RefMut};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::{BLOCK, DIRTY, ENTRIES, FILES, Fault, GIB, Mm, Object, PAGE, PROT_EXEC, SWAPPED, Space, entry_for, frame_of, free_frame, free_frames, index, new_frame, page_bytes, publish, table};
use crate::sync::SpinLock;
use crate::{cache, mmu, swap};

const SCAN: usize = 1 << 20;
const OBJECT_SCAN: usize = 1 << 14;
const TRIES: usize = 16;
const AHEAD: usize = 16;

struct Spaces {
    list: Vec<Weak<RefCell<Mm>>>,
    hand: usize,
}

unsafe impl Send for Spaces {}

struct Objects {
    list: Vec<Weak<Object>>,
    hand: usize,
}

unsafe impl Send for Objects {}

struct Cow {
    refs: BTreeMap<u64, u32>,
    cache: BTreeMap<u64, u64>,
    slots: BTreeMap<u64, u64>,
}

static SPACES: SpinLock<Spaces> = SpinLock::new(Spaces { list: Vec::new(), hand: 0 });
static OBJECTS: SpinLock<Objects> = SpinLock::new(Objects { list: Vec::new(), hand: 0 });
static HOT: AtomicUsize = AtomicUsize::new(0);
static OBJECTS_FIRST: AtomicBool = AtomicBool::new(false);
static COW: SpinLock<Cow> = SpinLock::new(Cow { refs: BTreeMap::new(), cache: BTreeMap::new(), slots: BTreeMap::new() });

#[derive(Clone, Copy, PartialEq)]
enum How {
    Skip,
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
}

struct Gone {
    object: Rc<Object>,
    index: usize,
    frame: u64,
    ptes: Vec<(usize, *mut u64)>,
}

pub(super) fn track(mm: &Rc<RefCell<Mm>>) {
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

pub(super) fn share(frame: u64) {
    *COW.lock().refs.entry(frame).or_insert(1) += 1;
}

fn shared(frame: u64) -> bool {
    COW.lock().refs.contains_key(&frame)
}

pub(super) fn put(frame: u64) -> bool {
    let mut c = COW.lock();
    if let Some(n) = c.refs.get_mut(&frame) {
        *n -= 1;
        if *n <= 1 {
            c.refs.remove(&frame);
        }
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

fn cached_slot(frame: u64) -> Option<u64> {
    COW.lock().cache.get(&frame).copied()
}

fn cached_frame(slot: u64) -> Option<u64> {
    COW.lock().slots.get(&slot).copied()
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
    if let Some(m) = current.as_deref() {
        HOT.store(m as *const Mm as usize, Ordering::Relaxed);
    }
    let (min, low, _) = swap::marks();
    let mut free = swap::free_memory();
    if free < low {
        swap::wake();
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
    let rcs: Vec<Rc<RefCell<Mm>>> = SPACES.lock().list.iter().filter_map(Weak::upgrade).collect();
    let cur = current.map(|m| m as *mut Mm);
    let mut guards: Vec<RefMut<Mm>> = Vec::new();
    let mut mms: Vec<*mut Mm> = Vec::new();
    let mut busy = false;
    if guards.try_reserve(rcs.len()).is_err() || mms.try_reserve(rcs.len() + 1).is_err() {
        return (0, false);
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
    let (mut freed, mut aged) = (0, false);
    let mut add = |(n, a): (usize, bool)| {
        freed += n;
        aged |= a;
        freed
    };
    let first = !busy && swap::active() && OBJECTS_FIRST.fetch_xor(true, Ordering::Relaxed);
    let mut got = if first { add(objects(want, &mms)) } else { 0 };
    if swap::active() && got < want {
        got = add(private(want - got, &mms, cur.unwrap_or(HOT.load(Ordering::Relaxed) as *mut Mm)));
    }
    if !first && got < want && !busy {
        add(objects(want - got, &mms));
    }
    drop(guards);
    (freed, aged)
}

fn scan(mm: &mut Mm, want: usize, victims: &mut Vec<Victim>, scanned: &mut usize, aged: &mut bool) -> bool {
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
                let e = unsafe { *pte };
                if e & mmu::SW_OWNED != 0
                    && let Some(f) = mmu::page_frame(e)
                    && !mm.held(p)
                {
                    if mmu::page_young(e) {
                        unsafe { *pte = mmu::old(e) };
                        *aged = true;
                    } else {
                        victims.push(Victim { pte, entry: e, frame: f, slot: 0, how: How::Skip });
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
    true
}

fn private(want: usize, mms: &[*mut Mm], hot: *mut Mm) -> (usize, bool) {
    let n = mms.len();
    let mut victims: Vec<Victim> = Vec::new();
    let mut order: Vec<usize> = Vec::new();
    if n == 0 || victims.try_reserve(want).is_err() || order.try_reserve(n).is_err() {
        return (0, false);
    }
    let mut scanned = 0;
    let mut aged = false;
    let start = SPACES.lock().hand % n;
    order.extend((start..start + n).map(|j| j % n).filter(|&j| mms[j] != hot));
    order.extend((0..n).filter(|&j| mms[j] == hot));
    let mut k = 0;
    while k < 2 * n && victims.len() < want && scanned < SCAN {
        let mm = unsafe { &mut *mms[order[k % n]] };
        if !scan(mm, want, &mut victims, &mut scanned, &mut aged) {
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
            (How::Write, 0)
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
    let got = swap::alloc(need, &mut slots);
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
    if got > 0 && !swap::write(&slots[..got], &frames) {
        for v in victims.iter_mut().filter(|v| writes(v)) {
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

fn objects(want: usize, mms: &[*mut Mm]) -> (usize, bool) {
    let mut all: Vec<Rc<Object>> = Vec::new();
    if swap::active() {
        all.extend(OBJECTS.lock().list.iter().filter_map(Weak::upgrade));
    }
    all.extend(FILES.lock().0.values().filter_map(Weak::upgrade));
    if all.is_empty() {
        return (0, false);
    }
    let start = OBJECTS.lock().hand % all.len();
    let mut victims: Vec<Gone> = Vec::new();
    let mut aged = false;
    let mut looked = 0;
    let mut k = 0;
    while k < all.len() && victims.len() < want && looked < OBJECT_SCAN {
        let o = &all[(start + k) % all.len()];
        if !o.pinned.get() {
            visit(o, want, mms, &mut victims, &mut looked, &mut aged);
        }
        if victims.len() >= want {
            break;
        }
        k += 1;
    }
    OBJECTS.lock().hand = (start + k) % all.len();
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
                    g.object.pages.borrow_mut()[g.index] = (s << 12) | SWAPPED;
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
        let slot = g.object.pages.borrow()[g.index];
        if frame_of(slot) != g.frame || (slot & DIRTY != 0 && !write_back(&g.object, g.index)) {
            continue;
        }
        g.object.pages.borrow_mut()[g.index] = 0;
        drop_frame(g.frame);
        freed += 1;
    }
    free_frames(&mut done);
    (freed, aged)
}

fn visit(o: &Rc<Object>, want: usize, mms: &[*mut Mm], victims: &mut Vec<Gone>, looked: &mut usize, aged: &mut bool) {
    let mut maps: Vec<(usize, u64, u64, u64, bool)> = Vec::new();
    for (m, &p) in mms.iter().enumerate() {
        let mm = unsafe { &*p };
        for v in &mm.vmas {
            if v.object.as_ref().is_some_and(|s| Rc::ptr_eq(&s.0, o)) {
                maps.push((m, v.va, v.offset, v.len, v.locked));
            }
        }
    }
    let Ok(len) = o.pages.try_borrow().map(|p| p.len()) else { return };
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
        let slot = o.pages.borrow()[at];
        if slot == 0 || slot & SWAPPED != 0 {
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

pub(super) fn peek(entry: u64, out: &mut [u8]) -> bool {
    let slot = slot_of(entry);
    match cached_frame(slot) {
        Some(f) => {
            out.copy_from_slice(page_bytes(f));
            true
        }
        None => out.len() == PAGE as usize && swap::read(slot, out.as_mut_ptr() as u64),
    }
}

pub(super) fn swap_in(mm: &mut Mm, page: u64, e: u64, prot: u64) -> Fault {
    let slot = slot_of(e);
    if let Some(f) = cached_frame(slot) {
        share(f);
        swap::free(slot);
        let _ = mm.space.map(page, cow(entry_for(f, prot)) | mmu::SW_OWNED);
        publish();
        return Fault::Done;
    }
    let Some(f) = frame(Some(mm)) else { return Fault::NoMemory };
    let mut frames = [0u64; AHEAD];
    frames[0] = f;
    let n = 1 + ahead(mm, page, slot, &mut frames[1..]);
    let got = swap::read_many(slot, &frames[..n]);
    for &extra in &frames[got.max(1)..n] {
        free_frame(extra);
    }
    if got == 0 {
        free_frame(f);
        return Fault::Denied;
    }
    if prot & PROT_EXEC != 0 {
        for &g in &frames[..got] {
            cache::clean_invalidate(g as usize, PAGE as usize);
        }
        cache::invalidate_icache();
    }
    for (k, &g) in frames[..got].iter().enumerate().skip(1) {
        swap::free(slot + k as u64);
        let _ = mm.space.map(page + k as u64 * PAGE, entry_for(g, prot) | mmu::SW_OWNED);
    }
    let entry = if swap::count(slot) > 1 {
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

fn ahead(mm: &Mm, page: u64, slot: u64, frames: &mut [u64]) -> usize {
    let Some(i) = mm.vma(page) else { return 0 };
    let end = mm.vmas[i].end();
    let (_, low, _) = swap::marks();
    let mut n = 0;
    while n < frames.len() {
        let (va, s) = (page + (n as u64 + 1) * PAGE, slot + n as u64 + 1);
        let next = mm.space.entry(va).filter(|&e| e & mmu::SW_SWAP != 0 && slot_of(e) == s);
        if va >= end || next.is_none() || swap::count(s) != 1 || cached_frame(s).is_some() || swap::free_memory() < low + 2 * PAGE {
            break;
        }
        let Some(f) = new_frame() else { break };
        frames[n] = f;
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
        page_bytes(n).copy_from_slice(page_bytes(f));
        mm.space.take(page);
        mmu::flush_tlb();
        let _ = mm.space.map(page, entry_for(n, prot) | mmu::SW_OWNED);
        if put(f) {
            free_frame(f);
        }
    } else {
        if let Some(s) = uncache(f) {
            swap::free(s);
        }
        let _ = mm.space.map(page, entry_for(f, prot) | mmu::SW_OWNED);
        mmu::flush_tlb();
    }
    publish();
    Fault::Done
}

pub fn swap_off(area: usize) -> Result<(), &'static str> {
    let rcs: Vec<Rc<RefCell<Mm>>> = SPACES.lock().list.iter().filter_map(Weak::upgrade).collect();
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
                if !matches!(swap_in(mm, p, e, prot), Fault::Done) {
                    return Err("there is not enough memory to bring every page back");
                }
            }
            crate::power::watchdog_pet(crate::WATCHDOG_SECONDS);
        }
    }
    drop(rcs);
    let objects: Vec<Rc<Object>> = OBJECTS.lock().list.iter().filter_map(Weak::upgrade).collect();
    for o in &objects {
        let len = o.pages.borrow().len();
        for i in 0..len {
            let s = o.pages.borrow()[i];
            if s & SWAPPED == 0 || swap::area_of(s >> 12) != area {
                continue;
            }
            if i as u64 >= o.size.get().div_ceil(PAGE) {
                o.pages.borrow_mut()[i] = 0;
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
