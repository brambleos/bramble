use alloc::alloc::{alloc, alloc_zeroed, dealloc};
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::rc::{Rc, Weak};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::{BorrowMutError, Cell, Ref, RefCell, RefMut};
use core::alloc::Layout;
use core::fmt::Write;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::app::{App, EXECUTE, Interp, Reloc, WRITE};
use crate::cpu;
use crate::exception::{self, KIND_IRQ_EL0, KIND_SYNC_EL0, Regs};
use crate::{cache, mmu};

mod areas;
mod pagecache;
pub mod pagein;
mod pageout;
mod pages;

use areas::{Area, Areas};
use pagecache::FILES;
pub use pagecache::{cache_bytes, cache_fits, forget_files, relieve, trim_files};
pub use pageout::{reclaim, release_frame, swap_cached, swap_off};
pub fn scan_budget(us: u64) {
    pageout::scan_budget(us)
}
pub use pages::{Pages, take_touched, touched_any};

pub const PAGE: u64 = 4096;
pub const IMAGE_AT: u64 = mmu::USER_BASE + 0x1_0000;
pub const LIMIT_CAP: u64 = 4 << 30;
pub const MIN_LIMIT: u64 = 1 << 20;
const OVERCOMMIT: u64 = 8;
pub const STACK_TOP: u64 = mmu::USER_BASE + mmu::USER_SIZE;
pub const OBJECT_MAX: u64 = 1 << 36;
/// The top two pages of the window are the kernel's: the vDSO code page and the
/// data page it reads (plan 3.3). Search for free space stops below them,
/// because a high `mmap` that lands on the time page is a bug that shows up as
/// the clock silently going back through the system call - the mapping is
/// overwritten, the program reads zeroes, and the image answers -ENOSYS.
const USER_END: u64 = mmu::USER_BASE + mmu::USER_SPAN - 2 * PAGE;
const _: () = assert!(crate::vdso::BASE >= USER_END, "the vDSO sits at the top of the window, which is reserved for it");
const GUARD: u64 = 64 << 10;
static CURRENT: [AtomicU64; crate::smp::MAX_CORES] = [const { AtomicU64::new(0) }; crate::smp::MAX_CORES];
static STEPPING: [AtomicBool; crate::smp::MAX_CORES] = [const { AtomicBool::new(false) }; crate::smp::MAX_CORES];
const SPSR_SS: u64 = 1 << 21;
const ENTRIES: usize = 512;
const BLOCK: u64 = 2 << 20;
const GIB: u64 = 1 << 30;
const NZCV: u64 = 0xF << 28;
const EC_WFX: u64 = 0x01;
const SP_ALIGN: u64 = 16;
const AT_PHDR: u64 = 3;
const AT_PHENT: u64 = 4;
const AT_PHNUM: u64 = 5;
const AT_PAGESZ: u64 = 6;
const AT_BASE: u64 = 7;
const AT_FLAGS: u64 = 8;
const AT_ENTRY: u64 = 9;
const AT_UID: u64 = 11;
const AT_EUID: u64 = 12;
const AT_GID: u64 = 13;
const AT_EGID: u64 = 14;
const AT_HWCAP: u64 = 16;
const AT_CLKTCK: u64 = 17;
const AT_SECURE: u64 = 23;
const AT_RANDOM: u64 = 25;
const AT_HWCAP2: u64 = 26;
const AT_EXECFN: u64 = 31;
const AT_PLATFORM: u64 = 15;
const AT_NULL: u64 = 0;
const PHENT: u64 = 56;
const PROT_READ: u64 = 1;
const PROT_WRITE: u64 = 2;
const PROT_EXEC: u64 = 4;
const PROT_ALL: u64 = 7;
const MAP_SHARED: u64 = 1;
const MAP_SHARED_VALIDATE: u64 = 3;
const MAP_PRIVATE: u64 = 2;
const MAP_TYPE: u64 = 0xf;
const MAP_FIXED: u64 = 0x10;
const MAP_FIXED_NOREPLACE: u64 = 0x100000;
const MAP_ANONYMOUS: u64 = 0x20;
const MAP_NORESERVE: u64 = 0x4000;
const MREMAP_MAYMOVE: u64 = 1;
const MREMAP_FIXED: u64 = 2;
const EC_SVC64: u64 = 0x15;

/// The child of a fork or clone sees 0 from the call, in the result
/// register: x0 on arm64, RAX (x[8]) on x86-64, the same split as
/// `group::store_result`. (Writing x[0] on x86 gave the child its RDI
/// zeroed and RAX still holding the call number, so it ran as the parent.)
fn child_returns_zero(regs: &mut crate::exception::Regs) {
    #[cfg(feature = "wyse")]
    {
        regs.x[8] = 0;
    }
    #[cfg(not(feature = "wyse"))]
    {
        regs.x[0] = 0;
    }
}
const EC_INSTRUCTION_ABORT: u64 = 0x20;
const EC_DATA_ABORT: u64 = 0x24;
const ISS_WRITE: u64 = 1 << 6;
const ISS_CM: u64 = 1 << 8;
const FSC: u64 = 0x3f;
const FSC_TRANSLATION: u64 = 0x04;
const FSC_PERMISSION_END: u64 = 0x0f;
pub const SHARED_KEY: u64 = 1 << 63;
const OWNERSHIP: u64 = mmu::SW_OWNED | mmu::SW_SHARED;
const BATCH: usize = 512;
const DIRTY: u64 = 1;
const SWAPPED: u64 = 2;
const SOFT: u64 = OWNERSHIP | mmu::SW_COW;
const WRITEBACK_PAGES: u64 = 256;
const EXPIRE_US: u64 = 5_000_000;
const KEY_SHIFT: u32 = 36;
const HEAVY_US: u64 = 20_000;
const DECAY: u64 = 4;
static KEYS: AtomicU64 = AtomicU64::new(0);

const FRAME: Layout = match Layout::from_size_align(PAGE as usize, PAGE as usize) {
    Ok(l) => l,
    Err(_) => panic!("page layout"),
};

pub enum MapError {
    Access,
    Invalid,
    NoMemory,
    Exists,
    Fault,
}

pub enum Trap {
    Irq,
    Svc,
    Fault(u64),
}

enum Fault {
    Done,
    Denied,
    NoMemory,
    OverLimit,
    Wait((u64, u64)),
}

fn new_frame() -> Option<u64> {
    let p = unsafe { alloc_zeroed(FRAME) };
    (!p.is_null()).then_some(p as u64)
}

fn raw_frame() -> Option<u64> {
    let p = unsafe { alloc(FRAME) };
    (!p.is_null()).then_some(p as u64)
}

fn free_frame(addr: u64) {
    crate::heap::free_site(crate::heap::site::FRAME_FREE);
    unsafe { dealloc(addr as *mut u8, FRAME) }
}

fn free_frames(frames: &mut [u64]) {
    crate::heap::free_site(crate::heap::site::FRAME_ARRAY);
    crate::heap::free_all(frames, FRAME);
}

/// The bytes of a frame this code holds a claim on: one that came out of
/// [`new_frame`], [`raw_frame`] or the swap machinery in this same expression.
/// Anything else goes through [`live_page`], which can say no.
fn page_bytes(frame: u64) -> &'static mut [u8] {
    unsafe { core::slice::from_raw_parts_mut(frame as *mut u8, PAGE as usize) }
}

/// A frame's bytes, or nothing when the number names no frame. Frames reach here
/// from page table entries and page cache slots, and either can name nothing: a
/// slot that went out to swap holds a swap index in the words a frame lives in,
/// index 0 is a real index, and the address it masks to is 0. Every copy that
/// went through such a number took a supervisor page fault at address 0 on
/// whichever core drew it, which on core 0 is the desktop going black. The fault
/// itself named nothing: a raw copy through a number has no line in it to say
/// where the number came from. A caller that gets None fails the way it already
/// knows how - EFAULT, a zero fill, a writeback that retries - so the number is
/// checked here, once, where every copy in the machine goes through. The check is one test against a value the
/// caller just loaded, and it is not on any path that runs more than a page at a
/// time, which is a page copy that costs hundreds of cycles anyway.
fn live_page(frame: u64) -> Option<&'static mut [u8]> {
    (frame != 0).then(|| page_bytes(frame))
}

pub struct Contiguous {
    at: u64,
    layout: Layout,
}

impl Contiguous {
    pub fn new(len: u64) -> Option<Self> {
        let layout = Layout::from_size_align(len.max(PAGE).next_multiple_of(PAGE) as usize, PAGE as usize).ok()?;
        let p = unsafe { alloc_zeroed(layout) };
        (!p.is_null()).then_some(Self { at: p as u64, layout })
    }

    pub fn base(&self) -> u64 {
        self.at
    }

    pub fn len(&self) -> u64 {
        self.layout.size() as u64
    }
}

impl Drop for Contiguous {
    fn drop(&mut self) {
        unsafe { dealloc(self.at as *mut u8, self.layout) }
    }
}

pub struct Object {
    pages: Arc<Pages>,
    seals: Cell<u32>,
    file: Cell<Option<usize>>,
    writers: Cell<u32>,
    device: Option<Box<dyn core::any::Any>>,
    pinned: Cell<bool>,
    hand: Cell<usize>,
    key: Cell<u64>,
}

const AROUND: u64 = 16;
const RUN: u64 = 64;

enum Fetch {
    Done,
    Wait,
    No,
}
const PENDING_MOST: u64 = 1024;
/// The system call adapter's staging window: two pages for each thread that
/// has made a call which needs them. Empty on a machine without the adapter.
const SCRATCH_SLOTS: usize = 1024;
const SCRATCH_SLOT_BYTES: u64 = 2 * PAGE;
const GAP: u64 = 8;

fn frame_of(slot: u64) -> u64 {
    // A slot that is swapped out holds a swap index in the same words the frame
    // lives in, and index 0 is a perfectly ordinary index - so masking it would
    // hand back address 0 and the next copy would read the kernel's own null. A
    // swapped slot has no frame, and the honest answer for "no frame" is 0, which
    // every caller already fails on. Without this the only thing between a missed
    // SWAPPED test and a fault on core 0 is the discipline of whoever wrote the
    // caller, and one of them had not.
    if slot & SWAPPED == 0 { slot & !(PAGE - 1) } else { 0 }
}

fn load_page(id: usize, offset: u64, page: &mut [u8]) -> bool {
    let began = crate::timer::now();
    let got = crate::vfs::with(|fs| fs.read_raw(id, offset, page));
    if got.is_none() {
        pagein::retry_soon();
    }
    let ok = got.is_some_and(|r| r.is_ok());
    crate::shell::speed::paged_in(crate::timer::now() - began);
    ok
}

pub fn caching() -> bool {
    !FILES.lock().map.is_empty()
}

pub fn only_cached(id: usize) -> bool {
    let files = FILES.lock();
    match files.map.get(&id).and_then(Weak::upgrade) {
        None => true,
        Some(o) => Rc::strong_count(&o) == 2 && files.kept.contains_key(&id),
    }
}

pub fn cached(id: usize) -> Option<Rc<Object>> {
    FILES.lock().map.get(&id).and_then(Weak::upgrade)
}

pub fn file_object(id: usize, size: u64) -> Option<Rc<Object>> {
    let keep = crate::vfs::cacheable(id);
    let mut files = FILES.lock();
    if let Some(o) = files.map.get(&id).and_then(Weak::upgrade) {
        let alone = Rc::strong_count(&o) == 2 && files.kept.contains_key(&id);
        let same = o.fits(size);
        if !alone || same || !o.settle_clean() {
            if !same {
                o.pages.lock().mirror = false;
            }
            files.touch(id, keep.then_some(&o));
            return Some(o);
        }
        let stale = files.kept.remove(&id);
        files.map.remove(&id);
        drop(files);
        drop(stale);
        pagecache::discard(o);
        files = FILES.lock();
    }
    files.map.retain(|_, w| w.strong_count() > 0);
    let o = Rc::new(Object::blank(size, Some(id)));
    o.pages.lock().mirror = keep;
    files.map.insert(id, Rc::downgrade(&o));
    files.touch(id, keep.then_some(&o));
    drop(files);
    crate::vfs::hold(id);
    Some(o)
}

pub fn prune_files(exists: impl Fn(usize) -> bool) {
    let ids: Vec<(usize, bool)> = FILES.lock().map.iter().map(|(id, w)| (*id, w.strong_count() == 0)).collect();
    if ids.is_empty() {
        return;
    }
    let dead: Vec<usize> = ids.into_iter().filter(|&(id, empty)| empty || !exists(id)).map(|(id, _)| id).collect();
    let gone: Vec<Rc<Object>> = {
        let mut files = FILES.lock();
        let mut gone = Vec::new();
        for id in dead {
            if let Some(k) = files.kept.remove(&id) {
                gone.push(k.object);
            }
            if let Some(o) = files.map.remove(&id).and_then(|w| w.upgrade()) {
                gone.push(o);
            }
        }
        gone
    };
    for o in &gone {
        o.retire();
        if let Some(id) = o.file.take() {
            crate::vfs::release(id);
        }
    }
}

pub fn file_pages(id: usize) -> Option<Arc<Pages>> {
    let o = {
        let mut files = FILES.lock();
        let o = files.map.get(&id).and_then(Weak::upgrade)?;
        files.touch(id, None);
        o
    };
    Some(o.pages())
}

pub const JOB_PAGES: usize = 16;

pub fn flush_file(id: usize, store: Store) -> bool {
    cached(id).is_none_or(|o| {
        let mut budget = usize::MAX;
        o.clean() || o.write_out(0, u64::MAX, false, &mut budget, 0, store)
    })
}

pub fn flush_file_some(id: usize, pages: usize, store: Store) -> Option<bool> {
    let Some(o) = cached(id) else { return Some(true) };
    if o.clean() {
        return Some(true);
    }
    if o.writers() > 0 {
        let mut budget = usize::MAX;
        return o.write_out(0, u64::MAX, false, &mut budget, 0, store).then_some(true);
    }
    let mut budget = pages;
    o.write_out(0, u64::MAX, false, &mut budget, JOB_PAGES, store).then(|| o.clean())
}

pub type Store<'a> = &'a mut dyn FnMut(usize, u64, &[u8]) -> bool;
pub type Map<'a> = &'a mut dyn FnMut(u64, usize) -> Option<crate::fs::Map>;
pub type Check<'a> = &'a mut dyn FnMut(u64, &[u8]) -> bool;
pub type Load<'a> = &'a mut dyn FnMut(u64, &mut [u8]) -> Result<usize, crate::vfs::Error>;

fn mapped_files() -> Vec<Rc<Object>> {
    FILES.lock().map.values().filter_map(Weak::upgrade).collect()
}

pub fn unmirror_files(pick: impl Fn(usize) -> bool) {
    for o in mapped_files().iter().filter(|o| o.file().is_some_and(&pick)) {
        o.pages.lock().mirror = false;
    }
}

pub fn flush_files(pick: impl Fn(usize) -> bool, store: Store) -> bool {
    let mut ok = true;
    for o in mapped_files().iter().filter(|o| o.file().is_some_and(&pick)) {
        let mut budget = usize::MAX;
        ok &= o.write_out(0, u64::MAX, false, &mut budget, 0, store);
    }
    ok
}

pub fn flush_due(budget: usize, charge: usize, pick: impl Fn(usize) -> bool, store: Store) -> bool {
    let now = crate::timer::now();
    let expire = crate::timer::us_to_ticks(EXPIRE_US);
    let mut left = budget;
    for o in mapped_files() {
        let since = o.dirty_since();
        if since == 0 || now.saturating_sub(since) < expire || !o.file().is_some_and(&pick) {
            continue;
        }
        let scan = o.pages.lock().scan;
        o.write_out(scan * PAGE, u64::MAX, true, &mut left, charge, store);
        if left == 0 {
            return true;
        }
    }
    false
}

