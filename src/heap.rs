use core::alloc::{GlobalAlloc, Layout};
use core::ptr::{self, null_mut};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::sync::SpinLock;

const UNIT: usize = 16;
const QUICK_MOST: usize = 4096;
const CLASSES: usize = QUICK_MOST / UNIT;
const CLASS_BYTES: usize = 32 << 10;
const FRAME: usize = 4096;
const FRAMES_KEPT: usize = 1024;

struct Hole {
    size: usize,
    next: *mut Hole,
}

struct Spare {
    next: *mut Spare,
}

// A frame on the frames list is unowned, so the list uses its first eight bytes for
// the link and these two words after it for the frame's own account of who let it
// go. The mark is what says "nobody owns this page, it is on the free list": a frame
// that comes back off the list without it has been written to since it was freed,
// and a frame that goes on with it already there was given back twice. Both cases
// end with a wild pointer coming out of the list and a 4 KiB `rep stosq` into it,
// which is a general protection fault on whatever core drew the allocation and no
// clue at all as to who did the writing. Cost: two stores per frame freed, one load
// and three comparisons per frame taken, against a page copy that costs a hundred
// times that - so it is always on, not a debug build only, because the thing worth
// catching happens on machines nobody has a debugger attached to.
const MARK: u64 = 0x8000_0000_5f46_5231;
const MARK_AT: usize = 8;
const SITE_AT: usize = 16;

/// Who let a frame go. The release paths say so with [`free_site`] before they hand
/// frames over; the word is advisory and one shared cell, so a race between two
/// cores freeing at once blurs the report and costs nothing else.
pub mod site {
    pub const TASK_RELEASE: u64 = 1; // quarantined removals being given back
    pub const QUARANTINE: u64 = 2; // the context engine handing a held frame over
    pub const FRAME_FREE: u64 = 3; // task::free_frame, a frame nobody had mapped
    pub const FRAME_ARRAY: u64 = 4; // task::free_frames and heap::free_all
    pub const DEALLOC: u64 = 5; // GlobalAlloc::dealloc, so a Vec, Box or String
    pub const EVICT: u64 = 6; // the reclaim and page-cache paths
}
/// Whatever was last said, said again: the low byte is the path and the next one the
/// core, and the frame keeps a copy of both with the running count of frees in the
/// high bits. Advisory and blurred by a race between two cores, which is the right
/// trade for a diagnostic - the frame number and the path are the two things an
/// operator cannot otherwise get, and a page dump of the broken frame gives the rest.
pub fn free_site(which: u64) {
    FREE_SITE.store(which | (crate::smp::core_id() as u64) << 8, Ordering::Relaxed);
}

static FREE_SITE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(site::FRAME_ARRAY);
static FREED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// What went wrong with the frames list, oldest first, for the kernel thread to
/// print. Latched under the heap lock and read without it, because printing takes
/// memory and the reporter must not be the code holding the allocator.
#[derive(Clone, Copy)]
pub struct Smash {
    pub frame: u64,
    pub mark: u64,
    pub site: u64,
    pub freed: u64,
    pub double: bool,
}

static SMASHED: SpinLock<[Option<Smash>; 8]> = SpinLock::new([None; 8]);
pub static BROKEN: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub static DOUBLED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The worst thing so far, for whoever is asked about memory. Takes the lock only to
/// copy two words out, and never prints: a caller inside the allocator must not
/// reach the console, which allocates.
pub fn smashed() -> Option<Smash> {
    let all = SMASHED.lock();
    (0..8).find_map(|i| all[i])
}

/// How many damaged frames have been found and how many double frees refused, for the
/// panel. The first record says what happened; the counts say whether it keeps
/// happening, which is the difference between one bad driver and a rule nobody keeps.
pub fn break_count() -> (u64, u64) {
    (BROKEN.load(Ordering::Relaxed), DOUBLED.load(Ordering::Relaxed))
}

#[derive(Clone, Copy)]
struct Quick {
    head: *mut Spare,
    len: usize,
}

const EMPTY: Quick = Quick { head: null_mut(), len: 0 };

struct Heap {
    head: *mut Hole,
    start: usize,
    end: usize,
    used: usize,
    size: usize,
    quick: [Quick; CLASSES],
    frames: Quick,
}

