use core::alloc::{GlobalAlloc, Layout};
use core::ptr::{self, null_mut};
use core::sync::atomic::{AtomicBool, Ordering};

use crate::sync::SpinLock;

// Pages come from a buddy allocator: free memory is kept as blocks of 1, 2, 4 ... 1024
// pages on a list for each size, so taking a page or giving one back costs the same few
// steps however scattered the free memory is. Anything smaller than a page is cut from
// 32 KiB slabs of one size each, which is as cheap. What this replaced was one list of
// holes in address order, walked from the start with every core shut out: on a machine
// that had been up for three hours a walk took milliseconds, and the search for one
// large block could take seconds.
const UNIT: usize = 16;
const FRAME: usize = 4096;
const FRAMES_KEPT: usize = 1024;
/// The largest block on a list: 1024 pages, 4 MiB.
const TOP: usize = 10;
const ORDERS: usize = TOP + 1;
const REGIONS: usize = 96;
const SLAB_ORDER: usize = 3;
const SLAB: usize = FRAME << SLAB_ORDER;
const SLAB_HEAD: usize = 64;
const SLAB_MAGIC: u32 = 0x51ab_b1c5;
const SIZES: [u16; 32] = [16, 32, 48, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 640, 768, 896, 1024, 1280, 1536, 1792, 2048, 2720, 3264, 4080, 5440, 6528, 8176, 10896, 0];
const CLASSES: usize = SIZES.len() - 1;
const SMALL_MOST: usize = SIZES[CLASSES - 1] as usize;
/// The class for each multiple of 16 up to 1024.
const CLASS_OF: [u8; 65] = {
    let mut t = [0u8; 65];
    let (mut k, mut c) = (0, 0);
    while k < t.len() {
        while (SIZES[c] as usize) < k * UNIT {
            c += 1;
        }
        t[k] = c as u8;
        k += 1;
    }
    t
};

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

/// The head of a free block: the block holds its own links.
struct Link {
    next: *mut Link,
    prev: *mut Link,
}

/// One range of memory. `state` has a byte for each page: 0, or a free block's order
/// plus one at the block's first page. It sits in the range's own first pages.
///
/// Nothing from `fresh` on has been handed out yet, and neither it nor its part of `state`
/// is written before it is needed: the heap is filled while the firmware's page tables are
/// still in use, and those protect some of what is free. It also means that what starts
/// early, the devices among it, is given low addresses.
#[derive(Clone, Copy)]
struct Region {
    start: usize,
    fresh: usize,
    end: usize,
    state: *mut u8,
    /// Which orders have a block, one bit each.
    some: u32,
    free: [*mut Link; ORDERS],
}

const NOWHERE: Region = Region { start: 0, fresh: 0, end: 0, state: null_mut(), some: 0, free: [null_mut(); ORDERS] };

/// The head of a slab, at its first byte. A slab with room is on its class's list.
struct Slab {
    next: *mut Slab,
    prev: *mut Slab,
    free: *mut Spare,
    magic: u32,
    class: u16,
    used: u16,
    /// How many were ever handed out: the ones past it have never been touched.
    fresh: u16,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Small(usize),
    Pages(usize),
}

struct Heap {
    used: usize,
    size: usize,
    start: usize,
    end: usize,
    count: usize,
    last: usize,
    frames: Quick,
    slabs: [*mut Slab; CLASSES],
    regions: [Region; REGIONS],
}

unsafe impl Send for Heap {}

pub struct Allocator(SpinLock<Heap>);

impl Allocator {
    const fn new() -> Self {
        Self(SpinLock::new(Heap { used: 0, size: 0, start: 0, end: 0, count: 0, last: 0, frames: Quick { head: null_mut(), len: 0 }, slabs: [null_mut(); CLASSES], regions: [NOWHERE; REGIONS] }))
    }
}

#[cfg_attr(target_os = "none", global_allocator)]
static HEAP: Allocator = Allocator::new();
static RELIEVING: AtomicBool = AtomicBool::new(false);

fn relieve() -> bool {
    if RELIEVING.swap(true, Ordering::Acquire) {
        return false;
    }
    let freed = crate::task::relieve();
    RELIEVING.store(false, Ordering::Release);
    freed
}