fn page_sum(page: &[u8]) -> u64 {
    let mut h = 0x243F_6A88_85A3_08D3u64;
    for w in page.as_chunks::<8>().0 {
        h = (h.rotate_left(23) ^ u64::from_le_bytes(*w)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    h | 1
}

impl Object {
    fn blank(size: u64, file: Option<usize>) -> Object {
        Object {
            pages: Pages::new(size, Vec::new()),
            seals: Cell::new(0),
            file: Cell::new(file),
            writers: Cell::new(0),
            device: None,
            pinned: Cell::new(false),
            hand: Cell::new(0),
            key: Cell::new(0),
        }
    }

    pub fn futex_key(&self, at: u64) -> u64 {
        if self.key.get() == 0 {
            self.key.set(KEYS.fetch_add(1, Ordering::Relaxed) % ((1 << (63 - KEY_SHIFT)) - 1) + 1);
        }
        SHARED_KEY | (self.key.get() << KEY_SHIFT) | (at & ((1 << KEY_SHIFT) - 1))
    }

    /// The object's stamp, so a reader that caches a mapping can tell when the
    /// id it holds was handed to a different object after a restart.
    pub fn key(&self) -> u64 {
        if self.key.get() == 0 {
            self.key.set(KEYS.fetch_add(1, Ordering::Relaxed) % ((1 << (63 - KEY_SHIFT)) - 1) + 1);
        }
        self.key.get()
    }


    pub fn new(size: u64) -> Rc<Object> {
        let o = Rc::new(Object::blank(size, None));
        pageout::track_object(&o);
        o
    }

    pub fn pin(&self, on: bool) {
        self.pinned.set(on);
    }

    pub fn device(pages: Vec<u64>, size: u64, keep: Box<dyn core::any::Any>) -> Rc<Object> {
        let mut o = Object::blank(size, None);
        o.pages = Pages::new(size, pages);
        o.device = Some(keep);
        Rc::new(o)
    }

    pub fn is_device(&self) -> bool {
        self.device.is_some()
    }

    pub fn contiguous(size: u64) -> Option<Rc<Object>> {
        let c = Contiguous::new(size)?;
        let pages = (0..c.len() / PAGE).map(|i| c.base() + i * PAGE).collect();
        let mut o = Object::blank(size, None);
        o.pages = Pages::new(size, pages);
        o.device = Some(Box::new(c));
        Some(Rc::new(o))
    }

    pub fn base(&self) -> Option<u64> {
        self.device.as_ref()?.downcast_ref::<Contiguous>().map(Contiguous::base)
    }

    pub fn pages(&self) -> Arc<Pages> {
        self.pages.clone()
    }

    pub fn size(&self) -> u64 {
        self.pages.lock().size
    }

    pub fn seals(&self) -> u32 {
        self.seals.get()
    }

    pub fn set_seals(&self, seals: u32) {
        self.seals.set(seals);
    }

    pub fn file(&self) -> Option<usize> {
        self.file.get()
    }

    pub fn writers(&self) -> u32 {
        self.writers.get()
    }

    fn retire(&self) {
        let mut st = self.pages.lock();
        st.retired = true;
        st.window = 0;
    }

    pub fn fits(&self, len: u64) -> bool {
        let st = self.pages.lock();
        st.size == len || (st.grown && st.size > len)
    }

    pub fn grant_window(&self, pages: u64) {
        let mut st = self.pages.lock();
        let ready = st.writeback && !st.retired && st.mirror && st.id != 0;
        st.window = if ready { (st.size.div_ceil(PAGE) + pages).min(OBJECT_MAX / PAGE) * PAGE } else { 0 };
    }

    fn dirty_since(&self) -> u64 {
        self.pages.lock().dirtied
    }

    pub fn resize(&self, size: u64) {
        if self.device.is_some() {
            return;
        }
        let partial = {
            let mut guard = self.pages.lock();
            let st = &mut *guard;
            let old = core::mem::replace(&mut st.size, size);
            st.window = 0;
            st.grown = false;
            st.gap = false;
            if size >= old {
                return;
            }
            st.forget_sums(size, old);
            st.stamp += 1;
            let end = old.min(st.slots.len() as u64 * PAGE);
            let mut partial = None;
            let mut at = size;
            while at < end {
                let (i, off) = ((at / PAGE) as usize, (at % PAGE) as usize);
                let n = (PAGE as usize - off).min((end - at) as usize);
                let slot = st.slots[i];
                if slot & SWAPPED != 0 && off == 0 {
                    st.slots[i] = 0;
                    crate::swap::free(slot >> 12);
                } else if slot & SWAPPED != 0 {
                    partial = Some((i, off, n));
                } else if slot != 0 {
                    if let Some(p) = live_page(frame_of(slot)) {
                        p[off..off + n].fill(0);
                    }
                    if off == 0 {
                        st.slots[i] &= !DIRTY;
                    }
                }
                at += n as u64;
            }
            partial
        };
        if let Some((i, off, n)) = partial
            && let Some(f) = self.frame(i as u64)
            && let Some(p) = live_page(f)
        {
            p[off..off + n].fill(0);
        }
    }

    fn frame(&self, index: u64) -> Option<u64> {
        self.frame_for(index, None)
    }

    fn frame_for(&self, index: u64, current: Option<&mut Mm>) -> Option<u64> {
        let i = usize::try_from(index).ok()?;
        let had = {
            let st = self.pages.lock();
            if index >= st.size.div_ceil(PAGE) {
                return None;
            }
            st.slot(index)
        };
        if had != 0 && had & SWAPPED == 0 {
            return Some(frame_of(had));
        }
        let f = pageout::frame(current)?;
        if had & SWAPPED != 0 {
            let ok = match pagein::fetch_swap(had >> 12, 1, had >> 12) {
                pagein::Got::Data(d) => {
                    d.page(had >> 12, page_bytes(f));
                    true
                }
                pagein::Got::Wait => false,
                pagein::Got::No => crate::swap::read(had >> 12, f),
            };
            if !ok {
                free_frame(f);
                return None;
            }
            let mut st = self.pages.lock();
            if st.slot(index) != had {
                let now = st.slot(index);
                drop(st);
                free_frame(f);
                return (now != 0 && now & SWAPPED == 0).then(|| frame_of(now));
            }
            st.slots[i] = f;
            st.resident += 1;
            drop(st);
            crate::swap::free(had >> 12);
            return Some(f);
        }
        if let Some(id) = self.file.get()
            && !self.load_around(id, index, f)
        {
            free_frame(f);
            return None;
        }
        let mut st = self.pages.lock();
        if !st.grow(i + 1) {
            drop(st);
            free_frame(f);
            return None;
        }
        if st.slots[i] != 0 {
            let s = st.slots[i];
            drop(st);
            free_frame(f);
            // Another thread won the race, and what it wrote may be a swapped slot
            // rather than a frame: say there is no frame here and let the caller
            // fetch it again, as the same race one branch above already does.
            return (s & SWAPPED == 0).then(|| frame_of(s)).filter(|&f| f != 0);
        }
        st.slots[i] = f;
        st.resident += 1;
        Some(f)
    }

    fn load_around(&self, id: usize, index: u64, f: u64) -> bool {
        let missing = |j: u64| self.pages.lock().slot(j) == 0;
        let (first, last) = (index & !(AROUND - 1), (index | (AROUND - 1)).min(self.size().div_ceil(PAGE) - 1));
        let (mut a, mut b) = (index, index);
        if crate::swap::free_memory() > crate::swap::marks().1 {
            while a > first && missing(a - 1) {
                a -= 1;
            }
            while b < last && missing(b + 1) {
                b += 1;
            }
        }
        let began = crate::timer::now();
        match pagein::fetch(id, index, a, b) {
            pagein::Got::Wait => {
                pagein::spent(crate::timer::now() - began);
                return false;
            }
            pagein::Got::Data(d) => {
                let check: Check = &mut |j, page| crate::vfs::with(|v| v.verify(id, j * PAGE, page)).unwrap_or(false);
                d.page(index, page_bytes(f));
                if check(index, page_bytes(f)) {
                    self.install(&d, Some(index), check);
                    crate::shell::speed::paged_in(crate::timer::now() - began);
                    return true;
                }
                pagein::fell_back("a queued read did not match its checksum");
            }
            pagein::Got::No => {}
        }
        let n = (b - a + 1) as usize;
        let mut buf = Vec::new();
        if n == 1 || buf.try_reserve_exact(n * PAGE as usize).is_err() {
            return load_page(id, index * PAGE, page_bytes(f));
        }
        buf.resize(n * PAGE as usize, 0);
        if !load_page(id, a * PAGE, &mut buf) {
            return false;
        }
        let at = |j: u64| &buf[((j - a) * PAGE) as usize..((j - a + 1) * PAGE) as usize];
        page_bytes(f).copy_from_slice(at(index));
        let mut st = self.pages.lock();
        if !st.grow(b as usize + 1) {
            return true;
        }
        for j in (a..=b).filter(|&j| j != index) {
            if st.slots[j as usize] != 0 {
                continue;
            }
            let Some(g) = new_frame() else { break };
            page_bytes(g).copy_from_slice(at(j));
            st.slots[j as usize] = g;
            st.resident += 1;
        }
        true
    }

    fn empty(&self) -> bool {
        let Some(mut guard) = self.pages.try_lock() else { return false };
        let st = &mut *guard;
        let mut freed = 0;
        for slot in st.slots.iter_mut().filter(|s| **s != 0 && **s & (SWAPPED | DIRTY) == 0) {
            free_frame(frame_of(*slot));
            *slot = 0;
            freed += 1;
        }
        if st.slots.iter().all(|&s| s == 0) {
            st.slots = Vec::new();
        }
        st.resident = st.resident.saturating_sub(freed);
        freed > 0
    }

    fn mark(&self, index: u64) {
        let file = self.file.get().is_some();
        let mut guard = self.pages.lock();
        let st = &mut *guard;
        if let Some(slot) = st.slots.get_mut(index as usize).filter(|s| **s != 0 && **s & SWAPPED == 0) {
            *slot |= DIRTY;
            st.stamp += 1;
            if st.dirtied == 0 && file {
                st.dirtied = crate::timer::now().max(1);
            }
        }
    }

    pub fn read(&self, offset: u64, out: &mut [u8]) -> usize {
        let size = self.size();
        if offset >= size {
            return 0;
        }
        let n = (out.len() as u64).min(size - offset) as usize;
        let mut done = 0;
        while done < n {
            let at = offset + done as u64;
            let (i, off) = ((at / PAGE) as usize, (at % PAGE) as usize);
            let k = (PAGE as usize - off).min(n - done);
            let slot = self.pages.lock().slot(i as u64);
            let slot = if slot & SWAPPED != 0 { self.frame(i as u64).unwrap_or(0) } else { slot };
            match live_page(frame_of(slot)) {
                Some(p) => out[done..done + k].copy_from_slice(&p[off..off + k]),
                None => out[done..done + k].fill(0),
            }
            done += k;
        }
        n
    }

    pub fn read_through(&self, offset: u64, out: &mut [u8], load: Load, map: Map, check: Check) -> Option<Result<usize, crate::vfs::Error>> {
        let size = self.size();
        if offset >= size {
            return Some(Ok(0));
        }
        let n = (out.len() as u64).min(size - offset) as usize;
        let (first, last) = (offset / PAGE, (offset + n as u64 - 1) / PAGE);
        let slot = |j: u64| self.pages.lock().slot(j);
        let mut waiting = false;
        let mut i = first;
        while i <= last {
            match slot(i) {
                0 => {
                    let mut j = i;
                    while j < last && j + 1 - i < RUN && slot(j + 1) == 0 {
                        j += 1;
                    }
                    match self.fetch(i, j, map, check)? {
                        Fetch::Done => {}
                        Fetch::Wait => {
                            waiting = true;
                            i = j + 1;
                        }
                        Fetch::No if waiting => i = j + 1,
                        Fetch::No => {
                            if let Err(e) = self.fill(i, j, load)? {
                                return Some(Err(e));
                            }
                            i = j + 1;
                        }
                    }
                }
                s if s & SWAPPED != 0 => return None,
                _ => i += 1,
            }
        }
        if waiting {
            return Some(Err(crate::vfs::Error::Busy));
        }
        let st = self.pages.lock();
        let mut done = 0;
        while done < n {
            let at = offset + done as u64;
            let (i, off) = (at / PAGE, (at % PAGE) as usize);
            let k = (PAGE as usize - off).min(n - done);
            if !st.present(i) {
                return None;
            }
            let p = live_page(frame_of(st.slot(i)))?;
            out[done..done + k].copy_from_slice(&p[off..off + k]);
            done += k;
        }
        Some(Ok(n))
    }

    fn fetch(&self, a: u64, b: u64, map: Map, check: Check) -> Option<Fetch> {
        if crate::swap::free_memory() <= crate::swap::marks().1 {
            return None;
        }
        let Some(id) = self.file.get() else { return Some(Fetch::No) };
        Some(match pagein::fetch_mapped(id, a, a, b, map) {
            pagein::Got::Wait => Fetch::Wait,
            pagein::Got::Data(d) => {
                let whole = self.install(&d, None, check);
                if !whole || self.pages.lock().slot(a) == 0 { Fetch::No } else { Fetch::Done }
            }
            pagein::Got::No => Fetch::No,
        })
    }

    fn install(&self, d: &pagein::Data, skip: Option<u64>, check: Check) -> bool {
        let end = self.size().div_ceil(PAGE).min(d.last + 1);
        for j in (d.first..end).filter(|&j| Some(j) != skip) {
            if self.pages.lock().slot(j) != 0 {
                continue;
            }
            let Some(g) = new_frame() else { break };
            d.page(j, page_bytes(g));
            if !check(j, page_bytes(g)) {
                free_frame(g);
                pagein::fell_back("a queued read did not match its checksum");
                return false;
            }
            let mut st = self.pages.lock();
            if st.slot(j) != 0 || j >= st.size.div_ceil(PAGE) || !st.grow(j as usize + 1) {
                drop(st);
                free_frame(g);
                continue;
            }
            st.slots[j as usize] = g;
            st.resident += 1;
        }
        true
    }

    fn fill(&self, a: u64, b: u64, load: Load) -> Option<Result<(), crate::vfs::Error>> {
        if crate::swap::free_memory() <= crate::swap::marks().1 {
            return None;
        }
        let len = ((b - a + 1) * PAGE) as usize;
        let mut buf = Vec::new();
        buf.try_reserve_exact(len).ok()?;
        buf.resize(len, 0);
        let mut got = 0;
        while got < len {
            match load(a * PAGE + got as u64, &mut buf[got..]) {
                Ok(0) => break,
                Ok(k) => got += k,
                Err(e) => return Some(Err(e)),
            }
        }
        let mut st = self.pages.lock();
        if !st.grow(b as usize + 1) {
            return None;
        }
        for j in a..=b {
            if st.slots[j as usize] != 0 {
                continue;
            }
            let g = new_frame()?;
            let at = ((j - a) * PAGE) as usize;
            page_bytes(g).copy_from_slice(&buf[at..at + PAGE as usize]);
            st.slots[j as usize] = g;
            st.resident += 1;
        }
        Some(Ok(()))
    }

    pub fn crowded(&self) -> bool {
        self.pages.lock().pending >= PENDING_MOST
    }

    pub fn swamped(&self) -> bool {
        self.pages.lock().pending >= 2 * PENDING_MOST
    }

    pub fn clean(&self) -> bool {
        self.pages.lock().dirtied == 0
    }

    pub fn settle_clean(&self) -> bool {
        let mut st = self.pages.lock();
        if st.dirtied == 0 {
            st.room = 0;
            st.window = 0;
        }
        st.dirtied == 0
    }

    pub fn quick_writes(&self, on: bool, room: u64) {
        let mut st = self.pages.lock();
        st.writeback = on;
        st.room = if on { room } else { 0 };
        if let Some(id) = self.file.get() {
            st.id = id;
        }
    }

    pub fn buffer(&self, offset: u64, data: &[u8], load: Load) -> Option<Result<(), crate::vfs::Error>> {
        let end = offset.checked_add(data.len() as u64).filter(|&e| e <= OBJECT_MAX && !data.is_empty())?;
        if self.file.get().is_none() || crate::swap::free_memory() <= crate::swap::marks().1 {
            return None;
        }
        let size = self.size();
        let (first, last) = (offset / PAGE, (end - 1) / PAGE);
        let part = |j: u64| j * PAGE < size && (j * PAGE < offset || (j + 1) * PAGE > end);
        let slot = |j: u64| self.pages.lock().slot(j);
        for j in [first, last] {
            if part(j)
                && slot(j) == 0
                && let Err(e) = self.fill(j, j, load)?
            {
                return Some(Err(e));
            }
        }
        let mut guard = self.pages.lock();
        let st = &mut *guard;
        if st.size != size || !st.grow(last as usize + 1) {
            return None;
        }
        let span = &mut st.slots[first as usize..=last as usize];
        if span.iter().any(|&s| s & SWAPPED != 0 || (s != 0 && frame_of(s) == 0)) || [first, last].iter().any(|&j| part(j) && span[(j - first) as usize] == 0) {
            return None;
        }
        let missing = span.iter().filter(|&&s| s == 0).count();
        let mut fresh = Vec::new();
        fresh.try_reserve_exact(missing).ok()?;
        while fresh.len() < missing {
            match raw_frame() {
                Some(f) => fresh.push(f),
                None => {
                    free_frames(&mut fresh);
                    return None;
                }
            }
        }
        let mut fresh = fresh.into_iter();
        let (mut newly, mut added) = (0, 0);
        for (k, s) in span.iter_mut().enumerate() {
            let at = (first + k as u64) * PAGE;
            let (from, to) = (at.max(offset), (at + PAGE).min(end));
            if *s == 0
                && let Some(f) = fresh.next()
            {
                if from != at || to != at + PAGE {
                    page_bytes(f).fill(0);
                }
                *s = f;
                added += 1;
            }
            if *s & DIRTY == 0 {
                *s |= DIRTY;
                newly += 1;
            }
            page_bytes(frame_of(*s))[(from - at) as usize..(to - at) as usize].copy_from_slice(&data[(from - offset) as usize..(to - offset) as usize]);
        }
        st.resident += added;
        st.pending += newly;
        st.stamp += 1;
        st.forget_sums(offset, end);
        st.size = st.size.max(end);
        if st.dirtied == 0 {
            st.dirtied = crate::timer::now().max(1);
        }
        Some(Ok(()))
    }

    pub fn write(&self, offset: u64, data: &[u8]) -> bool {
        let Some(end) = offset.checked_add(data.len() as u64).filter(|&e| e <= OBJECT_MAX) else { return false };
        {
            let mut st = self.pages.lock();
            st.size = st.size.max(end);
            st.stamp += 1;
        }
        let mut done = 0;
        while done < data.len() {
            let at = offset + done as u64;
            let off = (at % PAGE) as usize;
            let k = (PAGE as usize - off).min(data.len() - done);
            let Some(f) = self.frame(at / PAGE) else { return false };
            let Some(p) = live_page(f) else { return false };
            p[off..off + k].copy_from_slice(&data[done..done + k]);
            done += k;
        }
        true
    }

    fn each_page(&self, offset: u64, len: usize, dirty_only: bool, mut f: impl FnMut(&mut [u8], usize)) {
        let st = self.pages.lock();
        let mut done = 0;
        while done < len {
            let at = offset + done as u64;
            let (i, off) = ((at / PAGE) as usize, (at % PAGE) as usize);
            let k = (PAGE as usize - off).min(len - done);
            if let Some(&slot) = st.slots.get(i).filter(|&&s| s != 0 && s & SWAPPED == 0 && (!dirty_only || s & DIRTY != 0))
                && let Some(p) = live_page(frame_of(slot))
            {
                f(&mut p[off..off + k], done);
            }
            done += k;
        }
    }

    pub fn overlay(&self, offset: u64, buf: &mut [u8]) {
        self.each_page(offset, buf.len(), true, |page, at| buf[at..at + page.len()].copy_from_slice(page));
    }

    pub fn wrote(&self, offset: u64, data: &[u8]) {
        let end = offset.saturating_add(data.len() as u64);
        {
            let mut st = self.pages.lock();
            st.size = st.size.max(end);
            st.forget_sums(offset, end);
            st.stamp += 1;
        }
        self.each_page(offset, data.len(), false, |page, at| page.copy_from_slice(&data[at..at + page.len()]));
    }

    pub fn writeback(&self, from: u64, to: u64) -> bool {
        let mut budget = usize::MAX;
        self.write_out(from, to, false, &mut budget, 0, &mut |id, at, data| crate::vfs::with(|fs| fs.store_at(id, at, data)).is_some_and(|r| r.is_ok()))
    }

    fn write_out(&self, from: u64, to: u64, changed: bool, budget: &mut usize, charge: usize, store: Store) -> bool {
        let Some(id) = self.file.get() else { return true };
        let clean = self.writers.get() == 0;
        let end = to.min(self.size());
        let last = end.div_ceil(PAGE);
        let mut ok = true;
        let mut index = from / PAGE;
        while index < last && *budget > 0 {
            let mut buf = Vec::new();
            let before = *budget;
            let (run, stamp) = {
                let mut guard = self.pages.lock();
                let st = &mut *guard;
                let stop = last.min(st.slots.len() as u64);
                let (mut run, mut same) = (Vec::new(), Vec::new());
                {
                    let (pages, sums) = (&st.slots, &st.sums);
                    let wants = |j: u64| {
                        let slot = pages[j as usize];
                        slot & DIRTY != 0
                            && !(changed && sums.get(j as usize).is_some_and(|&h| live_page(frame_of(slot)).is_some_and(|p| h == page_sum(p))))
                    };
                    while index < stop && (run.len() as u64) < WRITEBACK_PAGES {
                        let slot = pages[index as usize];
                        let dirty = slot & DIRTY != 0;
                        let want = wants(index);
                        if !want && !run.is_empty() {
                            let next = (index + 1..stop.min(index + GAP + 1)).find(|&j| wants(j));
                            let bridge = next.filter(|&j| run.len() as u64 + (j - index) < WRITEBACK_PAGES && (index..j).all(|k| pages[k as usize] != 0 && pages[k as usize] & SWAPPED == 0));
                            if bridge.is_none() || (dirty && *budget == 0) {
                                break;
                            }
                            if dirty {
                                *budget -= 1;
                            }
                            run.push(index);
                            index += 1;
                            continue;
                        }
                        if dirty {
                            if *budget == 0 {
                                break;
                            }
                            *budget -= 1;
                            if want { run.push(index) } else { same.push(index) }
                        }
                        index += 1;
                    }
                }
                if index >= stop {
                    index = index.max(last);
                }
                if clean {
                    for &k in &same {
                        st.slots[k as usize] &= !DIRTY;
                    }
                    st.pending = st.pending.saturating_sub(same.len() as u64);
                }
                if !run.is_empty() {
                    if buf.try_reserve_exact(run.len() * PAGE as usize).is_err() {
                        return false;
                    }
                    for &k in &run {
                        let Some(p) = live_page(frame_of(st.slots[k as usize])) else { return false };
                        buf.extend_from_slice(p);
                    }
                }
                (run, st.stamp)
            };
            let Some(&head) = run.first() else { continue };
            *budget = budget.saturating_sub(charge.saturating_sub(before - *budget));
            let len = (((head + run.len() as u64) * PAGE).min(end) - head * PAGE) as usize;
            let wrote = store(id, head * PAGE, &buf[..len]);
            ok &= wrote;
            if !wrote {
                continue;
            }
            let mut guard = self.pages.lock();
            let st = &mut *guard;
            let need = (head + run.len() as u64) as usize;
            let have = st.sums.len();
            if have < need && st.sums.try_reserve(need - have).is_ok() {
                st.sums.resize(need, 0);
            }
            let still = st.stamp == stamp;
            for (i, &k) in run.iter().enumerate() {
                let sum = page_sum(&buf[i * PAGE as usize..(i + 1) * PAGE as usize]);
                if let Some(h) = st.sums.get_mut(k as usize) {
                    *h = sum;
                }
                let s = st.slot(k);
                if clean && s != 0 && s & SWAPPED == 0 && s & DIRTY != 0
                    && (still || live_page(frame_of(s)).is_some_and(|p| page_sum(p) == sum))
                {
                    st.slots[k as usize] &= !DIRTY;
                    st.pending = st.pending.saturating_sub(1);
                }
            }
        }
        let mut st = self.pages.lock();
        if index < last {
            st.scan = index;
        } else {
            st.scan = 0;
            if to == u64::MAX && ok {
                let dirty = st.slots.iter().any(|&s| s & DIRTY != 0);
                st.dirtied = if dirty { crate::timer::now().max(1) } else { 0 };
                st.pending = 0;
            }
        }
        ok
    }

    pub fn flush(&self) -> bool {
        self.file.get().is_none_or(|id| crate::vfs::with(|fs| fs.flush(id)).is_some_and(|r| r.is_ok()))
    }

    fn name(&self) -> String {
        match self.file.get() {
            Some(id) => crate::vfs::with(|fs| fs.path(id)).unwrap_or_default(),
            None => String::from("/dev/zero (deleted)"),
        }
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        self.retire();
        self.writeback(0, u64::MAX);
        if let Some(id) = self.file.take() {
            crate::vfs::release(id);
        }
        let mut pages = {
            let mut st = self.pages.lock();
            st.resident = 0;
            core::mem::take(&mut st.slots)
        };
        if self.device.is_some() {
            return;
        }
        let mut k = 0;
        for i in 0..pages.len() {
            let f = pages[i];
            if f & SWAPPED != 0 {
                crate::swap::free(f >> 12);
            } else if f != 0 {
                pages[k] = frame_of(f);
                k += 1;
            }
        }
        free_frames(&mut pages[..k]);
    }
}

struct Share(Rc<Object>, bool);

impl Share {
    fn new(object: Rc<Object>, writable: bool) -> Self {
        if writable {
            object.writers.set(object.writers.get() + 1);
        }
        Share(object, writable)
    }
}

impl Clone for Share {
    fn clone(&self) -> Self {
        Share::new(self.0.clone(), self.1)
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        if self.1 {
            self.0.writers.set(self.0.writers.get() - 1);
        }
    }
}

struct Block {
    ptr: NonNull<u8>,
    layout: Layout,
}

impl Block {
    fn zeroed(len: u64) -> Result<Self, String> {
        let layout = usize::try_from(len).ok().and_then(|n| Layout::from_size_align(n, PAGE as usize).ok());
        layout
            .and_then(|l| NonNull::new(unsafe { alloc_zeroed(l) }).map(|ptr| Self { ptr, layout: l }))
            .ok_or_else(|| format!("not enough memory ({} KiB needed)", len.div_ceil(1024)))
    }

    fn addr(&self) -> u64 {
        self.ptr.as_ptr() as u64
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        unsafe { dealloc(self.ptr.as_ptr(), self.layout) }
    }
}

struct Image {
    frames: Vec<u64>,
}

impl Image {
    fn zeroed(len: u64) -> Result<Self, String> {
        let short = || format!("not enough memory ({} KiB needed)", len.div_ceil(1024));
        let n = len.div_ceil(PAGE) as usize;
        let mut frames = Vec::new();
        frames.try_reserve_exact(n).map_err(|_| short())?;
        while frames.len() < n {
            let Some(f) = new_frame() else {
                free_frames(&mut frames);
                return Err(short());
            };
            frames.push(f);
        }
        Ok(Self { frames })
    }

    fn copy_of(other: &Image) -> Result<Self, String> {
        let image = Self::zeroed(other.len())?;
        for (&to, &from) in image.frames.iter().zip(&other.frames) {
            page_bytes(to).copy_from_slice(page_bytes(from));
        }
        Ok(image)
    }

    fn len(&self) -> u64 {
        self.frames.len() as u64 * PAGE
    }

    fn frame(&self, at: u64) -> u64 {
        self.frames[(at / PAGE) as usize]
    }

    fn write(&mut self, mut at: u64, mut data: &[u8]) {
        while !data.is_empty() {
            let off = (at % PAGE) as usize;
            let n = (PAGE as usize - off).min(data.len());
            page_bytes(self.frame(at))[off..off + n].copy_from_slice(&data[..n]);
            at += n as u64;
            data = &data[n..];
        }
    }

    fn word(&self, at: u64) -> u64 {
        let mut b = [0u8; 8];
        for (k, v) in b.iter_mut().enumerate() {
            let a = at + k as u64;
            *v = page_bytes(self.frame(a))[(a % PAGE) as usize];
        }
        u64::from_le_bytes(b)
    }

    fn sync_code(&self, at: u64, len: u64) {
        for p in at / PAGE..(at + len).div_ceil(PAGE) {
            cache::clean_invalidate(self.frames[p as usize] as usize, PAGE as usize);
        }
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        free_frames(&mut self.frames);
    }
}

fn table(addr: u64) -> &'static mut [u64; ENTRIES] {
    unsafe { &mut *(addr as *mut [u64; ENTRIES]) }
}

fn index(va: u64) -> Option<(usize, usize, usize)> {
    let offset = va.checked_sub(mmu::USER_BASE).filter(|&o| o < mmu::USER_SPAN)?;
    Some(((offset >> 30) as usize, (offset >> 21) as usize % ENTRIES, (offset >> 12) as usize % ENTRIES))
}

fn entry_for(frame: u64, prot: u64) -> u64 {
    if prot & PROT_ALL == 0 { mmu::user_none(frame) } else { mmu::user_page(frame, prot & PROT_WRITE != 0, prot & PROT_EXEC != 0) }
}

fn entry_like(frame: u64, prot: u64, old: u64) -> u64 {
    let e = entry_for(frame, prot);
    if mmu::is_uncached(old) { mmu::uncached(e) } else { e }
}

fn allows(entry: u64, write: bool, exec: bool) -> bool {
    mmu::page_readable(entry) && (!write || mmu::page_writable(entry)) && (!exec || mmu::page_executable(entry))
}

fn drop_entry(entry: u64) -> u64 {
    // One frame, and no batch to put it in because the caller is out of memory for one.
    // It still went out of a live mapping, so it still waits for the answer: this is the
    // path taken when there was no memory for a batch, and the whole-window flush the
    // caller already paid for is the announcement this release keys on.
    if let Some(f) = unmapped(entry) {
        let mut one = [f, 0];
        crate::heap::free_site(crate::heap::site::TASK_RELEASE);
        mmu::reclaim(&mut one[..1]);
    }
    PAGE
}

fn unmapped(entry: u64) -> Option<u64> {
    if entry & mmu::SW_SWAP != 0 {
        crate::swap::free(pageout::slot_of(entry));
        return None;
    }
    // A present entry naming frame 0 is not a page anybody owns: it came from a
    // mapping installed with no frame behind it. Handing 0 to the allocator would
    // plant a hole at address 0, after which every first-fit allocation returns
    // null while real memory sits unused - a bug that looks like an empty machine.
    // Let the page go rather than poison the heap with it.
    mmu::page_frame(entry)
        .filter(|&f| f != 0)
        .filter(|&f| entry & mmu::SW_OWNED != 0 && (entry & mmu::SW_COW == 0 || pageout::put(f)))
}

fn release(gone: &mut Vec<u64>, span: &mut Option<(u64, u64)>) -> u64 {
    if gone.is_empty() {
        return 0;
    }
    match span.take() {
        Some((lo, hi)) => mmu::flush_tlb_range(lo, hi + PAGE - lo),
        None => mmu::flush_tlb(),
    }
    let n = gone.len();
    let mut k = 0;
    for i in 0..n {
        if let Some(f) = unmapped(gone[i]) {
            gone[k] = f;
            k += 1;
        }
    }
    // The arch decides whether these can go back now: on Intel, another core
    // may hold a translation into them and has to be told first.
    crate::heap::free_site(crate::heap::site::TASK_RELEASE);
    // The flush above was an announcement about this core's own window, which is the
    // directory these entries came out of, so the key the engine reads back is the right
    // one for them. Handing the key down instead is a separate change; see the notes.
    mmu::reclaim(&mut gone[..k]);
    gone.clear();
    n as u64 * PAGE
}

fn publish() {
    mmu::store_barrier();
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FaultPlace {
    Unmapped,
    Denied,
    PastEnd,
}

#[derive(Clone)]
struct Vma {
    va: u64,
    len: u64,
    prot: u64,
    noreserve: bool,
    writable: bool,
    object: Option<Share>,
    offset: u64,
    file: Option<Rc<str>>,
    locked: bool,
}

impl Vma {
    fn end(&self) -> u64 {
        self.va + self.len
    }

    fn private(&self) -> bool {
        self.object.is_some() && self.file.is_some()
    }

    fn data(&self) -> bool {
        (self.object.is_none() || self.private()) && self.prot & PROT_WRITE != 0 && !self.stack()
    }

    fn stack(&self) -> bool {
        self.object.is_none() && self.file.as_deref() == Some("")
    }
}

impl Area for Vma {
    fn va(&self) -> u64 {
        self.va
    }

    fn end(&self) -> u64 {
        Vma::end(self)
    }

    fn charged(&self) -> bool {
        (self.object.is_none() || self.private()) && self.prot & PROT_WRITE != 0 && !self.noreserve
    }

    fn grow(&mut self, by: u64) {
        self.len += by;
    }

    fn cut(&mut self, at: u64) -> Vma {
        let by = at - self.va;
        let back = Vma { va: at, len: self.len - by, offset: self.offset + by, ..self.clone() };
        self.len = by;
        back
    }

    fn joins(&self, next: &Vma) -> bool {
        let same = match (&self.object, &next.object) {
            (None, None) => match (&self.file, &next.file) {
                (None, None) => true,
                (Some(a), Some(b)) => a == b && self.offset + self.len == next.offset,
                _ => false,
            },
            (Some(a), Some(b)) => Rc::ptr_eq(&a.0, &b.0) && self.offset + self.len == next.offset && self.private() == next.private(),
            _ => false,
        };
        same && self.end() == next.va && self.prot == next.prot && self.noreserve == next.noreserve && self.writable == next.writable && self.locked == next.locked
    }
}

struct Space {
    dir: Block,
    tables: Vec<Block>,
    used: u64,
    limit: u64,
}

impl Space {
    fn new(limit: u64) -> Result<Self, String> {
        Ok(Self { dir: Block::zeroed(PAGE)?, tables: Vec::new(), used: 0, limit })
    }

    fn id(&self) -> u64 {
        self.dir.addr()
    }

    fn l3(&self, va: u64) -> Option<&'static mut [u64; ENTRIES]> {
        let (slot, i2, _) = index(va)?;
        let l2 = mmu::next_table(table(self.dir.addr())[slot])?;
        mmu::next_table(table(l2)[i2]).map(table)
    }

    fn entry(&self, va: u64) -> Option<u64> {
        let (_, _, i3) = index(va)?;
        Some(self.l3(va)?[i3])
    }

    fn mapped(&self, va: u64) -> Option<u64> {
        self.entry(va).and_then(mmu::page_frame)
    }

    fn new_table(&mut self) -> Result<u64, String> {
        self.tables.try_reserve(1).map_err(|_| String::from("not enough memory"))?;
        let t = Block::zeroed(PAGE)?;
        let at = t.addr();
        self.tables.push(t);
        Ok(at)
    }

    fn map(&mut self, va: u64, entry: u64) -> Result<(), String> {
        let (_, _, i3) = index(va).ok_or("address outside the app window")?;
        // Refuse a mapping that is present and names no frame. Every install of
        // user page table state goes through here, so this is the door: an entry
        // like that is not a page, it is a promise of a read from address 0, and
        // the fault lands on whichever core copies through it next.
        if mmu::page_frame(entry) == Some(0) {
            return Err(format!("not enough memory ({} KiB needed)", PAGE / 1024));
        }
        self.leaf(va)?[i3] = entry;
        Ok(())
    }

    fn leaf(&mut self, va: u64) -> Result<&'static mut [u64; ENTRIES], String> {
        let (slot, i2, _) = index(va).ok_or("address outside the app window")?;
        let dir = table(self.dir.addr());
        let l2 = match mmu::next_table(dir[slot]) {
            Some(t) => t,
            None => {
                let t = self.new_table()?;
                cpu::dsb_sy();
                dir[slot] = mmu::table_entry(t);
                t
            }
        };
        let l2 = table(l2);
        let l3 = match mmu::next_table(l2[i2]) {
            Some(t) => t,
            None => {
                let t = self.new_table()?;
                cpu::dsb_sy();
                l2[i2] = mmu::table_entry(t);
                t
            }
        };
        Ok(table(l3))
    }

    fn copy_into(&self, to: &mut Space, va: u64, len: u64, frames: &mut Vec<u64>) -> Result<(), String> {
        let end = va.saturating_add(len).min(USER_END);
        let mut at = va.max(mmu::USER_BASE);
        while at < end {
            let Some((slot, i2, first)) = index(at) else { return Ok(()) };
            let Some(l2) = mmu::next_table(table(self.dir.addr())[slot]) else {
                at = (at | (GIB - 1)) + 1;
                continue;
            };
            let stop = ((at | (BLOCK - 1)) + 1).min(end);
            let Some(src) = mmu::next_table(table(l2)[i2]).map(table) else {
                at = stop;
                continue;
            };
            let last = first + ((stop - at) / PAGE) as usize;
            if src[first..last].iter().all(|e| *e & (OWNERSHIP | mmu::SW_SWAP) == 0) {
                at = stop;
                continue;
            }
            let dst = to.leaf(at)?;
            frames.clear();
            frames.extend(src[first..last].iter().filter(|&&e| e & (mmu::SW_SWAP | mmu::SW_OWNED) == mmu::SW_OWNED).filter_map(|&e| mmu::page_frame(e)));
            let t = crate::timer::now();
            pageout::share_all(frames)?;
            FORK_TIME[6].fetch_add(crate::timer::now() - t, Ordering::Relaxed);
            for k in first..last {
                let e = &mut src[k];
                if *e & (OWNERSHIP | mmu::SW_SWAP) == 0 {
                    continue;
                }
                if *e & mmu::SW_SWAP != 0 {
                    crate::swap::dup(pageout::slot_of(*e));
                } else if *e & mmu::SW_OWNED != 0 && mmu::page_frame(*e).is_some() {
                    *e = mmu::read_only(*e) | mmu::SW_COW;
                }
                dst[k] = *e;
                to.used += PAGE;
            }
            at = stop;
        }
        Ok(())
    }

    fn take(&mut self, va: u64) -> u64 {
        let Some((_, _, i3)) = index(va) else { return 0 };
        self.l3(va).map_or(0, |l3| core::mem::take(&mut l3[i3]))
    }

    fn each(&self, va: u64, len: u64, mut f: impl FnMut(u64, &mut u64)) {
        let end = va.saturating_add(len).min(USER_END);
        let mut at = va.max(mmu::USER_BASE);
        while at < end {
            let Some((slot, i2, i3)) = index(at) else { return };
            let Some(l2) = mmu::next_table(table(self.dir.addr())[slot]) else {
                at = (at | (GIB - 1)) + 1;
                continue;
            };
            let Some(l3) = mmu::next_table(table(l2)[i2]) else {
                at = (at | (BLOCK - 1)) + 1;
                continue;
            };
            let e = &mut table(l3)[i3];
            if *e != 0 {
                f(at, e);
            }
            at += PAGE;
        }
    }

    fn unmap(&mut self, va: u64, len: u64) {
        let mut gone = Vec::new();
        let _ = gone.try_reserve_exact(BATCH);
        let mut freed = 0;
        let mut span = None;
        self.each(va, len, |at, e| {
            if *e & (OWNERSHIP | mmu::SW_SWAP) == 0 {
                return;
            }
            if gone.len() == gone.capacity() {
                freed += release(&mut gone, &mut span);
            }
            let entry = core::mem::take(e);
            if gone.capacity() == 0 {
                mmu::flush_tlb_range(at, PAGE);
                gone.clear();
                freed += drop_entry(entry);
            } else {
                span = Some(span.map_or((at, at), |(lo, _)| (lo, at)));
                gone.push(entry);
            }
        });
        freed += release(&mut gone, &mut span);
        self.used -= freed;
    }

    fn mirror(&mut self, from: &Space, va: u64, old: &Image, new: &Image) -> Result<(), String> {
        for at in (0..old.len()).step_by(PAGE as usize) {
            let Some(entry) = from.entry(va + at).filter(|e| mmu::page_frame(*e) == Some(old.frame(at))) else { continue };
            self.map(va + at, mmu::with_frame(entry, new.frame(at)))?;
            if mmu::page_executable(entry) {
                cache::clean_invalidate(new.frame(at) as usize, PAGE as usize);
            }
        }
        Ok(())
    }
}