unsafe impl Send for Heap {}

pub struct Allocator(SpinLock<Heap>);

#[global_allocator]
static HEAP: Allocator = Allocator(SpinLock::new(Heap { head: null_mut(), start: 0, end: 0, used: 0, size: 0, quick: [EMPTY; CLASSES], frames: EMPTY }));
static RELIEVING: AtomicBool = AtomicBool::new(false);

fn relieve() -> bool {
    if RELIEVING.swap(true, Ordering::Acquire) {
        return false;
    }
    let freed = crate::task::relieve();
    RELIEVING.store(false, Ordering::Release);
    freed
}

pub fn init(start: u64, end: u64) {
    let start = (start as usize).next_multiple_of(UNIT);
    let end = end as usize & !(UNIT - 1);
    if end <= start + UNIT {
        return;
    }
    let mut heap = HEAP.0.lock();
    let hole = start as *mut Hole;
    unsafe { hole.write(Hole { size: end - start, next: null_mut() }) };
    heap.head = hole;
    heap.start = start;
    heap.end = end;
    heap.size = end - start;
}

pub fn add(start: u64, end: u64) -> usize {
    let start = (start as usize).next_multiple_of(UNIT);
    let end = end as usize & !(UNIT - 1);
    if end <= start + UNIT {
        return 0;
    }
    let mut heap = HEAP.0.lock();
    if heap.size == 0 {
        drop(heap);
        init(start as u64, end as u64);
        return end - start;
    }
    heap.insert(start, end - start);
    heap.start = heap.start.min(start);
    heap.end = heap.end.max(end);
    heap.size += end - start;
    end - start
}

pub fn free_all(addrs: &mut [u64], layout: Layout) {
    free_site(site::FRAME_ARRAY);
    addrs.sort_unstable();
    let (size, align) = size_of_request(layout);
    let mut heap = HEAP.0.lock();
    let mut prev = null_mut();
    for &a in addrs.iter() {
        // A zero in the array is a caller that lost a page, not a page. Planting a
        // hole at address 0 makes the next first-fit allocation return null while
        // real memory sits free, and it coalesces with the true first hole, so one
        // lost page turns into spurious out-of-memory everywhere. Refusing it costs
        // a compare on a path that is already walking a lock and a list.
        if a == 0 {
            continue;
        }
        heap.used -= size;
        if !heap.keep(a as usize, size, align) {
            prev = heap.insert_from(prev, a as usize, size);
        }
    }
}

pub fn holes() -> (usize, usize, usize, usize) {
    let heap = HEAP.0.lock();
    let (mut largest, mut pages, mut cur) = (0, 0, heap.head);
    while !cur.is_null() {
        let (addr, size, next) = unsafe { (cur as usize, (*cur).size, (*cur).next) };
        largest = largest.max(size);
        pages += (addr + size).saturating_sub(addr.next_multiple_of(FRAME)) / FRAME;
        cur = next;
    }
    let kept = heap.quick.iter().enumerate().map(|(k, q)| q.len * (k + 1) * UNIT).sum::<usize>();
    (largest, pages, kept, heap.frames.len)
}

pub fn usage() -> (usize, usize) {
    let heap = HEAP.0.lock();
    (heap.used, heap.size)
}

fn size_of_request(layout: Layout) -> (usize, usize) {
    (layout.size().max(1).next_multiple_of(UNIT), layout.align().max(UNIT))
}

impl Quick {
    fn pop(&mut self) -> *mut u8 {
        let top = self.head;
        if !top.is_null() {
            self.head = unsafe { (*top).next };
            self.len -= 1;
        }
        top as *mut u8
    }

    fn push(&mut self, addr: usize) {
        let spare = addr as *mut Spare;
        unsafe { spare.write(Spare { next: self.head }) };
        self.head = spare;
        self.len += 1;
    }