/// Gives a range of memory to the heap, and says how much of it can be handed out.
pub fn add(start: u64, end: u64) -> usize {
    let start = (start as usize).next_multiple_of(FRAME).max(FRAME);
    let end = end as usize & !(FRAME - 1);
    if end <= start + FRAME {
        return 0;
    }
    HEAP.0.lock().join(start, end)
}

pub fn free_all(addrs: &mut [u64], layout: Layout) {
    free_site(site::FRAME_ARRAY);
    let kind = kind_of(layout);
    // The lock shuts every core out, so a long list is given back a part at a time.
    for some in addrs.chunks(64) {
        let mut heap = HEAP.0.lock();
        for &a in some {
            // A zero in the array is a caller that lost a page, not a page.
            if a != 0 {
                heap.give(a as usize, kind);
            }
        }
    }
}

/// The largest free block, how many pages are free, the bytes free inside slabs, and the
/// pages on the frame list.
pub fn holes() -> (usize, usize, usize, usize) {
    let heap = HEAP.0.lock();
    let (mut largest, mut pages, mut kept) = (0, 0, 0);
    for r in &heap.regions[..heap.count] {
        pages += (r.end - r.fresh) / FRAME;
        for order in 0..ORDERS {
            let (mut n, mut cur) = (0, r.free[order]);
            while !cur.is_null() {
                n += 1;
                cur = unsafe { (*cur).next };
            }
            pages += n << order;
            if n > 0 {
                largest = largest.max(FRAME << order);
            }
        }
        largest = largest.max(r.longest_top()).max(r.end - r.fresh);
    }
    for (class, &head) in heap.slabs.iter().enumerate() {
        let mut cur = head;
        while !cur.is_null() {
            kept += (room(class) - unsafe { (*cur).used } as usize) * SIZES[class] as usize;
            cur = unsafe { (*cur).next };
        }
    }
    (largest, pages, kept, heap.frames.len)
}

pub fn usage() -> (usize, usize) {
    let heap = HEAP.0.lock();
    (heap.used, heap.size)
}

/// The largest power of two every object of a class starts on a multiple of.
const fn natural(class: usize) -> usize {
    1 << SIZES[class].trailing_zeros()
}

const fn first(class: usize) -> usize {
    if natural(class) > SLAB_HEAD { natural(class) } else { SLAB_HEAD }
}

const fn room(class: usize) -> usize {
    (SLAB - first(class)) / SIZES[class] as usize
}

fn kind_of(layout: Layout) -> Kind {
    let (size, align) = (layout.size().max(1), layout.align());
    let pages = Kind::Pages(size.div_ceil(FRAME));
    if size > SMALL_MOST || align >= FRAME || size.next_multiple_of(UNIT).is_multiple_of(FRAME) {
        return pages;
    }
    let mut class = if size <= 1024 { CLASS_OF[size.div_ceil(UNIT)] as usize } else { CLASS_OF[64] as usize };
    while class < CLASSES && ((SIZES[class] as usize) < size || natural(class) < align) {
        class += 1;
    }
    if class < CLASSES { Kind::Small(class) } else { pages }
}

impl Kind {
    fn bytes(self) -> usize {
        match self {
            Kind::Small(class) => SIZES[class] as usize,
            Kind::Pages(n) => n * FRAME,
        }
    }
}

impl Quick {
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

impl Region {
    fn page(&self, addr: usize) -> usize {
        (addr - self.start) / FRAME
    }

    fn state(&self, addr: usize) -> u8 {
        unsafe { *self.state.add(self.page(addr)) }
    }

    fn mark(&mut self, addr: usize, to: u8) {
        unsafe { *self.state.add(self.page(addr)) = to };
    }

    fn holds(&self, addr: usize) -> bool {
        addr >= self.start && addr < self.end
    }

    fn push(&mut self, addr: usize, order: usize) {
        let block = addr as *mut Link;
        let next = self.free[order];
        unsafe { block.write(Link { next, prev: null_mut() }) };
        if !next.is_null() {
            unsafe { (*next).prev = block };
        }
        self.free[order] = block;
        self.some |= 1 << order;
        self.mark(addr, order as u8 + 1);
    }