impl Drop for Space {
    fn drop(&mut self) {
        // Frames go back in batches held on the stack. A growing list needs a
        // bigger contiguous block each time it doubles, and a program killed for
        // lack of memory dies exactly when none is to be had: the list stopped
        // at its last size and every frame after that was freed one at a time,
        // each after a failed search for room, which took tens of seconds for a
        // 2 GiB program while the memory it held stayed out of reach.
        const BATCH_FRAMES: usize = 512;
        let mut frames = [0u64; BATCH_FRAMES];
        let mut n = 0;
        for &d in table(self.dir.addr()).iter().take(mmu::USER_SLOTS) {
            let Some(l2) = mmu::next_table(d) else { continue };
            for &e2 in table(l2).iter() {
                let Some(l3) = mmu::next_table(e2) else { continue };
                for &e in table(l3).iter().filter(|&&e| e & (mmu::SW_OWNED | mmu::SW_SWAP) != 0) {
                    if let Some(f) = unmapped(e) {
                        frames[n] = f;
                        n += 1;
                        if n == BATCH_FRAMES {
                            free_frames(&mut frames);
                            n = 0;
                        }
                    }
                }
            }
        }
        free_frames(&mut frames[..n]);
    }
}

pub struct Start<'a> {
    pub argv: &'a [String],
    pub env: &'a [String],
    pub path: &'a str,
    pub uid: u32,
    pub gid: u32,
    pub secure: bool,
}

struct Mm {
    space: core::mem::ManuallyDrop<Space>,
    vmas: Areas<Vma>,
    /// Staging slot bookkeeping for `adapter_scratch`: an open-addressed
    /// owner map, a 64-per-word slot bitmap, and the word the last
    /// allocate or free touched.
    scratch_map: Vec<(u64, u32)>,
    scratch_bits: [u64; 16],
    scratch_hint: u16,
    _image: Image,
    stack_bottom: u64,
    brk_start: u64,
    brk: u64,
    brk_end: u64,
    mmap_at: u64,
    exe: String,
    system: bool,
    paging: (u64, u64),
    auxv: Vec<u8>,
    images: Vec<(u64, u64, u64, u32, String)>,
    hold: (u64, u64),
    pin: u64,
    cursor: u64,
    swept: u64,
    lock_future: bool,
    /// What RLIMIT_DATA and RLIMIT_AS allow, `u64::MAX` for no limit.
    limits: (u64, u64),
    jit: bool,
    trampoline: u64,
    args: (u64, u64),
}

const GATE_FREE: u32 = 0;
const GATE_MAIN: u32 = 1;
const GATE_CORE: u32 = 2;
const GATE_SPINS: u32 = 4096;
/// CAS attempts `try_enter` makes before it gives up (~3-5 us of pause).
const GATE_TRY: u32 = 64;
/// How long a deferred gate wait asks for before the retry; the session
/// re-runs the slot on its next tick either way.
const GATE_RETRY_US: u64 = 2_000;
const QUICK_DISCARD_MAX: u64 = 16 << 20;

// A1 measurement counters: every one is relaxed and only touched after the
// first CAS has failed, so the uncontended path stays one CAS. The ticks
// are raw `timer::now()` readings; the shell converts them to microseconds.
static ENTER_SPINS: AtomicU64 = AtomicU64::new(0); // enter() calls that had to spin
static ENTER_SPIN_ITERS: AtomicU64 = AtomicU64::new(0); // total spin iterations
static ENTER_SPIN_TICKS: AtomicU64 = AtomicU64::new(0); // total spin time, ticks
static ENTER_SPIN_MAX: AtomicU64 = AtomicU64::new(0); // longest single wait, ticks
static AWAY_SEE_MAIN: AtomicU64 = AtomicU64::new(0); // away() gave at once: core 0 held
static AWAY_RAN_OUT: AtomicU64 = AtomicU64::new(0); // away() gave after GATE_SPINS

/// What the other cores do inside the gate, while core 0 may be waiting for it: how often, the
/// ticks altogether, and the longest. In the order of `AWAY_NAMES`.
static AWAY_TIMES: [[AtomicU64; 3]; 5] = [const { [const { AtomicU64::new(0) }; 3] }; 5];
pub const AWAY_NAMES: [&str; 5] = ["fault", "discard", "map", "unmap", "protect"];
const FAULT: usize = 0;
const DISCARD: usize = 1;
const MAP: usize = 2;
const UNMAP: usize = 3;
const PROTECT: usize = 4;
/// Not timed: every futex call goes through there, and two looks at the clock and three shared
/// counters cost more than what it does inside.
const STAGING: usize = 5;
static AREAS_MOST: AtomicU64 = AtomicU64::new(0);

pub fn away_times() -> [[u64; 3]; 5] {
    AWAY_TIMES.each_ref().map(|t| t.each_ref().map(|c| c.load(Ordering::Relaxed)))
}

/// The most memory areas one program has had.
pub fn areas_most() -> u64 {
    AREAS_MOST.load(Ordering::Relaxed)
}

pub fn gate_counters() -> [u64; 6] {
    [
        ENTER_SPINS.load(Ordering::Relaxed),
        ENTER_SPIN_ITERS.load(Ordering::Relaxed),
        ENTER_SPIN_TICKS.load(Ordering::Relaxed),
        ENTER_SPIN_MAX.load(Ordering::Relaxed),
        AWAY_SEE_MAIN.load(Ordering::Relaxed),
        AWAY_RAN_OUT.load(Ordering::Relaxed),
    ]
}