    /// A frame onto the list, marked. Returns false, and drops the frame on the
    /// floor, when it was already there: giving a page back twice would put the same
    /// address on the list twice, which hands one page to two owners and is the far
    /// worse of the two mistakes to get wrong.
    fn push_frame(&mut self, bounds: (usize, usize), addr: usize) -> bool {
        let words = addr as *mut u64;
        let was = unsafe { core::ptr::read_unaligned(words) };
        let at = unsafe { core::ptr::read_unaligned(words.wrapping_add(MARK_AT / 8)) };
        if at == MARK {
            let n = DOUBLED.fetch_add(1, Ordering::Relaxed);
            if n < 8 {
                latch(Smash { frame: addr as u64, mark: was, site: unsafe { core::ptr::read_unaligned(words.wrapping_add(SITE_AT / 8) as *const u64) }, freed: 0, double: true });
            }
            return false;
        }
        let spare = addr as *mut Spare;
        unsafe {
            spare.write(Spare { next: self.head });
            core::ptr::write_unaligned(words.wrapping_add(MARK_AT / 8), MARK);
            core::ptr::write_unaligned(
                words.wrapping_add(SITE_AT / 8),
                FREE_SITE.load(Ordering::Relaxed) | (FREED.load(Ordering::Relaxed) << 16),
            );
        }
        FREED.fetch_add(1, Ordering::Relaxed);
        let _ = bounds;
        self.head = spare;
        self.len += 1;
        true
    }

    /// A frame off the list, checked. A bad one means the chain past it cannot be
    /// trusted at all, so the rest of the list is abandoned rather than walked: the
    /// frames after a smashed link are unreachable either way, and handing out one
    /// more of them is how a leaked page becomes a corrupted one.
    fn pop_frame(&mut self, bounds: (usize, usize)) -> *mut u8 {
        let top = match self.head as usize {
            0 => return null_mut(),
            a => a,
        };
        // The address is judged before it is read through. A head that is somebody's
        // data would otherwise fault here - inside the allocator, with its lock held,
        // which is the same crash this check exists to turn into a line on a panel.
        if top % FRAME != 0 || top < bounds.0 || top >= bounds.1 {
            report(top as u64, 0, 0);
            self.head = null_mut();
            self.len = 0;
            return null_mut();
        }
        let words = top as *mut u64;
        let mark = unsafe { core::ptr::read_unaligned(words.wrapping_add(MARK_AT / 8)) };
        let site = unsafe { core::ptr::read_unaligned(words.wrapping_add(SITE_AT / 8)) };
        if mark != MARK {
            report(top as u64, mark, site);
            self.head = null_mut();
            self.len = 0;
            return null_mut();
        }
        self.head = unsafe { (*(top as *const Spare)).next };
        self.len -= 1;
        unsafe {
            core::ptr::write_unaligned(words.wrapping_add(MARK_AT / 8), 0);
            core::ptr::write_unaligned(words.wrapping_add(SITE_AT / 8), 0);
        }
        top as *mut u8
    }
}

/// One damaged frame more, with the first one kept in detail. The frames past it are
/// unreachable either way, so the count is the only thing that can still grow.
fn report(frame: u64, mark: u64, site: u64) {
    let n = BROKEN.fetch_add(1, Ordering::Relaxed);
    if n < 8 {
        latch(Smash { frame, mark, site, freed: FREED.load(Ordering::Relaxed), double: false });
    }
}

fn latch(s: Smash) {
    let mut all = SMASHED.lock();
    for slot in all.iter_mut() {
        if slot.is_none() {
            *slot = Some(s);
            return;
        }
    }
}

impl Heap {
    fn quick(&mut self, size: usize, align: usize) -> Option<(&mut Quick, usize)> {
        if size == FRAME && align == FRAME {
            return Some((&mut self.frames, FRAMES_KEPT));
        }
        (align <= UNIT && size <= QUICK_MOST).then(|| (&mut self.quick[size / UNIT - 1], (CLASS_BYTES / size).max(8)))
    }

    fn keep(&mut self, addr: usize, size: usize, align: usize) -> bool {
        let frame = size == FRAME && align == FRAME;
        let bounds = (self.start, self.end);
        match self.quick(size, align) {
            Some((q, most)) if q.len < most => {
                if frame {
                    q.push_frame(bounds, addr)
                } else {
                    q.push(addr);
                    true
                }
            }
            _ => false,
        }
    }