    /// Takes a block off its list. A block whose neighbours do not name it has been written
    /// to since it was freed: the list is dropped there rather than followed further.
    fn unlink(&mut self, addr: usize, order: usize) {
        let block = addr as *mut Link;
        let (next, prev) = unsafe { ((*block).next, (*block).prev) };
        self.mark(addr, 0);
        let sound = |l: *mut Link| l.is_null() || (l as usize).is_multiple_of(FRAME << order) && self.holds(l as usize);
        if !sound(next) || !sound(prev) || (!next.is_null() && unsafe { (*next).prev } != block) || (prev.is_null() && self.free[order] != block) || (!prev.is_null() && unsafe { (*prev).next } != block) {
            report(addr as u64, next as u64, 0);
            self.free[order] = null_mut();
            self.some &= !(1 << order);
            return;
        }
        if !next.is_null() {
            unsafe { (*next).prev = prev };
        }
        if prev.is_null() {
            self.free[order] = next;
            if next.is_null() {
                self.some &= !(1 << order);
            }
        } else {
            unsafe { (*prev).next = next };
        }
    }

    /// Gives a block back, joined with its other half for as long as that is free too.
    fn free_block(&mut self, mut addr: usize, mut order: usize) {
        while order < TOP {
            let half = addr ^ (FRAME << order);
            if half < self.start || half + (FRAME << order) > self.end || self.state(half) != order as u8 + 1 {
                break;
            }
            self.unlink(half, order);
            addr = addr.min(half);
            order += 1;
        }
        self.push(addr, order);
    }

    fn free_run(&mut self, mut addr: usize, mut pages: usize) {
        while pages > 0 {
            let order = ((addr / FRAME).trailing_zeros() as usize).min(pages.ilog2() as usize).min(TOP);
            self.free_block(addr, order);
            addr += FRAME << order;
            pages -= 1 << order;
        }
    }

    /// Puts the next of the fresh memory on the lists, at least this much of it, up to a
    /// multiple of the largest block. False when there is none.
    fn grow(&mut self, pages: usize) -> bool {
        let begin = self.fresh;
        let stop = (begin + pages * FRAME).next_multiple_of(FRAME << TOP).min(self.end);
        if begin == stop {
            return false;
        }
        unsafe { ptr::write_bytes(self.state.add(self.page(begin)), 0, (stop - begin) / FRAME) };
        self.fresh = stop;
        // Backwards, so that the lowest block of a size is first on its list.
        let mut end = stop;
        while end > begin {
            let order = ((end / FRAME).trailing_zeros() as usize).min(((end - begin) / FRAME).ilog2() as usize).min(TOP);
            end -= FRAME << order;
            self.free_block(end, order);
        }
        true
    }

    fn take(&mut self, pages: usize, order: usize) -> Option<usize> {
        while self.some >> order == 0 {
            if !self.grow(1) {
                return None;
            }
        }
        let from = (self.some >> order).trailing_zeros() as usize + order;
        let addr = self.free[from] as usize;
        self.unlink(addr, from);
        for o in (order..from).rev() {
            self.push(addr + (FRAME << o), o);
        }
        self.free_run(addr + pages * FRAME, (1 << order) - pages);
        Some(addr)
    }

    /// Pages out of several free blocks in a row: more than the largest block has, or, with
    /// `top` false, fewer, when no single block is large enough.
    fn large(&mut self, pages: usize, align: usize, top: bool) -> Option<usize> {
        loop {
            if let Some((from, at)) = self.run(pages, align, top) {
                self.cut(from, at, pages);
                return Some(at);
            }
            if !self.grow(pages) {
                return None;
            }
        }
    }

    /// Takes pages out of a run of free blocks starting at `from`.
    fn cut(&mut self, from: usize, at: usize, pages: usize) {
        let (end, mut p) = (at + pages * FRAME, from);
        let (mut low, mut high) = (from, from);
        while p < end {
            let order = self.state(p) as usize - 1;
            self.unlink(p, order);
            p += FRAME << order;
            if p <= at {
                self.push(p - (FRAME << order), order);
                low = p;
            }
            high = p;
        }
        self.free_run(low, (at - low) / FRAME);
        self.free_run(end, (high - end) / FRAME);
    }