static FORK_TIME: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

pub fn fork_times() -> [u64; 7] {
    FORK_TIME.each_ref().map(|c| c.load(Ordering::Relaxed))
}

struct MmCell {
    gate: AtomicU32,
    depth: Cell<u32>,
    cell: RefCell<Mm>,
}

struct Held<'a>(&'a MmCell);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.leave();
    }
}

struct MmRef<'a> {
    inner: Ref<'a, Mm>,
    _held: Held<'a>,
}

struct MmMut<'a> {
    inner: RefMut<'a, Mm>,
    _held: Held<'a>,
}

impl core::ops::Deref for MmRef<'_> {
    type Target = Mm;
    fn deref(&self) -> &Mm {
        &self.inner
    }
}

impl core::ops::Deref for MmMut<'_> {
    type Target = Mm;
    fn deref(&self) -> &Mm {
        &self.inner
    }
}

impl core::ops::DerefMut for MmMut<'_> {
    fn deref_mut(&mut self) -> &mut Mm {
        &mut self.inner
    }
}

struct Away<'a> {
    cell: &'a MmCell,
    what: usize,
    since: u64,
}

impl Drop for Away<'_> {
    fn drop(&mut self) {
        self.cell.gate.store(GATE_FREE, Ordering::Release);
        let Some([count, ticks, most]) = AWAY_TIMES.get(self.what) else { return };
        let held = crate::timer::now().saturating_sub(self.since);
        count.fetch_add(1, Ordering::Relaxed);
        ticks.fetch_add(held, Ordering::Relaxed);
        if held > most.load(Ordering::Relaxed) {
            most.fetch_max(held, Ordering::Relaxed);
        }
    }
}

impl MmCell {
    fn new(mm: Mm) -> Self {
        Self { gate: AtomicU32::new(GATE_FREE), depth: Cell::new(0), cell: RefCell::new(mm) }
    }

    fn enter(&self) -> Held<'_> {
        let depth = self.depth.get();
        if depth == 0
            && self
                .gate
                .compare_exchange_weak(GATE_FREE, GATE_MAIN, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
        {
            // Contended. Only the core-0 path enters here, so the holder is
            // a posted core inside an away() section; measure the wait.
            let start = crate::timer::now();
            let mut spins = 0u64;
            while self.gate.compare_exchange_weak(GATE_FREE, GATE_MAIN, Ordering::Acquire, Ordering::Relaxed).is_err() {
                spins += 1;
                core::hint::spin_loop();
            }
            let waited = crate::timer::now().saturating_sub(start);
            ENTER_SPINS.fetch_add(1, Ordering::Relaxed);
            ENTER_SPIN_ITERS.fetch_add(spins, Ordering::Relaxed);
            ENTER_SPIN_TICKS.fetch_add(waited, Ordering::Relaxed);
            ENTER_SPIN_MAX.fetch_max(waited, Ordering::Relaxed);
        }
        self.depth.set(depth + 1);
        Held(self)
    }

    /// Bounded sibling of `enter`: at most `GATE_TRY` CAS attempts, then
    /// `Err` without touching depth and without holding a `Held`. The
    /// core-0 fault path defers instead of spinning here while a posted
    /// core is inside an away() section (design item 1, A1).
    fn try_enter(&self) -> Result<Held<'_>, ()> {
        let depth = self.depth.get();
        if depth == 0 {
            let mut got = false;
            for _ in 0..GATE_TRY {
                if self.gate.compare_exchange_weak(GATE_FREE, GATE_MAIN, Ordering::Acquire, Ordering::Relaxed).is_ok() {
                    got = true;
                    break;
                }
                core::hint::spin_loop();
            }
            if !got {
                return Err(());
            }
        }
        self.depth.set(depth + 1);
        Ok(Held(self))
    }

    fn leave(&self) {
        let depth = self.depth.get() - 1;
        self.depth.set(depth);
        if depth == 0 {
            self.gate.store(GATE_FREE, Ordering::Release);
        }
    }

    fn borrow(&self) -> MmRef<'_> {
        let held = self.enter();
        MmRef { inner: self.cell.borrow(), _held: held }
    }

    fn borrow_mut(&self) -> MmMut<'_> {
        let held = self.enter();
        MmMut { inner: self.cell.borrow_mut(), _held: held }
    }

    fn try_borrow_mut(&self) -> Result<MmMut<'_>, BorrowMutError> {
        let held = self.enter();
        Ok(MmMut { inner: self.cell.try_borrow_mut()?, _held: held })
    }

    /// `borrow_mut` with the bounded gate: `Err` when the gate stayed
    /// busy through `GATE_TRY` attempts. The caller must not touch depth
    /// and must not hold a `Held` on that path.
    fn try_borrow_fault(&self) -> Result<MmMut<'_>, ()> {
        let held = self.try_enter()?;
        Ok(MmMut { inner: self.cell.borrow_mut(), _held: held })
    }

    fn as_ptr(&self) -> *mut Mm {
        self.cell.as_ptr()
    }

    fn away(&self, what: usize) -> Option<Away<'_>> {
        for _ in 0..GATE_SPINS {
            match self.gate.compare_exchange_weak(GATE_FREE, GATE_CORE, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => return Some(Away { cell: self, what, since: if what == STAGING { 0 } else { crate::timer::now() } }),
                // Not waited for: core 0 may be in there waiting for this very core, and a short
                // wait here was measured to starve a program of many threads.
                Err(GATE_MAIN) => {
                    AWAY_SEE_MAIN.fetch_add(1, Ordering::Relaxed);
                    return None;
                }
                Err(_) => core::hint::spin_loop(),
            }
        }
        AWAY_RAN_OUT.fetch_add(1, Ordering::Relaxed);
        None
    }

    fn fault_away(&self, va: u64, write: bool, exec: bool) -> bool {
        let Some(_away) = self.away(FAULT) else { return false };
        let mm = unsafe { &mut *self.cell.as_ptr() };
        mm.quick_fault(va, write, exec)
    }

    /// [`MmGate::fault_away`] for a kernel copy, which can come back later.
    #[cfg(target_arch = "x86_64")]
    fn touch_away(&self, va: u64, write: bool) -> Touch {
        let Some(_away) = self.away(FAULT) else { return Touch::Busy };
        let mm = unsafe { &mut *self.cell.as_ptr() };
        if mm.quick_fault(va, write, false) {
            Touch::Done
        } else if mm.may_reach(va, write) {
            Touch::Slow
        } else {
            Touch::No
        }
    }

    fn discard_away(&self, at: u64, len: u64) -> bool {
        let Some(_away) = self.away(DISCARD) else { return false };
        let mm = unsafe { &mut *self.cell.as_ptr() };
        mm.quick_discard(at, len).is_some()
    }

    fn map_away(&self, at: u64, len: u64, prot: u64, flags: u64) -> Option<u64> {
        let _away = self.away(MAP)?;
        let mm = unsafe { &mut *self.cell.as_ptr() };
        mm.quick_mmap(at, len, prot, flags)
    }

    fn unmap_away(&self, at: u64, len: u64) -> bool {
        let Some(_away) = self.away(UNMAP) else { return false };
        let mm = unsafe { &mut *self.cell.as_ptr() };
        mm.quick_munmap(at, len).is_some()
    }

    fn protect_away(&self, at: u64, len: u64, prot: u64) -> bool {
        let Some(_away) = self.away(PROTECT) else { return false };
        let mm = unsafe { &mut *self.cell.as_ptr() };
        mm.quick_mprotect(at, len, prot).is_some()
    }

    /// The adapter staging entry, on the gate rather than the RefCell:
    /// the caller can fire while this core holds the cell borrowed
    /// elsewhere, and a nested `borrow_mut` panics whatever the depth
    /// gate says. The away-gate plus raw cell is the pattern every live
    /// table edit here already uses. `Busy` is transient (a sibling is
    /// in the address space) and the caller restarts the instruction;
    /// `Gone` is real failure, answered -ENOSYS once, which is what
    /// that word means. The away window is also where deferred slot
    /// releases get drained.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    fn adapter_scratch_gate(self: &Rc<Self>, owner: u64) -> Scratch {
        let Some(_away) = self.away(STAGING) else { return Scratch::Busy };
        let mm = unsafe { &mut *self.cell.as_ptr() };
        drain_pending(mm, self);
        match mm.adapter_scratch(owner) {
            Some(at) => Scratch::Ready(at),
            None => Scratch::Gone,
        }
    }

    fn adapter_scratch_release_gate(&self, owner: u64) -> bool {
        let Some(_away) = self.away(STAGING) else { return false };
        let mm = unsafe { &mut *self.cell.as_ptr() };
        mm.adapter_scratch_release(owner);
        true
    }
}

/// The outcome of [`Task::touch`].
#[cfg(target_arch = "x86_64")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Touch {
    Done,
    /// The address space is briefly held elsewhere; ask again in a moment.
    Busy,
    /// The program may reach it, but the page needs the full fault path: it is
    /// in swap, in a file, or memory is short.
    Slow,
    /// Not the program's to reach.
    No,
}

/// The outcome of claiming an adapter staging slot.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub enum Scratch {
    Ready(u64),
    /// The address space is briefly held elsewhere. Transient: restart
    /// the system call, which costs the program one slice.
    Busy,
    /// Slots exhausted or the mapping failed. Permanent, answered as
    /// -ENOSYS, which is what that word means.
    Gone,
}

/// Releases deferred by `Task::drop` when the gate was held: dropping a
/// thread is exactly when siblings are alive, and core 0 must never
/// spin waiting for them (CLAUDE.md). Drop parks (weak, key) here; the
/// next trap entry or release that wins this cell's away-gate drains
/// it. Bounded at 64; when that fills a slot leaks with a printed
/// warning, and the per-process 1024-slot cap bounds the harm.
const PENDING_SLOTS: usize = 64;
struct SendWeak(Weak<MmCell>);
// The same cross-core sharing envelope the `Rc<MmCell>` clones between a
// process's threads already live under; entries are only pushed by the
// dropping owner and drained inside the referenced cell's own gate.
unsafe impl Send for SendWeak {}

static PENDING_REL: crate::sync::SpinLock<Vec<(SendWeak, u64)>> =
    crate::sync::SpinLock::new(Vec::new());
static PENDING_N: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static PENDING_WARNED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn defer_release(mm: &Rc<MmCell>, owner: u64) {
    if PENDING_N.load(Ordering::Relaxed) >= PENDING_SLOTS {
        if !PENDING_WARNED.swap(true, Ordering::Relaxed) {
            crate::println!("task: staging release backlog full; a slot leaks (1024 per process at most)");
        }
        return;
    }
    let mut list = PENDING_REL.lock();
    list.retain(|(w, _)| w.0.strong_count() > 0);
    if list.len() < PENDING_SLOTS {
        list.push((SendWeak(Rc::downgrade(mm)), owner));
        PENDING_N.fetch_add(1, Ordering::Relaxed);
    }
}

/// Drain the releases deferred for one cell, from inside its away-gate.
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
fn drain_pending(mm: &mut Mm, cell: &Rc<MmCell>) {
    if PENDING_N.load(Ordering::Relaxed) == 0 {
        return;
    }
    let mine: Vec<u64> = {
        let mut list = PENDING_REL.lock();
        let mine: Vec<u64> = list
            .iter()
            .filter(|(w, _)| w.0.upgrade().is_some_and(|r| Rc::ptr_eq(&r, cell)))
            .map(|(_, key)| *key)
            .collect();
        list.retain(|(w, key)| !mine.contains(key) || w.0.upgrade().map_or(true, |r| !Rc::ptr_eq(&r, cell)));
        PENDING_N.store(list.len(), Ordering::Relaxed);
        mine
    };
    for key in mine {
        mm.adapter_scratch_release(key);
    }
}

// `#[repr(C)]` fixes `regs` at offset zero, which is the contract the
// x86-64 SYSCALL entry depends on: the per-core slot names the frame,
// and the frame address is then the task address for `adapter_scratch`.
#[repr(C)]
pub struct Task {
    regs: Regs,
    tls: u64,
    dir: u64,
    mm: Rc<MmCell>,
    tid_address: u64,
    /// The head of the thread's list of robust mutexes, 0 for none.
    robust: u64,
    starved: bool,
    deferred: (u64, u64),
    step: bool,
    core: usize,
    affinity: u64,
    synced: Option<([u64; 6], i64, bool, u64)>,
    /// The binary speaks the Linux x86-64 syscall convention: numbers,
    /// argument order, result in RAX. The loader derives it from the
    /// brand on the Pi and from the machine word on x86-64, where every
    /// ELF program is a Linux binary; fork and clone inherit it. The
    /// dispatch and the fast path key on it: native programs, the shell
    /// included, keep the arm64 calling convention on every board, and
    /// running the translation on one corrupts the caller's answer.
    pub abi_x86: bool,
}

impl Drop for Task {
    fn drop(&mut self) {
        // The last reference: nobody can hold the cell borrowed, and a
        // thread that never staged is a map miss, free of charge. Without
        // this, a thread pool would drain the 1024 slots and the
        // process's staging system calls would start answering -ENOSYS.
        self.release_adapter_scratch();
    }
}

pub enum Kept {
    Private,
    Shared,
    FileShared,
    Text(bool),
}

pub struct Region {
    pub start: u64,
    pub end: u64,
    pub prot: u64,
    pub kept: Kept,
    pub name: String,
    pub offset: u64,
}

impl Task {
    // The offset-zero contract the frame cast relies on, checked at build
    // time on every board rather than trusted.
    #[allow(dead_code)]
    const REGS_AT_ZERO: () = assert!(core::mem::offset_of!(Task, regs) == 0);

    pub fn load(app: &App, file: &crate::app::Program, start: &Start, random: [u8; 16], limit: u64) -> Result<Self, String> {
        let compat = crate::compat::brand(file, app.interp.as_ref().map(|i| i.path.as_str()));
        let mut image = Image::zeroed(app.image_size + app.interp.as_ref().map_or(0, |i| i.image_size) + if compat { PAGE } else { 0 })?;
        fill(&mut image, app, file)?;
        let interp_at = IMAGE_AT + app.image_size;
        if let Some(i) = &app.interp {
            place(&mut image, app.image_size, i);
        }
        let mut space = Space::new(limit)?;
        let interp = app.interp.as_ref().map(|i| (app.image_size, &i.segments));
        for (base, segments) in [(0, &app.segments)].into_iter().chain(interp) {
            for s in segments {
                for at in s.pages().step_by(PAGE as usize) {
                    let entry = mmu::user_page(image.frame(base + at), s.flags & WRITE != 0, s.flags & EXECUTE != 0);
                    space.map(IMAGE_AT + base + at, entry)?;
                }
            }
        }
        // plan 3.3: the vDSO. Two pages every task gets at the same address,
        // the kernel's own copies: code read-only and executable, data
        // read-only and never executable. They are mapped before the program
        // runs and stay for the life of the task; the frames belong to the
        // kernel, not to this address space, so none of it is copied or freed
        // here. Recording them as VMAs is what stops mmap from taking them.
        let vdso = crate::vdso::frames();
        if let Some((code, data)) = vdso {
            space.map(crate::vdso::BASE, entry_for(code, PROT_READ | PROT_EXEC))?;
            space.map(crate::vdso::DATA, entry_for(data, PROT_READ))?;
        }
        let trampoline = if compat { trampoline(&mut image, &mut space)? } else { 0 };
        let stack_bottom = STACK_TOP - app.stack_size;
        space.used = image.len();
        let entry = app.interp.as_ref().map_or(IMAGE_AT + app.entry, |i| interp_at + i.entry);
        let mut regs = Regs::new(entry, STACK_TOP);
        // Linux-ABI status is not the same question as compat-branding
        // (the trampoline below only ever serves arm32): on x86-64 the
        // machine word decides, elsewhere the branding does.
        let abi_x86 = compat || (cfg!(feature = "wyse") && crate::compat::machine_x86(file));
        let hwcap = if compat { crate::compat::hwcap() } else { crate::cpu::hwcap() };
        let (sp, auxv, args) = initial_stack(&mut space, app, start, (random, hwcap), app.interp.as_ref().map_or(0, |_| interp_at))?;
        regs.sp = sp;
        let named = [(IMAGE_AT, &app.segments, start.path)].into_iter().chain(app.interp.as_ref().map(|i| (interp_at, &i.segments, if compat { i.path.as_str() } else { crate::app::LDSO })));
        let mut images: Vec<_> = named.flat_map(|(base, segments, name)| segments.iter().map(move |s| (base + s.pages().start, base + s.pages().end, s.file.start as u64 & !(PAGE - 1), s.flags, String::from(name)))).collect();
        if trampoline != 0 {
            images.push((trampoline, trampoline + PAGE, 0, crate::app::READ | EXECUTE, String::from("[sigpage]")));
        }
        let brk = IMAGE_AT + image.len();
        let dir = space.id();
        let mut vmas = Vec::new();
        vmas.try_reserve(3).map_err(|_| String::from("not enough memory"))?;
        vmas.push(Vma { va: stack_bottom, len: app.stack_size, prot: PROT_READ | PROT_WRITE, noreserve: false, writable: true, object: None, offset: 0, file: Some(Rc::from("")), locked: false });
        if vdso.is_some() {
            // Above the stack, so ordered last. No backing object: these are
            // the kernel's pages, and a program that unmaps them gets the same
            // fault it would get on any other system for unmapping its vDSO.
            vmas.push(Vma { va: crate::vdso::BASE, len: PAGE, prot: PROT_READ | PROT_EXEC, noreserve: false, writable: false, object: None, offset: 0, file: Some(Rc::from("[vdso]")), locked: false });
            vmas.push(Vma { va: crate::vdso::DATA, len: PAGE, prot: PROT_READ, noreserve: false, writable: false, object: None, offset: 0, file: Some(Rc::from("[vdso_data]")), locked: false });
        }
        let mm = Mm {
            space: core::mem::ManuallyDrop::new(space),
            vmas: Areas::new(vmas), scratch_map: Vec::new(), scratch_bits: [0; 16], scratch_hint: 0,
            _image: image,
            stack_bottom,
            brk_start: brk,
            brk,
            brk_end: brk,
            mmap_at: brk,
            exe: String::from(start.path),
            system: false,
            paging: (0, 0),
            auxv,
            images,
            hold: (0, 0),
            pin: 0,
            cursor: 0,
            swept: 0,
            lock_future: false,
            limits: (u64::MAX, u64::MAX),
            jit: app.permissions & crate::app::PERM_JIT != 0,
            trampoline,
            args,
        };
        let mm = Rc::new(MmCell::new(mm));
        pageout::track(&mm);
        Ok(Self { regs, tls: 0, dir, mm, tid_address: 0, robust: 0, starved: false, deferred: (0, 0), step: false, core: 0, affinity: u64::MAX, synced: None, abi_x86 })
    }

    pub fn resume(&mut self) -> Trap {
        let dir = self.dir;
        self.core = crate::smp::core_id();
        let current = &CURRENT[self.core];
        let fresh = current.load(Ordering::Relaxed) != dir;
        mmu::set_user_window(dir);
        if fresh {
            exception::init_user();
            current.store(dir, Ordering::Release);
        }
        unsafe { cpu::set_thread_pointer(self.tls) };
        let stepping = &STEPPING[crate::smp::core_id()];
        if stepping.load(Ordering::Relaxed) != self.step {
            unsafe { exception::set_single_step(self.step) };
            stepping.store(self.step, Ordering::Relaxed);
        }
        self.regs.spsr &= NZCV | if self.step { SPSR_SS } else { 0 };
        let kind = unsafe { exception::enter(&mut self.regs) };
        self.tls = cpu::thread_pointer();
        let ec = self.regs.esr >> 26;
        match kind {
            KIND_IRQ_EL0 => Trap::Irq,
            KIND_SYNC_EL0 if ec == EC_SVC64 => Trap::Svc,
            KIND_SYNC_EL0 if ec == EC_WFX => {
                // AArch64's WFE is four fixed-width bytes; x86's pause is
                // two, and a resumed loop re-executes it harmlessly, so
                // the advance is architecture-shaped.
                self.regs.pc += crate::arch::WFX_PC_ADVANCE;
                Trap::Irq
            }
            _ => Trap::Fault(kind),
        }
    }

    pub fn run_until(&mut self, deadline: u64) -> Trap {
        let daif = cpu::irq_save();
        crate::timer::wake_at(deadline);
        let trap = self.resume();
        cpu::irq_restore(daif);
        trap
    }