    fn drain(&mut self) -> bool {
        let mut any = false;
        for class in 0..=CLASSES {
            let size = if class == CLASSES { FRAME } else { (class + 1) * UNIT };
            loop {
                let bounds = (self.start, self.end);
                let q = if class == CLASSES { &mut self.frames } else { &mut self.quick[class] };
                let p = if class == CLASSES { q.pop_frame(bounds) } else { q.pop() };
                if p.is_null() {
                    break;
                }
                self.insert(p as usize, size);
                any = true;
            }
        }
        any
    }

    fn alloc_or_drain(&mut self, layout: Layout) -> *mut u8 {
        let p = self.alloc(layout);
        if p.is_null() && self.drain() { self.alloc(layout) } else { p }
    }

    fn alloc(&mut self, layout: Layout) -> *mut u8 {
        let (size, align) = size_of_request(layout);
        let bounds = (self.start, self.end);
        if let Some((q, _)) = self.quick(size, align) {
            let p = if size == FRAME && align == FRAME { q.pop_frame(bounds) } else { q.pop() };
            if !p.is_null() {
                self.used += size;
                return p;
            }
        }
        let mut prev: *mut Hole = null_mut();
        let mut cur = self.head;
        while !cur.is_null() {
            let (addr, hole_size, next) = unsafe { (cur as usize, (*cur).size, (*cur).next) };
            let mut at = addr.next_multiple_of(align);
            if at != addr && at - addr < UNIT {
                at += align;
            }
            if let Some(end) = at.checked_add(size).filter(|&e| e <= addr + hole_size) {
                let front = at - addr;
                let back = addr + hole_size - end;
                let mut link = next;
                if back > 0 {
                    let tail = end as *mut Hole;
                    unsafe { tail.write(Hole { size: back, next }) };
                    link = tail;
                }
                if front > 0 {
                    unsafe { (*cur).size = front };
                    unsafe { (*cur).next = link };
                } else if prev.is_null() {
                    self.head = link;
                } else {
                    unsafe { (*prev).next = link };
                }
                self.used += size;
                return at as *mut u8;
            }
            prev = cur;
            cur = next;
        }
        null_mut()
    }

    fn free(&mut self, ptr: *mut u8, layout: Layout) {
        // As in `free_all`: a null free is a caller that lost something, and a hole
        // at address 0 would make the heap report and then hand back failures.
        if ptr.is_null() {
            return;
        }
        let (size, align) = size_of_request(layout);
        free_site(site::DEALLOC);
        self.used -= size;
        if !self.keep(ptr as usize, size, align) {
            self.insert(ptr as usize, size);
        }
    }

    fn insert(&mut self, addr: usize, size: usize) {
        self.insert_from(null_mut(), addr, size);
    }

    fn insert_from(&mut self, from: *mut Hole, addr: usize, size: usize) -> *mut Hole {
        let mut prev = from;
        let mut next = if from.is_null() { self.head } else { unsafe { (*from).next } };
        while !next.is_null() && (next as usize) < addr {
            prev = next;
            next = unsafe { (*next).next };
        }
        let hole = addr as *mut Hole;
        unsafe { hole.write(Hole { size, next }) };
        if !next.is_null() && addr + size == next as usize {
            unsafe {
                (*hole).size += (*next).size;
                (*hole).next = (*next).next;
            }
        }
        if prev.is_null() {
            self.head = hole;
            hole
        } else if prev as usize + unsafe { (*prev).size } == addr {
            unsafe {
                (*prev).size += (*hole).size;
                (*prev).next = (*hole).next;
            }
            prev
        } else {
            unsafe { (*prev).next = hole };
            hole
        }
    }
}

unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = self.0.lock().alloc_or_drain(layout);
        if p.is_null() && relieve() { self.0.lock().alloc_or_drain(layout) } else { p }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        self.0.lock().free(ptr, layout)
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let Ok(new_layout) = Layout::from_size_align(new_size, layout.align()) else { return null_mut() };
        if size_of_request(new_layout).0 == size_of_request(layout).0 {
            return ptr;
        }
        let new = unsafe { self.alloc(new_layout) };
        if !new.is_null() {
            unsafe {
                ptr::copy_nonoverlapping(ptr, new, layout.size().min(new_size));
                self.dealloc(ptr, layout);
            }
        }
        new
    }
}