    /// A run of free blocks with room for `pages`, looking only at the largest blocks or
    /// at every one. The second is a pass over a byte for each page, and the last resort.
    fn run(&self, pages: usize, align: usize, top: bool) -> Option<(usize, usize)> {
        let step = if top { FRAME << TOP } else { FRAME };
        let mut p = self.start.next_multiple_of(step);
        let mut from = None;
        while p < self.fresh {
            let s = self.state(p) as usize;
            if s == 0 || (top && s != TOP + 1) {
                from = None;
                p += step;
                continue;
            }
            let start = *from.get_or_insert(p);
            p += FRAME << (s - 1);
            let at = start.next_multiple_of(align);
            if at + pages * FRAME <= p {
                return Some((start, at));
            }
        }
        None
    }

    fn longest_top(&self) -> usize {
        let step = FRAME << TOP;
        let (mut p, mut run, mut most) = (self.start.next_multiple_of(step), 0, 0);
        while p < self.fresh {
            run = if self.state(p) == TOP as u8 + 1 { run + step } else { 0 };
            most = most.max(run);
            p += step;
        }
        most
    }
}

impl Heap {
    fn join(&mut self, start: usize, end: usize) -> usize {
        let pages = (end - start) / FRAME;
        let head = pages.div_ceil(FRAME);
        if self.count == REGIONS || pages <= head {
            return 0;
        }
        let first = start + head * FRAME;
        let place = self.regions[..self.count].partition_point(|q| q.start < first);
        self.regions.copy_within(place..self.count, place + 1);
        self.regions[place] = Region { start: first, fresh: first, end, state: start as *mut u8, ..NOWHERE };
        self.count += 1;
        self.start = if self.size == 0 { first } else { self.start.min(first) };
        self.end = self.end.max(end);
        self.size += end - first;
        end - first
    }

    fn region(&mut self, addr: usize) -> Option<&mut Region> {
        if !self.regions[self.last].holds(addr) {
            self.last = self.regions[..self.count].iter().position(|r| r.holds(addr))?;
        }
        Some(&mut self.regions[self.last])
    }

    fn pages(&mut self, pages: usize, align: usize) -> *mut u8 {
        let order = (pages.next_power_of_two().trailing_zeros() as usize).max((align / FRAME).max(1).trailing_zeros() as usize);
        if order <= TOP {
            for r in &mut self.regions[..self.count] {
                if let Some(at) = r.take(pages, order) {
                    return at as *mut u8;
                }
            }
        }
        for top in [true, false] {
            if pages == 1 || (top && order <= TOP) {
                continue;
            }
            for r in &mut self.regions[..self.count] {
                if let Some(at) = r.large(pages, align.max(FRAME), top) {
                    return at as *mut u8;
                }
            }
        }
        null_mut()
    }

    fn free_pages(&mut self, addr: usize, pages: usize) {
        let Some(r) = self.region(addr) else {
            report(addr as u64, 0, 0);
            return;
        };
        if r.state(addr) != 0 {
            let n = DOUBLED.fetch_add(1, Ordering::Relaxed);
            if n < 8 {
                latch(Smash { frame: addr as u64, mark: 0, site: FREE_SITE.load(Ordering::Relaxed), freed: FREED.load(Ordering::Relaxed), double: true });
            }
            return;
        }
        r.free_run(addr, pages);
    }

    /// The frame list's pages and the empty slabs back among the rest, so that they can be
    /// joined up. A class keeps one empty slab at most.
    fn drain(&mut self) -> bool {
        let mut any = false;
        for class in 0..CLASSES {
            let mut cur = self.slabs[class];
            while !cur.is_null() && unsafe { (*cur).used } > 0 {
                cur = unsafe { (*cur).next };
            }
            if !cur.is_null() {
                unsafe { (*cur).magic = 0 };
                self.unlist(cur, class);
                self.free_pages(cur as usize, 1 << SLAB_ORDER);
                any = true;
            }
        }
        loop {
            let p = self.frames.pop_frame((self.start, self.end));
            if p.is_null() {
                return any;
            }
            self.free_pages(p as usize, 1);
            any = true;
        }
    }