    pub fn resolve(&mut self, kind: u64) -> bool {
        let fixed = self.resolve_fault(kind);
        #[cfg(target_arch = "x86_64")]
        if crate::arch::user::settle_touch(&mut self.regs, fixed) {
            self.starved = false;
            return true;
        }
        fixed
    }

    fn resolve_fault(&mut self, kind: u64) -> bool {
        self.starved = false;
        let (esr, far) = (self.regs.esr, self.regs.far);
        let ec = esr >> 26;
        if kind != KIND_SYNC_EL0 || !matches!(ec, EC_DATA_ABORT | EC_INSTRUCTION_ABORT) || !(FSC_TRANSLATION..=FSC_PERMISSION_END).contains(&(esr & FSC)) {
            return false;
        }
        let write = ec == EC_DATA_ABORT && esr & ISS_WRITE != 0 && esr & ISS_CM == 0;
        // Bounded gate wait: core 0 must not spin unboundedly while a
        // posted core is inside an away() section. Give up after GATE_TRY
        // CAS attempts and defer the fault through the existing deferred
        // path; the slot re-runs the instruction on its next tick.
        let mm = match self.mm.try_borrow_fault() {
            Ok(mm) => mm,
            Err(()) => {
                self.deferred = (crate::timer::deadline_us(GATE_RETRY_US), crate::block::completions());
                return true;
            }
        };
        // The borrow ends with this block: the arms below (the OOM check
        // reads the memory size and the program name) borrow the cell again.
        let found = {
            let mut mm = mm;
            if let Some(t) = mm.io_wait(far) {
                self.deferred = (t, crate::block::completions());
                return true;
            }
            pagein::allow(true);
            let found = mm.fault(far, write, ec == EC_INSTRUCTION_ABORT);
            pagein::allow(false);
            found
        };
        match found {
            Fault::Done => true,
            Fault::Wait(w) => {
                self.deferred = w;
                true
            }
            Fault::Denied => false,
            Fault::NoMemory if crate::swap::oom(self.memory(), &self.exe()) => true,
            Fault::NoMemory | Fault::OverLimit => {
                self.starved = true;
                false
            }
        }
    }

    pub fn quick_discard(&self, at: u64, len: u64) -> bool {
        self.mm.discard_away(at, len)
    }

    pub fn quick_mmap(&self, at: u64, len: u64, prot: u64, flags: u64) -> Option<u64> {
        self.mm.map_away(at, len, prot, flags)
    }

    pub fn quick_munmap(&self, at: u64, len: u64) -> bool {
        self.mm.unmap_away(at, len)
    }

    pub fn quick_mprotect(&self, at: u64, len: u64, prot: u64) -> bool {
        self.mm.protect_away(at, len, prot)
    }

    /// The x86-64 syscall-adapter staging area for this thread: two
    /// zeroed read-write pages in the reserved region, mapped on first
    /// use, idempotent. See `Mm::adapter_scratch` for the placement and
    /// the slot rules.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub fn adapter_scratch(&mut self, owner: u64) -> Scratch {
        self.mm.adapter_scratch_gate(owner)
    }

    /// Hand back this thread's staging slot, which the drop below does.
    /// One gate try is the whole cost: a thread dies while its siblings
    /// run, so missing the gate is the normal case, and the release
    /// rides `defer_release` to the next away-gate win. No spinning —
    /// this runs on core 0 too, where a synchronous wait is forbidden.
    fn release_adapter_scratch(&mut self) {
        let key = &raw mut self.regs as u64;
        if !self.mm.adapter_scratch_release_gate(key) {
            defer_release(&self.mm, key);
        }
    }

    /// Bring in a page the program has not touched yet, for a copy the x86_64
    /// system call adapter is making on whichever core the call came in on.
    /// Only what a core other than 0 may do about a fault: no disk, no waiting.
    #[cfg(target_arch = "x86_64")]
    pub fn touch(&self, va: u64, write: bool) -> Touch {
        self.mm.touch_away(va, write)
    }

    pub fn quick_fault(&mut self, kind: u64) -> bool {
        let (esr, far) = (self.regs.esr, self.regs.far);
        let ec = esr >> 26;
        if kind != KIND_SYNC_EL0 || !matches!(ec, EC_DATA_ABORT | EC_INSTRUCTION_ABORT) || !(FSC_TRANSLATION..=FSC_PERMISSION_END).contains(&(esr & FSC)) {
            return false;
        }
        let write = ec == EC_DATA_ABORT && esr & ISS_WRITE != 0 && esr & ISS_CM == 0;
        self.mm.fault_away(far, write, ec == EC_INSTRUCTION_ABORT)
    }

    pub fn starved(&self) -> bool {
        self.starved
    }

    pub fn deferred(&mut self) -> Option<(u64, u64)> {
        match core::mem::take(&mut self.deferred) {
            (0, _) => None,
            w => Some(w),
        }
    }

    pub fn defer(&mut self, w: (u64, u64)) {
        self.deferred = w;
    }

    fn sync_key(&self) -> [u64; 6] {
        let x = &self.regs.x;
        [self.regs.pc, x[0], x[1], x[2], x[3], x[8]]
    }

    pub fn hold_sync(&mut self, n: i64, wrote: bool, ticket: u64) {
        self.synced = Some((self.sync_key(), n, wrote, ticket));
    }

    pub fn resume_sync(&mut self) -> Option<(i64, u64)> {
        let key = self.sync_key();
        self.synced.take_if(|s| s.0 == key).map(|s| (s.1, s.3))
    }

    pub fn held_write(&self) -> Option<i64> {
        let mut key = self.sync_key();
        key[0] = key[0].wrapping_add(4);
        self.synced.filter(|s| s.2 && s.0 == key).map(|s| s.1)
    }

    pub fn drop_sync(&mut self) -> Option<i64> {
        self.synced.take().filter(|s| s.2).map(|s| s.1)
    }

    pub fn fork(&self, stack: u64) -> Result<Task, String> {
        let mm = self.mm.borrow().copy()?;
        // `clone`, not a copy: `Regs` is `Copy` on x86_64 but only `Clone` on
        // aarch64, so a plain copy breaks every Pi build (E0507).
        #[allow(clippy::clone_on_copy)]
        let mut regs = self.regs.clone();
        child_returns_zero(&mut regs);
        if stack != 0 {
            regs.sp = stack;
        }
        let dir = mm.space.id();
        regs.spsr &= !SPSR_SS;
        let mm = Rc::new(MmCell::new(mm));
        pageout::track(&mm);
        Ok(Task { regs, tls: self.tls, dir, mm, tid_address: 0, robust: 0, starved: false, deferred: (0, 0), step: false, core: self.core, affinity: self.affinity, synced: None, abi_x86: self.abi_x86 })
    }

    pub fn thread(&self, stack: u64) -> Task {
        let mut task = self.borrowed(stack);
        task.regs.sp = stack;
        task
    }

    pub fn borrowed(&self, stack: u64) -> Task {
        // `clone`, not a copy: `Regs` is `Copy` on x86_64 but only `Clone` on
        // aarch64, so a plain copy breaks every Pi build (E0507).
        #[allow(clippy::clone_on_copy)]
        let mut regs = self.regs.clone();
        child_returns_zero(&mut regs);
        if stack != 0 {
            regs.sp = stack;
        }
        regs.spsr &= !SPSR_SS;
        Task { regs, tls: self.tls, dir: self.dir, mm: self.mm.clone(), tid_address: 0, robust: 0, starved: false, deferred: (0, 0), step: false, core: self.core, affinity: self.affinity, synced: None, abi_x86: self.abi_x86 }
    }

    pub fn set_step(&mut self, on: bool) {
        self.step = on;
        if on {
            self.regs.spsr |= SPSR_SS;
        } else {
            self.regs.spsr &= !SPSR_SS;
        }
    }

    pub fn tls(&self) -> u64 {
        self.tls
    }

    pub fn auxv(&self) -> Vec<u8> {
        self.mm.borrow().auxv.clone()
    }

    pub fn compat(&self) -> bool {
        self.mm.borrow().trampoline != 0
    }

    pub fn trampoline(&self) -> u64 {
        self.mm.borrow().trampoline
    }

    pub fn cmdline(&self) -> Vec<u8> {
        let (start, end) = self.mm.borrow().args;
        self.read(start, end - start).unwrap_or_default()
    }

    pub fn poke(&mut self, va: u64, data: &[u8]) -> bool {
        self.mm.borrow_mut().poke(va, data)
    }

    pub fn regions(&self) -> Vec<Region> {
        self.mm.borrow().regions()
    }

    pub fn dump_page(&self, va: u64, out: &mut [u8]) -> bool {
        self.mm.borrow().dump_page(va, out)
    }

    pub fn shares_memory(&self, other: &Task) -> bool {
        Rc::ptr_eq(&self.mm, &other.mm)
    }

    pub fn memory(&self) -> u64 {
        self.mm.borrow().space.used
    }

    pub fn statm(&self) -> [u64; 7] {
        let mm = self.mm.borrow();
        let mapped: u64 = mm.vmas.iter().map(|v| v.len).sum();
        let private: u64 = mm.vmas.iter().filter(|v| v.object.is_none()).map(|v| v.len).sum();
        let mut shared = 0;
        for v in mm.vmas.iter().filter(|v| v.object.is_some()) {
            mm.space.each(v.va, v.len, |_, e| {
                if mmu::page_frame(*e).is_some() {
                    shared += 1;
                }
            });
        }
        let text: u64 = mm.images.iter().filter(|i| i.3 & crate::app::EXECUTE != 0).map(|i| i.1 - i.0).sum();
        [(mm._image.len() + mapped) / PAGE, mm.space.used / PAGE, shared, text / PAGE, 0, private / PAGE, 0]
    }

    pub fn threads(&self) -> usize {
        Rc::strong_count(&self.mm)
    }

    pub fn room(&self) -> u64 {
        let mm = self.mm.borrow();
        mm.space.limit.saturating_sub(mm.space.used)
    }

    pub fn space_id(&self) -> u64 {
        self.dir
    }

    pub fn core(&self) -> usize {
        self.core
    }

    pub fn affinity(&self) -> u64 {
        self.affinity
    }

    pub fn set_affinity(&mut self, mask: u64) {
        self.affinity = mask;
    }

    pub fn regs(&mut self) -> &mut Regs {
        &mut self.regs
    }

    pub fn in_guard(&self, addr: u64) -> bool {
        self.mm.borrow().in_guard(addr)
    }

    pub fn read(&self, va: u64, len: u64) -> Option<Vec<u8>> {
        self.mm.borrow_mut().read(va, len)
    }

    pub fn fault_place(&self, va: u64) -> FaultPlace {
        let mm = self.mm.borrow();
        let page = va & !(PAGE - 1);
        match mm.vma(page) {
            None if mm.space.mapped(page).is_some() => FaultPlace::Denied,
            None => FaultPlace::Unmapped,
            Some(i) => match &mm.vmas[i].object {
                Some(s) if (mm.vmas[i].offset + page - mm.vmas[i].va) >= s.0.size() => FaultPlace::PastEnd,
                _ => FaultPlace::Denied,
            },
        }
    }

    pub fn covers(&self, va: u64, len: u64) -> bool {
        let mm = self.mm.borrow();
        let Some(end) = va.checked_add(len) else { return false };
        (va & !(PAGE - 1)..end).step_by(PAGE as usize).all(|p| mm.space.mapped(p).is_some() || mm.vma(p).is_some())
    }

    pub fn lock(&self, at: u64, len: u64, on: bool, fill: bool) -> bool {
        let mut mm = self.mm.borrow_mut();
        if !mm.lock(at, len, on) {
            return false;
        }
        if on && fill {
            mm.populate(at, len, false);
        }
        true
    }

    pub fn lock_all(&self, current: bool, future: bool, fill: bool) {
        let mut mm = self.mm.borrow_mut();
        mm.lock_future = future;
        if current {
            let ranges: Vec<(u64, u64)> = mm.vmas.iter().map(|v| (v.va, v.len)).collect();
            for (va, len) in ranges {
                mm.lock(va, len, true);
                if fill {
                    mm.populate(va, len, false);
                }
            }
        }
    }

    pub fn unlock_all(&self) {
        let mut mm = self.mm.borrow_mut();
        mm.lock_future = false;
        let ranges: Vec<(u64, u64)> = mm.vmas.iter().map(|v| (v.va, v.len)).collect();
        for (va, len) in ranges {
            mm.lock(va, len, false);
        }
    }

    pub fn write(&mut self, va: u64, data: &[u8]) -> bool {
        self.mm.borrow_mut().write(va, data)
    }

    pub fn read_with(&self, va: u64, len: u64, mut f: impl FnMut(&[u8])) -> bool {
        let mut mm = self.mm.borrow_mut();
        mm.populate(va, len, false) && mm.walk(va, len, false, |addr, n| f(unsafe { core::slice::from_raw_parts(addr as *const u8, n) }))
    }

    pub fn futex_key(&self, va: u64) -> Option<u64> {
        let mut mm = self.mm.borrow_mut();
        if !mm.populate(va, 4, false) {
            return None;
        }
        let e = mm.space.entry(va & !(PAGE - 1))?;
        if e & mmu::SW_SHARED == 0 {
            return Some(va);
        }
        let object = mm.vma(va).map(|i| &mm.vmas[i]).filter(|v| !v.private()).and_then(|v| Some(v.object.as_ref()?.0.futex_key(v.offset + va - v.va)));
        Some(match object {
            Some(key) => key,
            None => (mmu::page_frame(e)? + (va & (PAGE - 1))) | SHARED_KEY,
        })
    }

    pub fn futex_slot(&self, va: u64) -> Option<crate::futex::Key> {
        let key = self.futex_key(va)?;
        Some(if key & SHARED_KEY != 0 { crate::futex::Key::shared(key) } else { crate::futex::Key::private(self.dir, va) })
    }

    pub fn peek_u32(&self, va: u64) -> Option<u32> {
        if !va.is_multiple_of(4) {
            return None;
        }
        let mm = self.mm.borrow();
        let mut out = None;
        mm.walk(va, 4, false, |addr, _| out = Some(unsafe { (*(addr as *const core::sync::atomic::AtomicU32)).load(Ordering::Acquire) }));
        out
    }

    pub fn stack_size(&self) -> u64 {
        self.mm.borrow().stack_size()
    }

    pub fn page_out_last(&self) {
        self.mm.borrow_mut().system = true;
    }

    pub fn exe(&self) -> String {
        self.mm.borrow().exe.clone()
    }

    /// The /proc/self/maps view, with `inode` turning each mapped name into
    /// the inode stat(2) would report for it. See `Mm::maps`.
    pub fn maps(&self, inode: impl Fn(&str) -> u64) -> String {
        self.mm.borrow().maps(inode)
    }

    pub fn set_tls(&mut self, value: u64) {
        self.tls = value;
    }

    pub fn set_tid_address(&mut self, value: u64) {
        self.tid_address = value;
    }

    pub fn tid_address(&self) -> u64 {
        self.tid_address
    }

    pub fn set_robust(&mut self, head: u64) {
        self.robust = head;
    }

    pub fn robust(&self) -> u64 {
        self.robust
    }

    /// Marks the robust mutexes that thread `tid` still holds as left by an
    /// owner that died, and answers the ones with a thread to wake: what
    /// get_robust_list(2) promises when a thread ends. The list is the
    /// program's own and can be a ring, so the walk has a limit.
    ///
    /// Every lock whose futex key is in `skip` is left alone: a
    /// priority-inheriting lock the kernel has already handed to a new owner
    /// is one the walk must not write "nobody" into, since a robust word with
    /// nobody in it can be taken by another core before the new holder has it.
    pub fn orphan_locks(&self, tid: u32, skip: &[crate::futex::Key]) -> Vec<u64> {
        const ENTRIES: usize = 2048;
        const TID: u32 = 0x3fff_ffff;
        const OWNER_DIED: u32 = 0x4000_0000;
        const WAITERS: u32 = 0x8000_0000;
        let mut wake = Vec::new();
        if self.robust == 0 {
            return wake;
        }
        let word = |at: u64| self.read(at, 8).map(|b| u64::from_le_bytes(b[..8].try_into().unwrap()));
        let (Some(first), Some(offset), Some(pending)) = (word(self.robust), word(self.robust + 8), word(self.robust + 16)) else { return wake };
        // The lowest bit of an entry says something about the mutex and is not
        // part of the address. A lock about to be taken or given back stands
        // in `pending`; given back but nobody woken yet, it reads 0.
        let mut leave = |entry: u64, last: bool| {
            let lock = (entry & !1).wrapping_add(offset);
            if !skip.is_empty() && self.futex_slot(lock).is_some_and(|k| skip.contains(&k)) {
                return;
            }
            let was = self.update_u32(lock, |v| (v & TID == tid).then_some(v & WAITERS | OWNER_DIED));
            if was.is_some_and(|v| if v & TID == tid { v & WAITERS != 0 } else { last && v == 0 }) {
                wake.push(lock);
            }
        };
        let mut at = first;
        for _ in 0..ENTRIES {
            if at & !1 == self.robust || at == 0 {
                break;
            }
            let next = word(at & !1);
            if at & !1 != pending & !1 {
                leave(at, false);
            }
            let Some(next) = next else { break };
            at = next;
        }
        if pending & !1 != 0 {
            leave(pending, true);
        }
        wake
    }

    /// Changes a word of the program's memory in one step and answers what it was.
    pub fn update_u32(&self, va: u64, change: impl Fn(u32) -> Option<u32>) -> Option<u32> {
        let mut mm = self.mm.borrow_mut();
        if !va.is_multiple_of(4) || !mm.populate(va, 4, true) {
            return None;
        }
        let mut out = None;
        mm.walk(va, 4, true, |addr, _| {
            let word = unsafe { &*(addr as *const core::sync::atomic::AtomicU32) };
            out = Some(word.try_update(Ordering::AcqRel, Ordering::Acquire, &change).unwrap_or_else(|v| v));
        });
        out
    }

    pub fn set_limits(&self, data: u64, space: u64) {
        self.mm.borrow_mut().limits = (data, space);
    }

    pub fn brk(&mut self, want: u64) -> u64 {
        self.mm.borrow_mut().brk(want)
    }

    pub fn mmap(&mut self, at: u64, len: u64, prot: u64, flags: u64) -> Result<u64, MapError> {
        self.mm.borrow_mut().mmap(at, len, prot, flags, None)
    }

    pub fn map_object(&mut self, at: u64, len: u64, prot: u64, flags: u64, backing: (Rc<Object>, u64, bool)) -> Result<u64, MapError> {
        self.mm.borrow_mut().mmap(at, len, prot, (flags & !MAP_TYPE) | MAP_SHARED, Some(backing))
    }

    pub fn map_file_private(&mut self, at: u64, len: u64, prot: u64, flags: u64, backing: (Rc<Object>, u64), name: &str) -> Result<u64, MapError> {
        self.mm.borrow_mut().map_private(at, len, prot, flags, backing, Rc::from(name))
    }

    pub fn object_at(&self, va: u64) -> Option<(Rc<Object>, u64)> {
        let mm = self.mm.borrow();
        let v = &mm.vmas[mm.vma(va)?];
        if v.va != va || v.offset != 0 {
            return None;
        }
        Some((v.object.as_ref()?.0.clone(), mm.object_span(va)))
    }

    pub fn munmap(&mut self, at: u64, len: u64) -> Result<(), MapError> {
        self.mm.borrow_mut().munmap(at, len)
    }

    pub fn name_copy(&mut self, at: u64, len: u64, path: &str, offset: u64) {
        let mut mm = self.mm.borrow_mut();
        let end = at + len.next_multiple_of(PAGE);
        if mm.split(at).is_err() || mm.split(end).is_err() {
            return;
        }
        let file: Rc<str> = Rc::from(path);
        mm.vmas.change(at, end, |v| {
            if v.object.is_none() {
                v.offset = offset + (v.va - at);
                v.file = Some(file.clone());
            }
        });
    }

    pub fn msync(&self, at: u64, len: u64, flush: bool) -> bool {
        self.mm.borrow().sync(at, len, flush)
    }

    pub fn mapped(&self, at: u64, len: u64) -> bool {
        let mm = self.mm.borrow();
        let Some(end) = at.checked_add(len) else { return false };
        let mut va = at & !(PAGE - 1);
        while va < end {
            va = match mm.vma(va) {
                Some(i) => mm.vmas[i].end(),
                None if mm.space.mapped(va).is_some() => va + PAGE,
                None => return false,
            };
        }
        true
    }

    pub fn discard(&mut self, at: u64, len: u64) -> Result<(), MapError> {
        self.mm.borrow_mut().discard(at, len)
    }

    pub fn mprotect(&mut self, at: u64, len: u64, prot: u64) -> Result<(), MapError> {
        self.mm.borrow_mut().mprotect(at, len, prot)
    }

    pub fn mremap(&mut self, at: u64, old: u64, new: u64, flags: u64, to: u64) -> Result<u64, MapError> {
        self.mm.borrow_mut().mremap(at, old, new, flags, to)
    }
}