    fn pages_or_drain(&mut self, pages: usize, align: usize) -> *mut u8 {
        let p = self.pages(pages, align);
        if p.is_null() && self.drain() { self.pages(pages, align) } else { p }
    }

    fn small(&mut self, class: usize) -> *mut u8 {
        let mut slab = self.slabs[class];
        if slab.is_null() {
            slab = self.pages_or_drain(1 << SLAB_ORDER, SLAB) as *mut Slab;
            if slab.is_null() {
                return null_mut();
            }
            unsafe { slab.write(Slab { next: null_mut(), prev: null_mut(), free: null_mut(), magic: SLAB_MAGIC, class: class as u16, used: 0, fresh: 0 }) };
            self.slabs[class] = slab;
        }
        let s = unsafe { &mut *slab };
        let p = if s.free.is_null() {
            let at = slab as usize + first(class) + s.fresh as usize * SIZES[class] as usize;
            s.fresh += 1;
            at as *mut u8
        } else {
            let p = s.free;
            s.free = unsafe { (*p).next };
            p as *mut u8
        };
        s.used += 1;
        if s.used as usize == room(class) {
            self.unlist(slab, class);
        }
        p
    }

    fn unlist(&mut self, slab: *mut Slab, class: usize) {
        let (next, prev) = unsafe { ((*slab).next, (*slab).prev) };
        if !next.is_null() {
            unsafe { (*next).prev = prev };
        }
        if prev.is_null() {
            self.slabs[class] = next;
        } else {
            unsafe { (*prev).next = next };
        }
        unsafe { ((*slab).next, (*slab).prev) = (null_mut(), null_mut()) };
    }

    fn free_small(&mut self, addr: usize, class: usize) {
        let slab = (addr & !(SLAB - 1)) as *mut Slab;
        let s = unsafe { &mut *slab };
        if s.magic != SLAB_MAGIC || s.class as usize != class || s.used == 0 {
            report(addr as u64, s.magic as u64, FREE_SITE.load(Ordering::Relaxed));
            return;
        }
        let spare = addr as *mut Spare;
        unsafe { spare.write(Spare { next: s.free }) };
        s.free = spare;
        s.used -= 1;
        if s.used as usize + 1 == room(class) {
            let next = self.slabs[class];
            s.next = next;
            if !next.is_null() {
                unsafe { (*next).prev = slab };
            }
            self.slabs[class] = slab;
        } else if s.used == 0 && !(s.next.is_null() && s.prev.is_null()) {
            // Empty, and not the only one with room: its pages go back.
            s.magic = 0;
            self.unlist(slab, class);
            self.free_pages(slab as usize, 1 << SLAB_ORDER);
        }
    }

    fn alloc(&mut self, layout: Layout) -> *mut u8 {
        let kind = kind_of(layout);
        let p = match kind {
            Kind::Small(class) => self.small(class),
            Kind::Pages(1) if layout.align() <= FRAME => {
                let p = self.frames.pop_frame((self.start, self.end));
                if p.is_null() { self.pages(1, FRAME) } else { p }
            }
            Kind::Pages(n) => self.pages_or_drain(n, layout.align()),
        };
        if !p.is_null() {
            self.used += kind.bytes();
        }
        p
    }

    fn give(&mut self, addr: usize, kind: Kind) {
        self.used -= kind.bytes();
        match kind {
            Kind::Small(class) => self.free_small(addr, class),
            Kind::Pages(1) if self.frames.len < FRAMES_KEPT => {
                self.frames.push_frame((self.start, self.end), addr);
            }
            Kind::Pages(n) => self.free_pages(addr, n),
        }
    }
}

unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = self.0.lock().alloc(layout);
        if p.is_null() && relieve() { self.0.lock().alloc(layout) } else { p }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // A null free is a caller that lost something, not memory.
        if !ptr.is_null() {
            free_site(site::DEALLOC);
            self.0.lock().give(ptr as usize, kind_of(layout))
        }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let Ok(new_layout) = Layout::from_size_align(new_size, layout.align()) else { return null_mut() };
        if kind_of(new_layout) == kind_of(layout) {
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

#[cfg(test)]
#[path = "../tools/heap-host/src/tests.rs"]
mod tests;