/// The home slot of an adapter staging owner. The frame address is
/// page-aligned and ordered, so the useful bits sit high; the same hash has to
/// answer in `scratch_probe`, `scratch_claim` and the repair in
/// `scratch_release`, because that repair moves entries by how far each one
/// sits from home.
fn scratch_home(owner: u64, mask: usize) -> usize {
    (((owner >> 12) ^ (owner >> 24)) as usize) & mask
}

/// Where the x86-64 syscall adapter's staging area is, in every program.
fn staging() -> Option<(u64, u64)> {
    let at = mmu::USER_BASE.checked_add(mmu::USER_SPAN / 2)?;
    cfg!(target_arch = "x86_64").then_some((at, at + SCRATCH_SLOTS as u64 * SCRATCH_SLOT_BYTES))
}

impl Mm {
    /// The x86-64 syscall-adapter staging area, per thread. One fixed
    /// VMA of 1024 two-page slots sits at the middle of the window, far
    /// below any stack and recorded so no mapping request can take it
    /// (`MAP_FIXED_NOREPLACE`: a surprise tenant fails the allocation,
    /// never displaces one). The VMA is address space: a thread's two
    /// pages appear on first use and stay mapped for the life of the
    /// address space, which bounds the process at one slot per thread it
    /// ever ran, and a reused slot answers from its own old pages. The
    /// adapter always writes a structure before handing its pointer to a
    /// handler, so recycled contents are never read. Slots are claimed
    /// through an open-addressed map keyed by the owner's frame address
    /// and a bitmap cursor, so a hundred-thread process pays two probes,
    /// not a scan. Exit frees the slot (see `Drop for Task`).
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    pub fn adapter_scratch(&mut self, owner: u64) -> Option<u64> {
        const SLOT_BYTES: u64 = SCRATCH_SLOT_BYTES;
        let (base, end) = staging()?;
        if self.vma(base).is_none() {
            // Outside the program's own limits: a call that needs a page here
            // has to work for a program that allowed itself no more memory.
            let limits = core::mem::replace(&mut self.limits, (u64::MAX, u64::MAX));
            let made = self.mmap(base, end - base, PROT_READ | PROT_WRITE, MAP_FIXED_NOREPLACE | MAP_PRIVATE | MAP_ANONYMOUS, None);
            self.limits = limits;
            made.ok()?;
        }
        if let Some(idx) = self.scratch_probe(owner) {
            return Some(base + idx as u64 * SLOT_BYTES);
        }
        let idx = self.scratch_claim(owner)?;
        let at = base + idx as u64 * SLOT_BYTES;
        for i in 0..2 {
            let va = at + i * PAGE;
            if self.space.mapped(va).is_none() {
                let f = new_frame()?;
                if self.space.map(va, entry_for(f, PROT_READ | PROT_WRITE)).is_err() {
                    free_frame(f);
                    self.scratch_release(owner);
                    return None;
                }
            }
        }
        Some(at)
    }

    /// Give up the owner's slot. The pages stay mapped for reuse; the
    /// point is that 1024 slots cannot be consumed by a thread pool that
    /// never stages, only by threads that did and have since exited.
    pub fn adapter_scratch_release(&mut self, owner: u64) {
        self.scratch_release(owner);
    }

    /// Open-addressed lookup: two probes for a healthy load. The frame
    /// address is page-aligned and ordered, so the useful bits sit high.
    fn scratch_probe(&self, owner: u64) -> Option<u32> {
        if owner == 0 || self.scratch_map.is_empty() {
            return None;
        }
        let mask = self.scratch_map.len() - 1;
        let mut i = scratch_home(owner, mask);
        loop {
            let (key, idx) = self.scratch_map[i];
            if key == owner {
                return Some(idx);
            }
            if key == 0 {
                return None;
            }
            i = (i + 1) & mask;
        }
    }

    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    fn scratch_claim(&mut self, owner: u64) -> Option<u32> {
        // 32 KiB, so only for a program that makes a call which needs it.
        if self.scratch_map.is_empty() {
            self.scratch_map.try_reserve_exact(2 * SCRATCH_SLOTS).ok()?;
            self.scratch_map.resize(2 * SCRATCH_SLOTS, (0, 0));
        }
        let bit = self.scratch_take_bit()?;
        let mask = self.scratch_map.len() - 1;
        let mut i = scratch_home(owner, mask);
        loop {
            if self.scratch_map[i].0 == 0 {
                self.scratch_map[i] = (owner, bit);
                return Some(bit);
            }
            i = (i + 1) & mask;
        }
    }

    fn scratch_release(&mut self, owner: u64) {
        // `scratch_home` is the one hash: probe, claim and the repair below
        // must agree on it, or a moved entry becomes unfindable.
        let Some(idx) = self.scratch_probe(owner) else { return };
        let mask = self.scratch_map.len() - 1;
        let mut i = scratch_home(owner, mask);
        while self.scratch_map[i].0 != owner {
            i = (i + 1) & mask;
        }
        // Fill the hole this leaves. Every later entry whose probe run covers
        // the hole moves down to it, in probe order, and the hole travels with
        // the scan until an empty slot ends the cluster - which one must, since
        // at most 1024 of these 2048 slots can be live. An entry sitting on its
        // own home does not end the walk either: a third entry can depend on
        // the hole through it, and stopping there loses it. The walk is a
        // counted `for` rather than a `loop` so that a map wedged full by any
        // other fault costs one bounded pass: this runs with this address
        // space's gate held, on whatever core the thread died on, and a thread
        // exit must never be able to park a core. `smpstress` is the test that
        // builds probe chains long enough to exercise this.
        let mut hole = i;
        for _ in 0..=mask {
            i = (i + 1) & mask;
            let (key, idx2) = self.scratch_map[i];
            if key == 0 {
                break;
            }
            // In the hole's debt if the hole lies on this entry's run from its
            // home up to the slot it holds, both distances measured forwards.
            let to_home = (i + mask + 1 - scratch_home(key, mask)) & mask;
            let to_hole = (i + mask + 1 - hole) & mask;
            if to_hole <= to_home {
                self.scratch_map[hole] = (key, idx2);
                hole = i;
            }
        }
        self.scratch_map[hole].0 = 0;
        self.scratch_put_bit(idx);
    }

    /// 64 slots to a word, one hint word so the common case scans one
    /// word, and a wrap that checks every word once.
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    fn scratch_take_bit(&mut self) -> Option<u32> {
        let n = self.scratch_bits.len();
        let start = self.scratch_hint as usize;
        for w in 0..n {
            let i = (start + w) % n;
            let word = self.scratch_bits[i];
            if word != u64::MAX {
                let b = (!word).trailing_zeros();
                self.scratch_bits[i] = word | 1 << b;
                self.scratch_hint = (i + (b as usize / 64)) .try_into().unwrap_or(0);
                return Some((i * 64 + b as usize) as u32);
            }
        }
        None
    }

    fn scratch_put_bit(&mut self, idx: u32) {
        let i = idx as usize / 64;
        self.scratch_bits[i] &= !(1 << (idx as usize % 64));
        self.scratch_hint = i.min(self.scratch_bits.len() - 1) as u16;
    }


    fn copy(&self) -> Result<Mm, String> {
        let began = crate::timer::now();
        let image = Image::copy_of(&self._image)?;
        let mut space = Space::new(self.space.limit)?;
        space.mirror(&self.space, IMAGE_AT, &self._image, &image)?;
        space.used = image.len();
        let imaged = crate::timer::now();
        let vmas = self.vmas.try_clone().map_err(|_| String::from("not enough memory"))?;
        let mut frames = Vec::new();
        frames.try_reserve(ENTRIES).map_err(|_| String::from("not enough memory"))?;
        for v in self.vmas.iter() {
            if let Err(why) = self.space.copy_into(&mut space, v.va, v.len, &mut frames) {
                mmu::flush_tlb();
                return Err(why);
            }
        }
        // The two clock pages are shared and not owned, so the walk above left
        // them out exactly as it leaves out the program's own text - which is
        // why the image is put back by `mirror` and these have to be put back
        // here. Copying them would be worse than skipping them: a child whose
        // page is a snapshot of the data page reads a clock that stops at the
        // moment of the fork, and a child whose code page is a copy is a child
        // that faults on a page nobody will ever write to again.
        if let Some((code, data)) = crate::vdso::frames() {
            space.map(crate::vdso::BASE, entry_for(code, PROT_READ | PROT_EXEC))?;
            space.map(crate::vdso::DATA, entry_for(data, PROT_READ))?;
        }
        mmu::flush_tlb();
        cache::invalidate_icache();
        let now = crate::timer::now();
        for (k, v) in [1, imaged - began, now - imaged, image.len(), space.used - image.len(), self.vmas.len() as u64].into_iter().enumerate() {
            FORK_TIME[k].fetch_add(v, Ordering::Relaxed);
        }
        Ok(Mm {
            space: core::mem::ManuallyDrop::new(space),
            vmas, scratch_map: Vec::new(), scratch_bits: [0; 16], scratch_hint: 0,
            _image: image,
            stack_bottom: self.stack_bottom,
            brk_start: self.brk_start,
            brk: self.brk,
            brk_end: self.brk_end,
            mmap_at: self.mmap_at,
            exe: self.exe.clone(),
            system: self.system,
            paging: (0, 0),
            auxv: self.auxv.clone(),
            images: self.images.clone(),
            hold: (0, 0),
            pin: 0,
            cursor: 0,
            swept: 0,
            lock_future: self.lock_future,
            limits: self.limits,
            jit: self.jit,
            trampoline: self.trampoline,
            args: self.args,
        })
    }

    fn held(&self, va: u64) -> bool {
        va == self.pin || (self.hold.0..self.hold.1).contains(&va)
    }

    fn lock(&mut self, at: u64, len: u64, on: bool) -> bool {
        let Some(end) = at.checked_add(len) else { return false };
        if self.split(at).is_err() || self.split(end).is_err() {
            return false;
        }
        self.vmas.change(at, end, |v| v.locked = on);
        true
    }

    fn in_guard(&self, addr: u64) -> bool {
        (self.stack_bottom - GUARD..self.stack_bottom).contains(&addr)
    }

    fn vma(&self, va: u64) -> Option<usize> {
        self.vmas.find(va)
    }

    fn object_span(&self, va: u64) -> u64 {
        let Some(i) = self.vma(va) else { return 0 };
        let mut end = self.vmas[i].end();
        for v in &self.vmas[i + 1..] {
            match (&v.object, &self.vmas[i].object) {
                (Some(a), Some(b)) if v.va == end && Rc::ptr_eq(&a.0, &b.0) && v.offset == end - va => end = v.end(),
                _ => break,
            }
        }
        end - va
    }

    fn quick_discard(&mut self, at: u64, len: u64) -> Option<()> {
        if !at.is_multiple_of(PAGE) || len > QUICK_DISCARD_MAX {
            return None;
        }
        let len = len.checked_next_multiple_of(PAGE)?;
        let end = at.checked_add(len)?;
        let mut va = at;
        while va < end {
            let i = self.vma(va)?;
            if self.vmas[i].object.is_some() {
                return None;
            }
            va = self.vmas[i].end().min(end);
        }
        let mut plain = true;
        self.space.each(at, len, |_, e| plain &= *e & (mmu::SW_SWAP | mmu::SW_COW | mmu::SW_SHARED) == 0);
        if !plain {
            return None;
        }
        self.space.unmap(at, len);
        Some(())
    }

    fn plain_vmas(&self, at: u64, end: u64) -> bool {
        let mut va = at;
        while va < end {
            let Some(i) = self.vma(va) else { return false };
            let v = &self.vmas[i];
            if v.object.is_some() || v.file.is_some() {
                return false;
            }
            va = v.end();
        }
        true
    }

    fn plain_pages(&self, at: u64, len: u64) -> bool {
        let mut plain = true;
        self.space.each(at, len, |_, e| plain &= *e & (mmu::SW_SWAP | mmu::SW_COW | mmu::SW_SHARED) == 0);
        plain
    }

    fn quick_mmap(&mut self, at: u64, len: u64, prot: u64, flags: u64) -> Option<u64> {
        if flags & MAP_TYPE != MAP_PRIVATE || flags & MAP_ANONYMOUS == 0 || len == 0 || prot & !PROT_ALL != 0 || (prot & PROT_EXEC != 0 && prot & PROT_WRITE != 0 && !self.jit) {
            return None;
        }
        if flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0 {
            let (base, size) = self.window(at, len).ok()?;
            if !self.range_free(base, size) {
                return None;
            }
        }
        self.mmap(at, len, prot, flags, None).ok()
    }

    fn quick_munmap(&mut self, at: u64, len: u64) -> Option<()> {
        let (base, len) = self.window(at, len).ok()?;
        if len > QUICK_DISCARD_MAX || !self.plain_around(base, base + len) || !self.plain_pages(base, len) {
            return None;
        }
        self.munmap(base, len).ok()
    }

    fn plain_around(&self, at: u64, end: u64) -> bool {
        let i = self.vmas.partition_point(|v| v.end() <= at);
        self.vmas[i..].iter().take_while(|v| v.va < end).all(|v| v.object.is_none() && v.file.is_none())
    }

    fn quick_mprotect(&mut self, at: u64, len: u64, prot: u64) -> Option<()> {
        if !at.is_multiple_of(PAGE) || len == 0 || len > QUICK_DISCARD_MAX || prot & !PROT_ALL != 0 {
            return None;
        }
        let end = at.checked_add(len.checked_next_multiple_of(PAGE)?)?;
        if !self.plain_vmas(at, end) {
            return None;
        }
        self.mprotect(at, len, prot).ok()
    }

    fn quick_fault(&mut self, va: u64, write: bool, exec: bool) -> bool {
        let page = va & !(PAGE - 1);
        if let Some(e) = self.space.entry(page).filter(|&e| e != 0) {
            if e & mmu::SW_SWAP != 0 || mmu::page_frame(e).is_none() {
                return false;
            }
            if mmu::page_young(e) {
                if !allows(e, write, exec) {
                    return self.quick_unshare(page, e, write, exec);
                }
                mmu::flush_tlb_local(page);
                return true;
            }
            let e = mmu::young(e);
            if !allows(e, write, exec) {
                return self.quick_unshare(page, e, write, exec);
            }
            if self.space.map(page, e).is_err() {
                return false;
            }
            publish();
            return true;
        }
        let Some(i) = self.vma(page) else { return false };
        let v = &self.vmas[i];
        let prot = v.prot;
        if v.object.is_some() || prot & PROT_ALL == 0 || (write && prot & PROT_WRITE == 0) || (exec && prot & PROT_EXEC == 0) || self.space.used + PAGE > self.space.limit {
            return false;
        }
        if crate::swap::free_memory() < crate::swap::marks().1 {
            return false;
        }
        let Some(frame) = new_frame() else { return false };
        if self.space.map(page, entry_for(frame, prot) | mmu::SW_OWNED).is_err() {
            free_frame(frame);
            return false;
        }
        self.space.used += PAGE;
        if prot & PROT_EXEC != 0 {
            cache::sync_code(frame as usize, PAGE as usize);
        }
        publish();
        true
    }

    /// The copy-on-write break the quick path can do on any core: a write to a
    /// page a fork left shared. Without it a kernel copy into such a page (epoll,
    /// stat and getdents answers on the x86_64 adapter) found no way to make the
    /// page writable and answered EFAULT, which libevent in a forked Firefox
    /// child logged as "epoll_wait: Bad address" in a loop. Costs one frame
    /// copy, only when the page is still shared; no disk, no waiting.
    fn quick_unshare(&mut self, page: u64, e: u64, write: bool, exec: bool) -> bool {
        if !write || exec || e & mmu::SW_COW == 0 || !mmu::page_readable(e) {
            return false;
        }
        let Some(i) = self.vma(page) else { return false };
        let prot = self.vmas[i].prot;
        // A page that can also be run needs its copy made visible to instruction
        // fetch; the full path keeps that rare case.
        if prot & PROT_WRITE == 0 || prot & PROT_EXEC != 0 {
            return false;
        }
        pageout::quick_unshare(self, page, e, prot)
    }

    /// Whether the program's own map allows this access, resident or not.
    #[cfg(target_arch = "x86_64")]
    fn may_reach(&self, va: u64, write: bool) -> bool {
        self.vma(va & !(PAGE - 1)).is_some_and(|i| {
            let prot = self.vmas[i].prot;
            prot & PROT_ALL != 0 && (!write || prot & PROT_WRITE != 0)
        })
    }

    fn fault(&mut self, va: u64, write: bool, exec: bool) -> Fault {
        let io = crate::swap::io_ticks();
        let found = self.fault_page(va, write, exec);
        let spent = crate::swap::io_ticks() - io;
        if spent > 0 {
            let now = crate::timer::now();
            self.paging = (self.debt(now) + spent, now);
            crate::swap::paged(spent);
        }
        match pagein::take_wait() {
            Some(t) => Fault::Wait(t),
            None => found,
        }
    }

    fn debt(&self, now: u64) -> u64 {
        let (debt, at) = self.paging;
        debt.saturating_sub(now.saturating_sub(at) / DECAY)
    }

    fn io_wait(&self, va: u64) -> Option<u64> {
        if self.system || self.debt(crate::timer::now()) < crate::timer::us_to_ticks(HEAVY_US) {
            return None;
        }
        let until = crate::swap::gate()?;
        let e = self.space.entry(va & !(PAGE - 1)).unwrap_or(0);
        let swapped = e & mmu::SW_SWAP != 0 && !pageout::cached(e);
        (swapped || crate::swap::free_memory() < crate::swap::marks().0).then_some(until)
    }

    fn fault_page(&mut self, va: u64, write: bool, exec: bool) -> Fault {
        let page = va & !(PAGE - 1);
        if let Some(e) = self.space.entry(page).filter(|&e| e != 0) {
            if e & mmu::SW_SWAP != 0 {
                let Some(i) = self.vma(page) else { return Fault::Denied };
                let prot = self.vmas[i].prot;
                if prot & PROT_ALL == 0 || (write && prot & PROT_WRITE == 0) || (exec && prot & PROT_EXEC == 0) {
                    return Fault::Denied;
                }
                return pageout::swap_in(self, page, e, prot, write);
            }
            let e = if mmu::page_frame(e).is_some() && !mmu::page_young(e) {
                let _ = self.space.map(page, mmu::young(e));
                publish();
                mmu::young(e)
            } else {
                e
            };
            return if allows(e, write, exec) { Fault::Done } else { self.upgrade(page, e, write, exec) };
        }
        let Some(i) = self.vma(page) else { return Fault::Denied };
        let v = &self.vmas[i];
        if v.prot & PROT_ALL == 0 || (write && v.prot & PROT_WRITE == 0) || (exec && v.prot & PROT_EXEC == 0) {
            return Fault::Denied;
        }
        if self.space.used + PAGE > self.space.limit {
            return Fault::OverLimit;
        }
        let mut prot = v.prot;
        let mut uncached = false;
        let private = v.private();
        let object = v.object.as_ref().map(|s| (s.0.clone(), (v.offset + page - v.va) / PAGE));
        let (frame, owner) = match &object {
            Some((o, index)) if private => match o.frame_for(*index, Some(self)) {
                Some(f) if write => match pageout::frame(Some(self)) {
                    Some(own) => {
                        match live_page(f) {
                            Some(p) => page_bytes(own).copy_from_slice(p),
                            // The object's page went out from under the copy: there
                            // is no page to break on copy-on-write, so this mapping is
                            // broken and the program is sent the signal a missing page
                            // means.
                            None => return Fault::Denied,
                        }
                        (own, mmu::SW_OWNED)
                    }
                    None => return Fault::NoMemory,
                },
                Some(f) => {
                    prot &= !PROT_WRITE;
                    (f, mmu::SW_SHARED)
                }
                None if *index * PAGE >= o.size() => return Fault::Denied,
                None => return Fault::NoMemory,
            },
            Some((o, index)) => {
                let index = *index;
                match o.frame_for(index, Some(self)) {
                    Some(f) => {
                        if o.file().is_some() && !write {
                            prot &= !PROT_WRITE;
                        }
                        if prot & PROT_WRITE != 0 {
                            o.mark(index);
                        }
                        uncached = o.is_device() && o.base().is_none();
                        (f, mmu::SW_SHARED)
                    }
                    None if index * PAGE >= o.size() || o.file().is_some() => return Fault::Denied,
                    None => return Fault::NoMemory,
                }
            }
            None => match pageout::frame(Some(self)) {
                Some(f) => (f, mmu::SW_OWNED),
                None => return Fault::NoMemory,
            },
        };
        let entry = if uncached { mmu::uncached(entry_for(frame, prot)) } else { entry_for(frame, prot) };
        if self.space.map(page, entry | owner).is_err() {
            if owner == mmu::SW_OWNED {
                free_frame(frame);
            }
            return Fault::NoMemory;
        }
        self.space.used += PAGE;
        if prot & PROT_EXEC != 0 {
            cache::sync_code(frame as usize, PAGE as usize);
        }
        publish();
        Fault::Done
    }

    fn upgrade(&mut self, page: u64, e: u64, write: bool, exec: bool) -> Fault {
        if write && !exec && e & mmu::SW_COW != 0 && mmu::page_readable(e) {
            let Some(i) = self.vma(page) else { return Fault::Denied };
            let prot = self.vmas[i].prot;
            if prot & PROT_WRITE == 0 {
                return Fault::Denied;
            }
            return pageout::unshare(self, page, e, prot);
        }
        if !write || exec || e & mmu::SW_SHARED == 0 || !mmu::page_readable(e) {
            return Fault::Denied;
        }
        let Some(i) = self.vma(page) else { return Fault::Denied };
        let v = &self.vmas[i];
        let (Some(Share(o, _)), Some(frame)) = (&v.object, mmu::page_frame(e)) else { return Fault::Denied };
        if v.prot & PROT_WRITE == 0 {
            return Fault::Denied;
        }
        if v.private() {
            let prot = v.prot;
            return self.detach(page, frame, prot);
        }
        o.mark((v.offset + page - v.va) / PAGE);
        let entry = entry_like(frame, v.prot, e) | mmu::SW_SHARED;
        if self.space.map(page, entry).is_err() {
            return Fault::Denied;
        }
        mmu::flush_tlb_range(page, PAGE);
        Fault::Done
    }

    /// Puts a copy of a file's page, which everybody who maps that file shares,
    /// in this program's own map.
    fn detach(&mut self, page: u64, frame: u64, prot: u64) -> Fault {
        let Some(own) = pageout::frame(Some(self)) else { return Fault::NoMemory };
        match live_page(frame) {
            Some(p) => page_bytes(own).copy_from_slice(p),
            None => {
                free_frame(own);
                return Fault::Denied;
            }
        }
        if self.space.map(page, entry_for(own, prot) | mmu::SW_OWNED).is_err() {
            free_frame(own);
            return Fault::NoMemory;
        }
        mmu::flush_tlb_range(page, PAGE);
        if prot & PROT_EXEC != 0 {
            cache::sync_code(own as usize, PAGE as usize);
        }
        Fault::Done
    }

    /// Makes `page` one that only this program has, so that what a debugger writes
    /// there reaches nobody else: not the other users of the file, not the other
    /// side of a fork, not the kernel's own clock pages. What the program itself
    /// may do with the page does not count, because breakpoints go into code it
    /// cannot write. Costs one page copy, the first time a page is written.
    fn own_page(&mut self, page: u64) -> bool {
        let Some(e) = self.space.entry(page) else { return false };
        if e & SOFT == 0 {
            return (IMAGE_AT..IMAGE_AT + self._image.len()).contains(&page);
        }
        if e & (mmu::SW_COW | mmu::SW_SHARED) == 0 {
            return true;
        }
        let (Some(i), Some(frame)) = (self.vma(page), mmu::page_frame(e)) else { return false };
        let prot = self.vmas[i].prot;
        if e & mmu::SW_COW != 0 {
            if !matches!(pageout::unshare(self, page, e, prot), Fault::Done) {
                return false;
            }
            if prot & PROT_EXEC != 0
                && let Some(own) = self.space.entry(page).and_then(mmu::page_frame)
            {
                cache::sync_code(own as usize, PAGE as usize);
            }
            return true;
        }
        if self.vmas[i].private() {
            return matches!(self.detach(page, frame, prot), Fault::Done);
        }
        mmu::page_writable(e) || matches!(self.upgrade(page, e, true, false), Fault::Done)
    }

    fn populate(&mut self, va: u64, len: u64, write: bool) -> bool {
        if len == 0 {
            return true;
        }
        let Some(end) = va.checked_add(len) else { return false };
        let mut page = va & !(PAGE - 1);
        let held = core::mem::replace(&mut self.hold, (page, end));
        while page < end {
            let ok = match self.space.entry(page).filter(|&e| e != 0) {
                Some(e) if mmu::user_frame(e, write).is_some() => {
                    if !mmu::page_young(e) {
                        let _ = self.space.map(page, mmu::young(e));
                    }
                    true
                }
                _ => matches!(self.fault(page, write, false), Fault::Done),
            };
            if !ok {
                self.hold = held;
                return false;
            }
            page += PAGE;
        }
        self.hold = held;
        true
    }

    fn read(&mut self, va: u64, len: u64) -> Option<Vec<u8>> {
        if !self.populate(va, len, false) {
            return None;
        }
        let mut out = Vec::new();
        out.try_reserve_exact(usize::try_from(len).ok()?).ok()?;
        self.walk(va, len, false, |addr, n| {
            out.extend_from_slice(unsafe { core::slice::from_raw_parts(addr as *const u8, n) })
        });
        Some(out)
    }

    fn write(&mut self, va: u64, data: &[u8]) -> bool {
        let len = data.len() as u64;
        if !self.populate(va, len, true) {
            return false;
        }
        let mut done = 0;
        self.walk(va, len, true, |addr, n| {
            unsafe { core::ptr::copy_nonoverlapping(data[done..].as_ptr(), addr as *mut u8, n) };
            done += n;
        })
    }

    fn stack_size(&self) -> u64 {
        STACK_TOP - self.stack_bottom
    }

    fn fixed(&self) -> u64 {
        self._image.len()
    }

    fn afford(&self, more: u64) -> bool {
        self.fixed().saturating_add(self.vmas.charged()).saturating_add(more) <= self.space.limit.saturating_mul(OVERCOMMIT)
    }

    /// The data and the address space used between two addresses, as
    /// RLIMIT_DATA (private and writable, the stack apart) and RLIMIT_AS count.
    fn used_in(&self, from: u64, to: u64) -> (u64, u64) {
        let i = self.vmas.partition_point(|v| v.end() <= from);
        let (data, space) = self.vmas[i..].iter().take_while(|v| v.va < to).fold((0, 0), |(data, space), v| {
            let len = v.end().min(to) - v.va.max(from);
            (data + if v.data() { len } else { 0 }, space + len)
        });
        // The adapter's staging area is the kernel's and not the program's.
        let ours = match staging() {
            Some((at, end)) if self.vma(at).is_some() => end.min(to).saturating_sub(at.max(from)),
            _ => 0,
        };
        (data.saturating_sub(ours), space.saturating_sub(ours))
    }

    /// Whether the limits allow this much more. A program without limits, which
    /// is nearly every one, pays one comparison.
    fn within(&self, data: u64, space: u64) -> bool {
        if self.limits == (u64::MAX, u64::MAX) {
            return true;
        }
        let (has, all) = self.used_in(0, u64::MAX);
        let fixed: u64 = self.images.iter().filter(|i| i.3 & crate::app::WRITE != 0).map(|i| i.1 - i.0).sum();
        (data == 0 || has.saturating_add(fixed).saturating_add(data) <= self.limits.0)
            && (space == 0 || all.saturating_add(self.fixed()).saturating_add(space) <= self.limits.1)
    }

    fn brk(&mut self, want: u64) -> u64 {
        if want < self.brk_start {
            return self.brk;
        }
        let Some(end) = want.checked_next_multiple_of(PAGE) else { return self.brk };
        if end < self.brk_end {
            self.remove(end, self.brk_end - end);
        } else if end > self.brk_end {
            let grow = end - self.brk_end;
            if end > self.stack_bottom - GUARD || !self.range_free(self.brk_end, grow) || !self.afford(grow) || !self.within(grow, grow) {
                return self.brk;
            }
            let vma = Vma { va: self.brk_end, len: grow, prot: PROT_READ | PROT_WRITE, noreserve: false, writable: true, object: None, offset: 0, file: None, locked: self.lock_future };
            if self.insert(vma).is_err() {
                return self.brk;
            }
        }
        self.brk = want;
        self.brk_end = end;
        self.brk
    }

    fn range_free(&self, base: u64, len: u64) -> bool {
        let end = base + len;
        let i = self.vmas.partition_point(|v| v.end() <= base);
        self.vmas.get(i).is_none_or(|v| v.va >= end)
    }

    fn window(&self, at: u64, len: u64) -> Result<(u64, u64), MapError> {
        if !at.is_multiple_of(PAGE) || len == 0 {
            return Err(MapError::Invalid);
        }
        let len = len.checked_next_multiple_of(PAGE).ok_or(MapError::NoMemory)?;
        let end = at.checked_add(len).ok_or(MapError::NoMemory)?;
        let low = at >= self.brk_end && end <= self.stack_bottom - GUARD;
        let high = at >= STACK_TOP && end <= USER_END;
        if !low && !high {
            return Err(MapError::NoMemory);
        }
        Ok((at, len))
    }

    fn place(&mut self, at: u64, len: u64) -> Option<u64> {
        let hint = at & !(PAGE - 1);
        let ceiling = self.stack_bottom - GUARD;
        if hint < ceiling {
            for start in [self.mmap_at.max(hint).max(self.brk_end), hint.max(self.brk_end)] {
                if let Some(base) = self.vmas.fit(start, ceiling, len) {
                    self.mmap_at = base + len;
                    return Some(base);
                }
            }
        }
        self.vmas.fit(hint.max(STACK_TOP), USER_END, len).or_else(|| self.vmas.fit(STACK_TOP, USER_END, len))
    }

    fn insert(&mut self, vma: Vma) -> Result<(), MapError> {
        self.vmas.insert(vma).map_err(|_| MapError::NoMemory)?;
        AREAS_MOST.fetch_max(self.vmas.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    fn split(&mut self, at: u64) -> Result<(), MapError> {
        self.vmas.split(at).map_err(|_| MapError::NoMemory)
    }

    fn remove(&mut self, base: u64, len: u64) {
        let spans = self.file_spans(base, len);
        self.forget(base, len);
        for (o, from, to) in spans {
            o.writeback(from, to);
        }
    }

    fn forget(&mut self, base: u64, len: u64) {
        let _ = self.vmas.try_reserve(2);
        self.space.unmap(base, len);
        self.vmas.carve(base, base + len);
    }

    fn file_spans(&self, base: u64, len: u64) -> Vec<(Rc<Object>, u64, u64)> {
        let end = base.saturating_add(len);
        let i = self.vmas.partition_point(|v| v.end() <= base);
        self.vmas[i..]
            .iter()
            .take_while(|v| v.va < end)
            .filter(|v| !v.private())
            .filter_map(|v| {
                let o = &v.object.as_ref()?.0;
                o.file()?;
                let (a, b) = (base.max(v.va), end.min(v.end()));
                Some((o.clone(), v.offset + (a - v.va), v.offset + (b - v.va)))
            })
            .collect()
    }

    fn sync(&self, at: u64, len: u64, flush: bool) -> bool {
        self.file_spans(at, len).iter().fold(true, |ok, (o, from, to)| o.writeback(*from, *to) && (!flush || o.flush()) && ok)
    }

    fn mmap(&mut self, at: u64, len: u64, prot: u64, flags: u64, object: Option<(Rc<Object>, u64, bool)>) -> Result<u64, MapError> {
        if prot & PROT_EXEC != 0 && prot & PROT_WRITE != 0 && !self.jit {
            return Err(MapError::Access);
        }
        let shared = matches!(flags & MAP_TYPE, MAP_SHARED | MAP_SHARED_VALIDATE);
        if (flags & MAP_ANONYMOUS == 0 && object.is_none()) || len == 0 {
            return Err(MapError::Invalid);
        }
        let len = len.checked_next_multiple_of(PAGE).ok_or(MapError::NoMemory)?;
        let (object, offset, writable) = match object {
            Some((o, offset, writable)) => (Some(o), offset, writable),
            None if shared => {
                if len > OBJECT_MAX {
                    return Err(MapError::NoMemory);
                }
                (Some(Object::new(len)), 0, true)
            }
            None => (None, 0, true),
        };
        if object.is_some() && ((prot & PROT_EXEC != 0 && !self.jit) || (prot & PROT_WRITE != 0 && !writable)) {
            return Err(MapError::Access);
        }
        let vma = Vma { va: 0, len, prot, noreserve: flags & MAP_NORESERVE != 0, writable, object: object.map(|o| Share::new(o, writable)), offset, file: None, locked: self.lock_future };
        self.put(at, len, flags, vma)
    }

    fn map_private(&mut self, at: u64, len: u64, prot: u64, flags: u64, (object, offset): (Rc<Object>, u64), name: Rc<str>) -> Result<u64, MapError> {
        if prot & PROT_EXEC != 0 && prot & PROT_WRITE != 0 && !self.jit {
            return Err(MapError::Access);
        }
        if len == 0 || !offset.is_multiple_of(PAGE) {
            return Err(MapError::Invalid);
        }
        let len = len.checked_next_multiple_of(PAGE).ok_or(MapError::NoMemory)?;
        let vma = Vma { va: 0, len, prot, noreserve: flags & MAP_NORESERVE != 0, writable: true, object: Some(Share::new(object, false)), offset, file: Some(name), locked: self.lock_future };
        self.put(at, len, flags, vma)
    }

    fn put(&mut self, at: u64, len: u64, flags: u64, vma: Vma) -> Result<u64, MapError> {
        if vma.charged() && !self.afford(len) {
            return Err(MapError::NoMemory);
        }
        if self.limits != (u64::MAX, u64::MAX) {
            let (data, space) = if flags & MAP_FIXED != 0 { self.used_in(at, at.saturating_add(len)) } else { (0, 0) };
            if !self.within(if vma.data() { len.saturating_sub(data) } else { 0 }, len.saturating_sub(space)) {
                return Err(MapError::NoMemory);
            }
        }
        let base = if flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0 {
            let (base, len) = self.window(at, len)?;
            if !self.range_free(base, len) {
                if flags & MAP_FIXED_NOREPLACE != 0 {
                    return Err(MapError::Exists);
                }
                self.remove(base, len);
            }
            base
        } else {
            self.place(at, len).ok_or(MapError::NoMemory)?
        };
        self.insert(Vma { va: base, ..vma })?;
        Ok(base)
    }

    fn munmap(&mut self, at: u64, len: u64) -> Result<(), MapError> {
        let (base, len) = self.window(at, len)?;
        self.remove(base, len);
        Ok(())
    }

    fn discard(&mut self, at: u64, len: u64) -> Result<(), MapError> {
        if !at.is_multiple_of(PAGE) {
            return Err(MapError::Invalid);
        }
        let len = len.checked_next_multiple_of(PAGE).ok_or(MapError::Invalid)?;
        let end = at.checked_add(len).ok_or(MapError::Invalid)?;
        let mut va = at;
        while va < end {
            match self.vma(va) {
                Some(i) => {
                    let stop = self.vmas[i].end().min(end);
                    self.space.unmap(va, stop - va);
                    va = stop;
                }
                None if self.space.mapped(va).is_some() => va += PAGE,
                None => return Err(MapError::NoMemory),
            }
        }
        Ok(())
    }

    fn covered(&self, at: u64, end: u64, prot: u64) -> Result<u64, MapError> {
        let mut extra = 0;
        let mut va = at;
        while va < end {
            if let Some(i) = self.vma(va) {
                let v = &self.vmas[i];
                if v.object.is_some() && !v.private() && ((prot & PROT_EXEC != 0 && !self.jit) || (prot & PROT_WRITE != 0 && !v.writable)) {
                    return Err(MapError::Access);
                }
                let stop = v.end().min(end);
                let after = Vma { prot, ..v.clone() };
                if after.charged() && !v.charged() {
                    extra += stop - va;
                }
                va = stop;
                continue;
            }
            if self.space.mapped(va).is_none() {
                return Err(MapError::NoMemory);
            }
            va += PAGE;
        }
        Ok(extra)
    }

    fn mprotect(&mut self, at: u64, len: u64, prot: u64) -> Result<(), MapError> {
        if prot & PROT_EXEC != 0 && prot & PROT_WRITE != 0 && !self.jit {
            return Err(MapError::Access);
        }
        if !at.is_multiple_of(PAGE) {
            return Err(MapError::Invalid);
        }
        if len == 0 {
            return Ok(());
        }
        let len = len.checked_next_multiple_of(PAGE).ok_or(MapError::NoMemory)?;
        let end = at.checked_add(len).ok_or(MapError::NoMemory)?;
        let extra = self.covered(at, end, prot)?;
        if extra > 0 && !(self.afford(extra) && self.within(extra, 0)) {
            return Err(MapError::NoMemory);
        }
        self.split(at)?;
        self.split(end)?;
        self.vmas.change(at, end, |v| v.prot = prot);
        let executable = prot & PROT_EXEC != 0;
        self.space.each(at, len, |_, e| {
            let Some(frame) = mmu::page_frame(*e) else { return };
            if executable {
                cache::clean_invalidate(frame as usize, PAGE as usize);
            }
            let keep = if (*e & mmu::SW_SHARED != 0 && !mmu::page_writable(*e)) || *e & mmu::SW_COW != 0 { prot & !PROT_WRITE } else { prot };
            *e = entry_like(frame, keep, *e) | (*e & SOFT);
        });
        mmu::flush_tlb_range(at, len);
        if executable {
            cache::invalidate_icache();
        }
        Ok(())
    }

    fn mremap(&mut self, at: u64, old: u64, new: u64, flags: u64, to: u64) -> Result<u64, MapError> {
        if !at.is_multiple_of(PAGE) || old == 0 || new == 0 || flags & !(MREMAP_MAYMOVE | MREMAP_FIXED) != 0 {
            return Err(MapError::Invalid);
        }
        if flags & MREMAP_FIXED != 0 && (flags & MREMAP_MAYMOVE == 0 || !to.is_multiple_of(PAGE)) {
            return Err(MapError::Invalid);
        }
        let old = old.checked_next_multiple_of(PAGE).ok_or(MapError::NoMemory)?;
        let new = new.checked_next_multiple_of(PAGE).ok_or(MapError::NoMemory)?;
        let end = at.checked_add(old).ok_or(MapError::Fault)?;
        let Some(i) = self.vma(at).filter(|&i| self.vmas[i].end() >= end && !self.vmas[i].stack()) else {
            if (at..end).step_by(PAGE as usize).all(|va| self.space.mapped(va).is_some()) {
                return if new == old { Ok(at) } else { Err(MapError::NoMemory) };
            }
            return Err(MapError::Fault);
        };
        let v = self.vmas[i].clone();
        let grow = new.saturating_sub(old);
        if grow > 0 && ((v.charged() && !self.afford(grow)) || !self.within(if v.data() { grow } else { 0 }, grow)) {
            return Err(MapError::NoMemory);
        }
        if flags & MREMAP_FIXED == 0 {
            if new <= old {
                if new < old {
                    self.remove(at + new, old - new);
                }
                return Ok(at);
            }
            if self.window(end, grow).is_ok() && self.range_free(end, grow) {
                self.insert(Vma { va: end, len: grow, offset: v.offset + (end - v.va), ..v })?;
                return Ok(at);
            }
            if flags & MREMAP_MAYMOVE == 0 {
                return Err(MapError::NoMemory);
            }
        } else if to < end && at < to.saturating_add(new) {
            return Err(MapError::Invalid);
        }
        let dest = if flags & MREMAP_FIXED != 0 {
            let (base, len) = self.window(to, new)?;
            self.remove(base, len);
            base
        } else {
            self.place(0, new).ok_or(MapError::NoMemory)?
        };
        self.vmas.try_reserve(2).map_err(|_| MapError::NoMemory)?;
        let keep = old.min(new);
        let mut lost = 0;
        for off in (0..keep).step_by(PAGE as usize) {
            let e = self.space.take(at + off);
            if e != 0 && self.space.map(dest + off, e).is_err() {
                lost += drop_entry(e);
            }
        }
        mmu::flush_tlb();
        self.space.used -= lost;
        self.forget(at, old);
        self.insert(Vma { va: dest, len: new, offset: v.offset + (at - v.va), ..v.clone() })?;
        if v.prot & PROT_EXEC != 0 {
            cache::invalidate_icache();
        }
        Ok(dest)
    }

    fn walk(&self, va: u64, len: u64, write: bool, mut f: impl FnMut(u64, usize)) -> bool {
        let Some(end) = va.checked_add(len) else { return false };
        let mut at = va;
        while at < end {
            let page = at & !(PAGE - 1);
            let Some(frame) = self.space.entry(page).and_then(|e| mmu::user_frame(e, write)) else { return false };
            if frame == 0 {
                // Same reason as `Space::map`: a present entry with no frame behind
                // it is not user memory. Fail the access - the caller answers EFAULT
                // - rather than copying through address 0 and taking a supervisor
                // page fault at address 0, which is how this read once died.
                return false;
            }
            let n = (page + PAGE).min(end) - at;
            f(frame + at - page, n as usize);
            at += n;
        }
        true
    }

    fn poke(&mut self, va: u64, data: &[u8]) -> bool {
        let len = data.len() as u64;
        if !self.populate(va, len, false) {
            return false;
        }
        let Some(end) = va.checked_add(len) else { return false };
        let first = va & !(PAGE - 1);
        let held = core::mem::replace(&mut self.hold, (first, end));
        let owned = (first..end).step_by(PAGE as usize).all(|page| self.own_page(page));
        self.hold = held;
        if !owned {
            return false;
        }
        let mut done = 0;
        let mut code = false;
        let ok = self.walk(va, len, false, |addr, n| {
            unsafe { core::ptr::copy_nonoverlapping(data[done..].as_ptr(), addr as *mut u8, n) };
            if self.space.entry((va + done as u64) & !(PAGE - 1)).is_some_and(mmu::page_executable) {
                cache::clean_invalidate(addr as usize, n);
                code = true;
            }
            done += n;
        });
        if code {
            cache::invalidate_icache();
        }
        ok
    }

    fn regions(&self) -> Vec<Region> {
        let mut out: Vec<Region> = Vec::new();
        let prot_of = |e: u64| {
            if e == 0 || !mmu::page_readable(e) {
                0
            } else {
                PROT_READ | if mmu::page_writable(e) { PROT_WRITE } else { 0 } | if mmu::page_executable(e) { PROT_EXEC } else { 0 }
            }
        };
        for (start, end, offset, flags, name) in &self.images {
            let prot = self.space.entry(*start).map_or(0, prot_of);
            let kept = if flags & WRITE != 0 { Kept::Private } else { Kept::Text(*offset == 0) };
            out.push(Region { start: *start, end: *end, prot, kept, name: name.clone(), offset: *offset });
        }
        for v in self.vmas.iter() {
            let (kept, name) = match &v.object {
                Some(Share(o, _)) if v.private() => (if v.prot & PROT_WRITE == 0 { Kept::Text(v.offset == 0) } else { Kept::Private }, o.name()),
                Some(Share(o, _)) if o.file().is_some() => (Kept::FileShared, o.name()),
                Some(_) => (Kept::Shared, String::new()),
                None => match &v.file {
                    Some(f) if v.prot & PROT_WRITE == 0 => (Kept::Text(v.offset == 0), String::from(&**f)),
                    Some(f) => (Kept::Private, String::from(&**f)),
                    None => (Kept::Private, String::new()),
                },
            };
            out.push(Region { start: v.va, end: v.end(), prot: v.prot & PROT_ALL, kept, name, offset: v.offset });
        }
        out.sort_by_key(|r| r.start);
        out
    }

    fn dump_page(&self, va: u64, out: &mut [u8]) -> bool {
        if let Some(e) = self.space.entry(va).filter(|&e| e & mmu::SW_SWAP != 0) {
            return pageout::peek(e, out) && out.iter().any(|&b| b != 0);
        }
        if let Some(frame) = self.space.entry(va).and_then(|e| mmu::user_frame(e, false)) {
            match live_page(frame) {
                Some(p) => out.copy_from_slice(p),
                None => return false,
            }
            return out.iter().any(|&b| b != 0);
        }
        let Some(i) = self.vma(va) else { return false };
        let v = &self.vmas[i];
        let Some(Share(o, _)) = &v.object else { return false };
        out.fill(0);
        o.read(v.offset + va - v.va, out) > 0 && out.iter().any(|&b| b != 0)
    }

    /// The /proc/self/maps view of this address space. `inode` turns a mapped
    /// name into the inode stat(2) would report for it, the way a real maps
    /// file does: a reader can match a line's inode against the file it opens
    /// from that line's path. libffi's static trampoline relies on exactly
    /// that match to re-map the code table read-only.
    fn maps(&self, inode: impl Fn(&str) -> u64) -> String {
        let mut out = String::new();
        let line = |out: &mut String, start: u64, end: u64, prot: u64, shared: bool, offset: u64, ino: u64, name: &str| {
            let r = if prot & PROT_READ != 0 { 'r' } else { '-' };
            let w = if prot & PROT_WRITE != 0 { 'w' } else { '-' };
            let x = if prot & PROT_EXEC != 0 { 'x' } else { '-' };
            let s = if shared { 's' } else { 'p' };
            let _ = if name.is_empty() {
                writeln!(out, "{start:08x}-{end:08x} {r}{w}{x}{s} {offset:08x} 00:00 {ino}")
            } else {
                writeln!(out, "{start:08x}-{end:08x} {r}{w}{x}{s} {offset:08x} 00:00 {ino}  {name}")
            };
        };
        let prot_of = |e: u64| {
            if !mmu::page_readable(e) {
                0
            } else {
                PROT_READ | if mmu::page_writable(e) { PROT_WRITE } else { 0 } | if mmu::page_executable(e) { PROT_EXEC } else { 0 }
            }
        };
        let image_end = IMAGE_AT + self._image.len();
        let exe_inode = inode(&self.exe);
        let mut run: Option<(u64, u64)> = None;
        for va in (IMAGE_AT..image_end).step_by(PAGE as usize) {
            let prot = self.space.entry(va).filter(|&e| e != 0).map_or(0, prot_of);
            match run {
                Some((start, p)) if p != prot => {
                    line(&mut out, start, va, p, false, start - IMAGE_AT, exe_inode, &self.exe);
                    run = Some((va, prot));
                }
                None => run = Some((va, prot)),
                _ => {}
            }
        }
        if let Some((start, p)) = run {
            line(&mut out, start, image_end, p, false, start - IMAGE_AT, exe_inode, &self.exe);
        }
        for v in self.vmas.iter() {
            // An object-backed mapping already knows its file's id, and that
            // id is the one stat(2) reports, so it needs no lookup. A copied
            // mapping only has a name, and a name that no longer resolves is
            // as readable here as a zero inode: the reader's fallback still
            // works, it just maps a copy instead of the file.
            let (name, ino) = match (&v.object, &v.file) {
                (Some(s), _) => (s.0.name(), s.0.file().map_or(0, |id| crate::vfs::inode(id) as u64)),
                (None, Some(_)) if v.stack() => (String::from("[stack]"), 0),
                (None, Some(f)) => (String::from(&**f), inode(&**f)),
                (None, None) if v.va >= self.brk_start && v.end() <= self.brk_end => (String::from("[heap]"), 0),
                (None, None) => (String::new(), 0),
            };
            line(&mut out, v.va, v.end(), v.prot, v.object.is_some() && !v.private(), v.offset, ino, &name);
        }
        out
    }
}

type Stacked = (u64, Vec<u8>, (u64, u64));

fn initial_stack(space: &mut Space, app: &App, start: &Start, (random, hwcap): ([u8; 16], (u64, u64)), base: u64) -> Result<Stacked, String> {
    // AT_MINSIGSTKSZ (51) goes to x86_64 programs only; the arm64 build has
    // never sent it. The value is the signal frame of arch/x86_64/signal.rs
    // (FRAME_SIZE, 1592 bytes) rounded up to 64 bytes with 448 bytes of
    // headroom for the red zone and the return address, the 2048 Linux gives
    // a frame that holds no extended state.
    #[cfg(feature = "wyse")]
    const MINSTKSZ: [(u64, u64); 1] = [(51, 1592_u64.div_ceil(64) * 64 + 448)];
    #[cfg(not(feature = "wyse"))]
    const MINSTKSZ: [(u64, u64); 0] = [];
    // AT_HWCAP2: on Intel this is the constant beside the loader, and it says
    // FSGSBASE because the kernel means it - entry.rs sets CR4.FSGSBASE on
    // every core before it enables interrupts and before any user code runs on
    // that core, so a program may execute rdfsbase or wrfsbase the moment it
    // is told it may. On the Pi the word is the arm64 one from the cpu layer,
    // unchanged. Two bindings rather than a cfg! arm, because the Intel
    // constant is configured out of a Pi build and a cfg! arm would still name
    // it.
    #[cfg(feature = "wyse")]
    let hwcap2 = crate::app::AUXV_HWCAP2;
    #[cfg(not(feature = "wyse"))]
    let hwcap2 = hwcap.1;
    let auxv = [
        (AT_PHDR, IMAGE_AT + app.phdr),
        (AT_PHENT, PHENT),
        (AT_PHNUM, app.phnum as u64),
        (AT_PAGESZ, PAGE),
        (AT_BASE, base),
        (AT_FLAGS, 0),
        (AT_ENTRY, IMAGE_AT + app.entry),
        (AT_UID, start.uid as u64),
        (AT_EUID, start.uid as u64),
        (AT_GID, start.gid as u64),
        (AT_EGID, start.gid as u64),
        (AT_HWCAP, hwcap.0),
        (AT_HWCAP2, hwcap2),
        (AT_CLKTCK, 100),
        (AT_SECURE, start.secure as u64),
    ];
    let mut strings: Vec<u8> = Vec::new();
    let mut argv_at = Vec::new();
    for arg in start.argv {
        argv_at.push(strings.len() as u64);
        strings.extend_from_slice(arg.as_bytes());
        strings.push(0);
    }
    let args_len = strings.len() as u64;
    let mut env_at = Vec::new();
    for var in start.env {
        env_at.push(strings.len() as u64);
        strings.extend_from_slice(var.as_bytes());
        strings.push(0);
    }
    let execfn = strings.len() as u64;
    strings.extend_from_slice(start.path.as_bytes());
    strings.push(0);
    let platform = strings.len() as u64;
    #[cfg(not(feature = "wyse"))]
    strings.extend_from_slice(crate::compat::PLATFORM.as_bytes());
    #[cfg(feature = "wyse")]
    strings.extend_from_slice(b"x86_64");
    strings.push(0);
    let random_at = strings.len().next_multiple_of(8) as u64;
    // plan 3.3: the fast time call, offered only when the kernel actually has
    // the pages. Chained rather than added to the table above because a C
    // library should not have to decide what a zero address means: the entry
    // is there when there is something to point at and absent when not, which
    // is what the auxiliary vector is specified to allow.
    // One value on both arches: the generic auxiliary vector enum in the public
    // ABI puts AT_SYSINFO_EHDR at 33, and it is worth saying so because 16 is
    // AT_HWCAP here, so a guess that the key is arch-specific produces a table
    // with two entries for 16, a C library that stops at the first one, and a
    // clock that goes through a trap with the fast path mapped and idle.
    const AT_SYSINFO_EHDR: u64 = 33;
    const VDSO_AUX: [(u64, u64); 1] = [(AT_SYSINFO_EHDR, crate::vdso::BASE)];
    let vdso_auxv: &[(u64, u64)] = if crate::vdso::frames().is_some() { &VDSO_AUX } else { &[] };
    let words = 3 + argv_at.len() + env_at.len() + 2 * (auxv.len() + MINSTKSZ.len() + vdso_auxv.len() + 4);
    let strings_at = words * 8;
    let total = (strings_at as u64 + random_at + 16).next_multiple_of(SP_ALIGN);
    let size = app.stack_size;
    if total + SP_ALIGN > size {
        return Err(format!("the arguments need {} bytes and the stack is only {} KiB", total, size >> 10));
    }
    let base = STACK_TOP - size;
    let at = base + size - total;
    let strings_va = at + strings_at as u64;
    let mut image = Vec::new();
    image.try_reserve(total as usize).map_err(|_| String::from("not enough memory"))?;
    image.extend_from_slice(&(start.argv.len() as u64).to_le_bytes());
    for offset in &argv_at {
        image.extend_from_slice(&(strings_va + offset).to_le_bytes());
    }
    image.extend_from_slice(&0u64.to_le_bytes());
    for offset in &env_at {
        image.extend_from_slice(&(strings_va + offset).to_le_bytes());
    }
    image.extend_from_slice(&0u64.to_le_bytes());
    let vector = image.len();
    for &(key, value) in auxv.iter().chain(MINSTKSZ.iter()).chain(vdso_auxv) {
        image.extend_from_slice(&key.to_le_bytes());
        image.extend_from_slice(&value.to_le_bytes());
    }
    image.extend_from_slice(&AT_RANDOM.to_le_bytes());
    image.extend_from_slice(&(strings_va + random_at).to_le_bytes());
    image.extend_from_slice(&AT_EXECFN.to_le_bytes());
    image.extend_from_slice(&(strings_va + execfn).to_le_bytes());
    image.extend_from_slice(&AT_PLATFORM.to_le_bytes());
    image.extend_from_slice(&(strings_va + platform).to_le_bytes());
    image.extend_from_slice(&AT_NULL.to_le_bytes());
    image.extend_from_slice(&0u64.to_le_bytes());
    let mut vector_bytes = Vec::new();
    vector_bytes.try_reserve(image.len() - vector).map_err(|_| String::from("not enough memory"))?;
    vector_bytes.extend_from_slice(&image[vector..]);
    image.resize(total as usize, 0);
    image[strings_at..strings_at + strings.len()].copy_from_slice(&strings);
    image[strings_at + random_at as usize..][..16].copy_from_slice(&random);
    let mut done = 0;
    for page in ((at & !(PAGE - 1))..STACK_TOP).step_by(PAGE as usize) {
        let f = pageout::frame(None).ok_or_else(|| String::from("not enough memory for the stack"))?;
        let skip = at.saturating_sub(page) as usize;
        let n = (PAGE as usize - skip).min(image.len() - done);
        page_bytes(f)[skip..skip + n].copy_from_slice(&image[done..done + n]);
        done += n;
        cache::clean_invalidate(f as usize, PAGE as usize);
        if let Err(why) = space.map(page, mmu::user_page(f, true, false) | mmu::SW_OWNED) {
            free_frame(f);
            return Err(why);
        }
        space.used += PAGE;
    }
    let sp = STACK_TOP - total;
    Ok((sp, vector_bytes, (strings_va, strings_va + args_len)))
}

pub fn window(core: usize) -> u64 {
    CURRENT[core].load(Ordering::Acquire)
}

/// Note that a core has stopped running the program whose directory is
/// in its window slot, so a pending release of that directory can be
/// answered without waking the core: the paging engine has already
/// stepped its row back onto the kernel root. The next `Task::resume`
/// on that core sees a stale slot, reloads, and stores the fresh one.
pub fn clear_window(core: usize) {
    CURRENT[core].store(0, Ordering::Release);
}

pub fn release_window(dir: u64) {
    let current = &CURRENT[crate::smp::core_id()];
    if current.load(Ordering::Relaxed) == dir {
        mmu::set_user_window(0);
        current.store(0, Ordering::Release);
    }
}

/// Address spaces whose tables at least one core has not stepped off
/// yet. `smp::release` never waits, so a space that got the `false`
/// answer parks here; the core holding the claim consumes its release
/// slot, drains its parked teardown, and pops the space from this list
/// (`smp::release_window` -> `task::free_deferred`). Bounded: the
/// backlog can only grow while cores sit inside a single program
/// slice with an IPI already on the way, and a full list leaks one
/// directory's tables rather than stall anybody.
struct SendSpace(Space);
// The space is a bundle of table page numbers, and the boot-slab free
// that returns them is locked, so the core that consumes the release
// can be any core.
unsafe impl Send for SendSpace {}

static DEFERRED: crate::sync::SpinLock<Vec<(SendSpace, u16)>> = crate::sync::SpinLock::new(Vec::new());

/// Called by a core that consumed its release request for `dir` and
/// has already drained its parked teardown: this core's bit clears,
/// and the space drops only when no asked core still parks the page.
/// Dropping is what frees the directory page, so any core consuming
/// first must not pop it for a slower sibling - the mask is the only
/// thing that knows how many consumers are still owed.
pub fn free_deferred(core: usize) {
    let bit = 1u16 << core;
    let mut list = DEFERRED.lock();
    for (space, mask) in list.iter_mut() {
        // This core's own row, read by this core after its drain: a row
        // that no longer claims, runs or parks the directory never will
        // again, because nothing switches to a dead space.
        if *mask & bit != 0 && crate::mmu::held_by(space.0.id()) & (1 << core) == 0 {
            *mask &= !bit;
        }
    }
    let before = list.len();
    list.retain(|(space, mask)| {
        if *mask == 0 {
            // Last asked core: retire this row's reference (idempotent
            // if this core already drained the directory, which is the
            // case whenever it was running it) and free the space.
            crate::mmu::forget_root(space.0.id());
            false
        } else {
            true
        }
    });
    debug_assert!(list.len() <= before);
}

impl Drop for Mm {
    fn drop(&mut self) {
        // The adapter's staging pages carry no owner while the program lives, so
        // that a fork does not share them and swap does not take them. `Space`
        // frees owned pages only, and nothing will look at these again.
        #[cfg(target_arch = "x86_64")]
        if !self.scratch_map.is_empty() {
            self.space.each(mmu::USER_BASE + mmu::USER_SPAN / 2, SCRATCH_SLOTS as u64 * SCRATCH_SLOT_BYTES, |_, e| {
                if *e != 0 {
                    *e |= mmu::SW_OWNED;
                }
            });
        }
        let dir = self.space.id();
        release_window(dir);
        let mask = crate::smp::release_prepare(dir);
        if mask == 0 {
            // Nobody parks it and this core's row is done with it, so
            // tear the root down here - Space::drop frees the tables
            // under the directory and the directory page, but not the
            // root, and the window cache entries must go with it.
            // `forget_root` is idempotent once torn down, which is
            // what makes the deferred route's use of it safe too.
            crate::mmu::forget_root(dir);
            unsafe { core::mem::ManuallyDrop::drop(&mut self.space) };
        } else {
            // Hand the space itself to the deferred list, not a copy
            // of the number: whoever pops it must run the same Drop,
            // and only when the last asked core has cleared its bit.
            let moved = unsafe { core::ptr::read(&self.space) };
            {
                let mut list = DEFERRED.lock();
                if list.len() < 64 {
                    list.push((SendSpace(core::mem::ManuallyDrop::into_inner(moved)), mask));
                } else {
                    static WARNED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
                    if !WARNED.swap(true, core::sync::atomic::Ordering::Relaxed) {
                        crate::println!("task: release backlog full; a dead address space's tables stay claimed");
                    }
                    core::mem::forget(moved);
                }
            }
            // Listed first, asked second: an answer that came before the
            // listing would find nothing to clear.
            crate::smp::release_ask(dir, mask);
        }
    }
}

fn fill(image: &mut Image, app: &App, file: &crate::app::Program) -> Result<(), String> {
    for s in &app.segments {
        if !file.copy(s.file.clone(), &mut |off, d| image.write(s.at + off as u64, d)) {
            return Err(String::from("cannot read the program"));
        }
    }
    for r in app.relocs() {
        let at = r.at();
        let value = match r {
            Reloc::Add(_) => image.word(at).wrapping_add(IMAGE_AT),
            Reloc::Set(_, addend) => addend.wrapping_add(IMAGE_AT),
        };
        image.write(at, &value.to_le_bytes());
    }
    for s in app.segments.iter().filter(|s| s.flags & EXECUTE != 0) {
        image.sync_code(s.at, s.size);
    }
    cache::invalidate_icache();
    Ok(())
}

fn trampoline(image: &mut Image, space: &mut Space) -> Result<u64, String> {
    let at = image.len() - PAGE;
    for (k, word) in crate::compat::TRAMPOLINE.iter().enumerate() {
        image.write(at + k as u64 * 4, &word.to_le_bytes());
    }
    cache::sync_code(image.frame(at) as usize, PAGE as usize);
    space.map(IMAGE_AT + at, mmu::user_page(image.frame(at), false, true))?;
    Ok(IMAGE_AT + at)
}

fn place(image: &mut Image, base: u64, interp: &Interp) {
    for s in &interp.segments {
        image.write(base + s.at, &interp.file[s.file.clone()]);
    }
    for s in interp.segments.iter().filter(|s| s.flags & EXECUTE != 0) {
        image.sync_code(base + s.at, s.size);
    }
    cache::invalidate_icache();
}

