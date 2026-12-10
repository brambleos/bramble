use alloc::alloc::{alloc_zeroed, dealloc};
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::collections::BTreeMap;
use alloc::rc::{Rc, Weak};
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::alloc::Layout;
use core::fmt::Write;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::app::{App, EXECUTE, Interp, Reloc, WRITE};
use crate::cpu::{self, set_sysreg, sysreg};
use crate::exception::{self, KIND_IRQ_EL0, KIND_SYNC_EL0, Regs};
use crate::sync::SpinLock;
use crate::{cache, mmu};

mod pageout;

pub use pageout::{reclaim, swap_cached, swap_off};

pub const PAGE: u64 = 4096;
pub const IMAGE_AT: u64 = mmu::USER_BASE + 0x1_0000;
pub const LIMIT_CAP: u64 = 4 << 30;
pub const MIN_LIMIT: u64 = 1 << 20;
const OVERCOMMIT: u64 = 8;
pub const STACK_TOP: u64 = mmu::USER_BASE + mmu::USER_SIZE;
pub const OBJECT_MAX: u64 = 1 << 36;
const USER_END: u64 = mmu::USER_BASE + mmu::USER_SPAN;
const GUARD: u64 = 64 << 10;
static CURRENT: [AtomicU64; crate::smp::MAX_CORES] = [const { AtomicU64::new(0) }; crate::smp::MAX_CORES];
static STEPPING: [AtomicBool; crate::smp::MAX_CORES] = [const { AtomicBool::new(false) }; crate::smp::MAX_CORES];
const SPSR_SS: u64 = 1 << 21;
const MDSCR_SS: u64 = 1;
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
const AT_NULL: u64 = 0;
const PHENT: u64 = 56;
const PROT_READ: u64 = 1;
const PROT_WRITE: u64 = 2;
const PROT_EXEC: u64 = 4;
const PROT_ALL: u64 = 7;
const MAP_SHARED: u64 = 1;
const MAP_SHARED_VALIDATE: u64 = 3;
const MAP_TYPE: u64 = 0xf;
const MAP_FIXED: u64 = 0x10;
const MAP_FIXED_NOREPLACE: u64 = 0x100000;
const MAP_ANONYMOUS: u64 = 0x20;
const MAP_NORESERVE: u64 = 0x4000;
const MREMAP_MAYMOVE: u64 = 1;
const MREMAP_FIXED: u64 = 2;
const EC_SVC64: u64 = 0x15;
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

const SCTLR_SA0: u64 = 1 << 4;
const SCTLR_UMA: u64 = 1 << 9;
const SCTLR_DZE: u64 = 1 << 14;
const SCTLR_UCT: u64 = 1 << 15;
const SCTLR_NTWI: u64 = 1 << 16;
const SCTLR_NTWE: u64 = 1 << 18;
const SCTLR_UCI: u64 = 1 << 26;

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
}

fn new_frame() -> Option<u64> {
    let p = unsafe { alloc_zeroed(FRAME) };
    (!p.is_null()).then_some(p as u64)
}

fn free_frame(addr: u64) {
    unsafe { dealloc(addr as *mut u8, FRAME) }
}

fn free_frames(frames: &mut [u64]) {
    crate::heap::free_all(frames, FRAME);
}

fn page_bytes(frame: u64) -> &'static mut [u8] {
    unsafe { core::slice::from_raw_parts_mut(frame as *mut u8, PAGE as usize) }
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
    pages: RefCell<Vec<u64>>,
    size: Cell<u64>,
    seals: Cell<u32>,
    file: Cell<Option<usize>>,
    writers: Cell<u32>,
    sums: RefCell<Vec<u64>>,
    dirtied: Cell<u64>,
    scan: Cell<u64>,
    device: Option<Box<dyn core::any::Any>>,
    pinned: Cell<bool>,
    hand: Cell<usize>,
}

struct Files(BTreeMap<usize, Weak<Object>>);

unsafe impl Send for Files {}

static FILES: SpinLock<Files> = SpinLock::new(Files(BTreeMap::new()));

fn frame_of(slot: u64) -> u64 {
    slot & !(PAGE - 1)
}

fn load_page(id: usize, offset: u64, page: &mut [u8]) -> bool {
    crate::vfs::with(|fs| fs.read_at(id, offset, page)).is_some_and(|r| r.is_ok())
}

pub fn caching() -> bool {
    !FILES.lock().0.is_empty()
}

pub fn cached(id: usize) -> Option<Rc<Object>> {
    FILES.lock().0.get(&id).and_then(Weak::upgrade)
}

pub fn file_object(id: usize, size: u64) -> Option<Rc<Object>> {
    let mut files = FILES.lock();
    if let Some(o) = files.0.get(&id).and_then(Weak::upgrade) {
        return Some(o);
    }
    files.0.retain(|_, w| w.strong_count() > 0);
    let o = Rc::new(Object::blank(size, Some(id)));
    files.0.insert(id, Rc::downgrade(&o));
    drop(files);
    crate::vfs::hold(id);
    Some(o)
}

pub fn prune_files(exists: impl Fn(usize) -> bool) {
    let gone: Vec<Rc<Object>> = {
        let mut files = FILES.lock();
        if files.0.is_empty() {
            return;
        }
        let dead: Vec<usize> = files.0.iter().filter(|(id, w)| w.strong_count() == 0 || !exists(**id)).map(|(id, _)| *id).collect();
        dead.iter().filter_map(|id| files.0.remove(id)).filter_map(|w| w.upgrade()).collect()
    };
    for o in gone {
        if let Some(id) = o.file.take() {
            crate::vfs::release(id);
        }
    }
}

pub fn sync_file(id: usize) -> bool {
    cached(id).is_none_or(|o| o.writeback(0, u64::MAX))
}

pub type Store<'a> = &'a mut dyn FnMut(usize, u64, &[u8]) -> bool;

fn mapped_files() -> Vec<Rc<Object>> {
    FILES.lock().0.values().filter_map(Weak::upgrade).collect()
}

pub fn flush_files(pick: impl Fn(usize) -> bool, store: Store) -> bool {
    let mut ok = true;
    for o in mapped_files().iter().filter(|o| o.file().is_some_and(&pick)) {
        let mut budget = usize::MAX;
        ok &= o.write_out(0, u64::MAX, false, &mut budget, store);
    }
    ok
}

pub fn flush_due(budget: usize, pick: impl Fn(usize) -> bool, store: Store) -> bool {
    let now = crate::timer::now();
    let expire = crate::timer::us_to_ticks(EXPIRE_US);
    let mut left = budget;
    for o in mapped_files() {
        let since = o.dirtied.get();
        if since == 0 || now.saturating_sub(since) < expire || !o.file().is_some_and(&pick) {
            continue;
        }
        o.write_out(o.scan.get() * PAGE, u64::MAX, true, &mut left, store);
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
            pages: RefCell::new(Vec::new()),
            size: Cell::new(size),
            seals: Cell::new(0),
            file: Cell::new(file),
            writers: Cell::new(0),
            sums: RefCell::new(Vec::new()),
            dirtied: Cell::new(0),
            scan: Cell::new(0),
            device: None,
            pinned: Cell::new(false),
            hand: Cell::new(0),
        }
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
        o.pages = RefCell::new(pages);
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
        o.pages = RefCell::new(pages);
        o.device = Some(Box::new(c));
        Some(Rc::new(o))
    }

    pub fn base(&self) -> Option<u64> {
        self.device.as_ref()?.downcast_ref::<Contiguous>().map(Contiguous::base)
    }

    pub fn size(&self) -> u64 {
        self.size.get()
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

    pub fn resize(&self, size: u64) {
        if self.device.is_some() {
            return;
        }
        let old = self.size.replace(size);
        if size >= old {
            return;
        }
        self.forget_sums(size, old);
        let end = old.min(self.pages.borrow().len() as u64 * PAGE);
        let mut at = size;
        while at < end {
            let (i, off) = ((at / PAGE) as usize, (at % PAGE) as usize);
            let n = (PAGE as usize - off).min((end - at) as usize);
            let slot = self.pages.borrow()[i];
            if slot & SWAPPED != 0 && off == 0 {
                self.pages.borrow_mut()[i] = 0;
                crate::swap::free(slot >> 12);
            } else if slot & SWAPPED != 0 {
                if let Some(f) = self.frame(i as u64) {
                    page_bytes(f)[off..off + n].fill(0);
                }
            } else if slot != 0 {
                page_bytes(frame_of(slot))[off..off + n].fill(0);
            }
            at += n as u64;
        }
    }

    fn frame(&self, index: u64) -> Option<u64> {
        self.frame_for(index, None)
    }

    fn frame_for(&self, index: u64, current: Option<&mut Mm>) -> Option<u64> {
        if index >= self.size.get().div_ceil(PAGE) {
            return None;
        }
        let i = usize::try_from(index).ok()?;
        let had = self.pages.borrow().get(i).copied().unwrap_or(0);
        if had != 0 && had & SWAPPED == 0 {
            return Some(frame_of(had));
        }
        let f = pageout::frame(current)?;
        if had & SWAPPED != 0 {
            if !crate::swap::read(had >> 12, f) {
                free_frame(f);
                return None;
            }
            self.pages.borrow_mut()[i] = f;
            crate::swap::free(had >> 12);
            return Some(f);
        }
        if let Some(id) = self.file.get()
            && !load_page(id, index * PAGE, page_bytes(f))
        {
            free_frame(f);
            return None;
        }
        let mut pages = self.pages.borrow_mut();
        if pages.len() <= i {
            let more = i + 1 - pages.len();
            if pages.try_reserve(more).is_err() {
                free_frame(f);
                return None;
            }
            pages.resize(i + 1, 0);
        }
        if pages[i] != 0 {
            free_frame(f);
            return Some(frame_of(pages[i]));
        }
        pages[i] = f;
        Some(f)
    }

    fn mark(&self, index: u64) {
        if let Some(slot) = self.pages.borrow_mut().get_mut(index as usize).filter(|s| **s != 0 && **s & SWAPPED == 0) {
            *slot |= DIRTY;
            if self.dirtied.get() == 0 && self.file.get().is_some() {
                self.dirtied.set(crate::timer::now().max(1));
            }
        }
    }

    fn forget_sums(&self, from: u64, to: u64) {
        let mut sums = self.sums.borrow_mut();
        let end = to.div_ceil(PAGE).min(sums.len() as u64);
        for k in from / PAGE..end {
            sums[k as usize] = 0;
        }
    }

    pub fn read(&self, offset: u64, out: &mut [u8]) -> usize {
        let size = self.size.get();
        if offset >= size {
            return 0;
        }
        let n = (out.len() as u64).min(size - offset) as usize;
        let mut done = 0;
        while done < n {
            let at = offset + done as u64;
            let (i, off) = ((at / PAGE) as usize, (at % PAGE) as usize);
            let k = (PAGE as usize - off).min(n - done);
            let slot = self.pages.borrow().get(i).copied().unwrap_or(0);
            let slot = if slot & SWAPPED != 0 { self.frame(i as u64).unwrap_or(0) } else { slot };
            match Some(slot).filter(|&f| f != 0) {
                Some(f) => out[done..done + k].copy_from_slice(&page_bytes(frame_of(f))[off..off + k]),
                None => out[done..done + k].fill(0),
            }
            done += k;
        }
        n
    }

    pub fn write(&self, offset: u64, data: &[u8]) -> bool {
        let Some(end) = offset.checked_add(data.len() as u64).filter(|&e| e <= OBJECT_MAX) else { return false };
        if end > self.size.get() {
            self.size.set(end);
        }
        let mut done = 0;
        while done < data.len() {
            let at = offset + done as u64;
            let off = (at % PAGE) as usize;
            let k = (PAGE as usize - off).min(data.len() - done);
            let Some(f) = self.frame(at / PAGE) else { return false };
            page_bytes(f)[off..off + k].copy_from_slice(&data[done..done + k]);
            done += k;
        }
        true
    }

    fn each_page(&self, offset: u64, len: usize, dirty_only: bool, mut f: impl FnMut(&mut [u8], usize)) {
        let pages = self.pages.borrow();
        let mut done = 0;
        while done < len {
            let at = offset + done as u64;
            let (i, off) = ((at / PAGE) as usize, (at % PAGE) as usize);
            let k = (PAGE as usize - off).min(len - done);
            if let Some(&slot) = pages.get(i).filter(|&&s| s != 0 && s & SWAPPED == 0 && (!dirty_only || s & DIRTY != 0)) {
                f(&mut page_bytes(frame_of(slot))[off..off + k], done);
            }
            done += k;
        }
    }

    pub fn overlay(&self, offset: u64, buf: &mut [u8]) {
        self.each_page(offset, buf.len(), true, |page, at| buf[at..at + page.len()].copy_from_slice(page));
    }

    pub fn wrote(&self, offset: u64, data: &[u8]) {
        let end = offset.saturating_add(data.len() as u64);
        if end > self.size.get() {
            self.size.set(end);
        }
        self.forget_sums(offset, end);
        self.each_page(offset, data.len(), false, |page, at| page.copy_from_slice(&data[at..at + page.len()]));
    }

    pub fn writeback(&self, from: u64, to: u64) -> bool {
        let mut budget = usize::MAX;
        self.write_out(from, to, false, &mut budget, &mut |id, at, data| crate::vfs::with(|fs| fs.store_at(id, at, data)).is_some_and(|r| r.is_ok()))
    }

    fn write_out(&self, from: u64, to: u64, changed: bool, budget: &mut usize, store: Store) -> bool {
        let Some(id) = self.file.get() else { return true };
        let end = to.min(self.size.get());
        let last = end.div_ceil(PAGE);
        let clean = self.writers.get() == 0;
        let mut ok = true;
        let mut index = from / PAGE;
        while index < last && *budget > 0 {
            let (run, same) = {
                let pages = self.pages.borrow();
                let sums = self.sums.borrow();
                let stop = last.min(pages.len() as u64);
                let (mut run, mut same) = (Vec::new(), Vec::new());
                while index < stop && (run.len() as u64) < WRITEBACK_PAGES {
                    let slot = pages[index as usize];
                    let dirty = slot & DIRTY != 0;
                    let want = dirty && !(changed && sums.get(index as usize).is_some_and(|&h| h == page_sum(page_bytes(frame_of(slot)))));
                    if !want && !run.is_empty() {
                        break;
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
                if index >= stop {
                    index = index.max(last);
                }
                (run, same)
            };
            if clean && !same.is_empty() {
                let mut pages = self.pages.borrow_mut();
                for &k in &same {
                    pages[k as usize] &= !DIRTY;
                }
            }
            let Some(&head) = run.first() else { continue };
            let len = (((head + run.len() as u64) * PAGE).min(end) - head * PAGE) as usize;
            let mut buf = Vec::new();
            if buf.try_reserve_exact(run.len() * PAGE as usize).is_err() {
                return false;
            }
            {
                let pages = self.pages.borrow();
                for &k in &run {
                    buf.extend_from_slice(page_bytes(frame_of(pages[k as usize])));
                }
            }
            let wrote = store(id, head * PAGE, &buf[..len]);
            ok &= wrote;
            if !wrote {
                continue;
            }
            let mut sums = self.sums.borrow_mut();
            let need = (head + run.len() as u64) as usize;
            let have = sums.len();
            if have < need && sums.try_reserve(need - have).is_ok() {
                sums.resize(need, 0);
            }
            for (i, &k) in run.iter().enumerate() {
                if let Some(h) = sums.get_mut(k as usize) {
                    *h = page_sum(&buf[i * PAGE as usize..(i + 1) * PAGE as usize]);
                }
            }
            drop(sums);
            if clean {
                let mut pages = self.pages.borrow_mut();
                for &k in &run {
                    pages[k as usize] &= !DIRTY;
                }
            }
        }
        if index < last {
            self.scan.set(index);
        } else {
            self.scan.set(0);
            if to == u64::MAX && ok {
                let dirty = self.pages.borrow().iter().any(|&s| s & DIRTY != 0);
                self.dirtied.set(if dirty { crate::timer::now().max(1) } else { 0 });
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
        self.writeback(0, u64::MAX);
        if let Some(id) = self.file.take() {
            crate::vfs::release(id);
        }
        if self.device.is_some() {
            return;
        }
        let pages = self.pages.get_mut();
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
    fn copy_of(other: &Block) -> Result<Self, String> {
        let mut b = Self::zeroed(other.layout.size() as u64)?;
        b.bytes().copy_from_slice(unsafe { core::slice::from_raw_parts(other.ptr.as_ptr(), other.layout.size()) });
        Ok(b)
    }

    fn len(&self) -> u64 {
        self.layout.size() as u64
    }

    fn zeroed(len: u64) -> Result<Self, String> {
        let layout = usize::try_from(len).ok().and_then(|n| Layout::from_size_align(n, PAGE as usize).ok());
        layout
            .and_then(|l| NonNull::new(unsafe { alloc_zeroed(l) }).map(|ptr| Self { ptr, layout: l }))
            .ok_or_else(|| format!("not enough memory ({} KiB needed)", len.div_ceil(1024)))
    }

    fn addr(&self) -> u64 {
        self.ptr.as_ptr() as u64
    }

    fn bytes(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.layout.size()) }
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        unsafe { dealloc(self.ptr.as_ptr(), self.layout) }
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
    if let Some(f) = unmapped(entry) {
        free_frame(f);
    }
    PAGE
}

fn unmapped(entry: u64) -> Option<u64> {
    if entry & mmu::SW_SWAP != 0 {
        crate::swap::free(pageout::slot_of(entry));
        return None;
    }
    mmu::page_frame(entry).filter(|&f| entry & mmu::SW_OWNED != 0 && (entry & mmu::SW_COW == 0 || pageout::put(f)))
}

fn release(gone: &mut Vec<u64>) -> u64 {
    if gone.is_empty() {
        return 0;
    }
    mmu::flush_tlb();
    let n = gone.len();
    let mut k = 0;
    for i in 0..n {
        if let Some(f) = unmapped(gone[i]) {
            gone[k] = f;
            k += 1;
        }
    }
    free_frames(&mut gone[..k]);
    gone.clear();
    n as u64 * PAGE
}

fn publish() {
    unsafe { core::arch::asm!("dsb ishst", "isb", options(nostack, preserves_flags)) };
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

    fn charged(&self) -> bool {
        self.object.is_none() && self.prot & PROT_WRITE != 0 && !self.noreserve
    }

    fn joins(&self, next: &Vma) -> bool {
        let same = match (&self.object, &next.object) {
            (None, None) => match (&self.file, &next.file) {
                (None, None) => true,
                (Some(a), Some(b)) => a == b && self.offset + self.len == next.offset,
                _ => false,
            },
            (Some(a), Some(b)) => Rc::ptr_eq(&a.0, &b.0) && self.offset + self.len == next.offset,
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
        let (slot, i2, i3) = index(va).ok_or("address outside the app window")?;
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
                l2[i2] = mmu::table_entry(t);
                t
            }
        };
        table(l3)[i3] = entry;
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
        self.each(va, len, |_, e| {
            if *e & (OWNERSHIP | mmu::SW_SWAP) == 0 {
                return;
            }
            if gone.len() == gone.capacity() {
                freed += release(&mut gone);
            }
            let entry = core::mem::take(e);
            if gone.capacity() == 0 {
                mmu::flush_tlb();
                gone.clear();
                freed += drop_entry(entry);
            } else {
                gone.push(entry);
            }
        });
        freed += release(&mut gone);
        self.used -= freed;
    }

    fn mirror(&mut self, from: &Space, va: u64, old: &Block, new: &Block) -> Result<(), String> {
        for at in (0..old.len()).step_by(PAGE as usize) {
            let Some(entry) = from.entry(va + at).filter(|e| mmu::page_frame(*e) == Some(old.addr() + at)) else { continue };
            self.map(va + at, mmu::with_frame(entry, new.addr() + at))?;
            if mmu::page_executable(entry) {
                cache::clean_invalidate((new.addr() + at) as usize, PAGE as usize);
            }
        }
        Ok(())
    }
}

impl Drop for Space {
    fn drop(&mut self) {
        let mut frames = Vec::new();
        for &d in table(self.dir.addr()).iter().take(mmu::USER_SLOTS) {
            let Some(l2) = mmu::next_table(d) else { continue };
            for &e2 in table(l2).iter() {
                let Some(l3) = mmu::next_table(e2) else { continue };
                for &e in table(l3).iter().filter(|&&e| e & (mmu::SW_OWNED | mmu::SW_SWAP) != 0) {
                    match unmapped(e) {
                        Some(f) if frames.try_reserve(1).is_ok() => frames.push(f),
                        Some(f) => free_frame(f),
                        None => {}
                    }
                }
            }
        }
        free_frames(&mut frames);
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
    vmas: Vec<Vma>,
    _image: Block,
    _stack: Block,
    stack_bottom: u64,
    brk_start: u64,
    brk: u64,
    brk_end: u64,
    mmap_at: u64,
    exe: String,
    auxv: Vec<u8>,
    images: Vec<(u64, u64, u64, u32, String)>,
    hold: (u64, u64),
    pin: u64,
    cursor: u64,
    lock_future: bool,
}

pub struct Task {
    regs: Regs,
    tls: u64,
    dir: u64,
    mm: Rc<RefCell<Mm>>,
    tid_address: u64,
    starved: bool,
    step: bool,
    core: usize,
    affinity: u64,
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
    pub fn load(app: &App, file: &[u8], start: &Start, random: [u8; 16], limit: u64) -> Result<Self, String> {
        let mut image = Block::zeroed(app.image_size + app.interp.as_ref().map_or(0, |i| i.image_size))?;
        fill(&mut image, app, file);
        let interp_at = IMAGE_AT + app.image_size;
        if let Some(i) = &app.interp {
            place(&mut image, app.image_size, i);
        }
        let stack = Block::zeroed(app.stack_size)?;
        let mut space = Space::new(limit)?;
        let interp = app.interp.as_ref().map(|i| (app.image_size, &i.segments));
        for (base, segments) in [(0, &app.segments)].into_iter().chain(interp) {
            for s in segments {
                for at in s.pages().step_by(PAGE as usize) {
                    let entry = mmu::user_page(image.addr() + base + at, s.flags & WRITE != 0, s.flags & EXECUTE != 0);
                    space.map(IMAGE_AT + base + at, entry)?;
                }
            }
        }
        let stack_bottom = STACK_TOP - app.stack_size;
        for at in (0..app.stack_size).step_by(PAGE as usize) {
            space.map(stack_bottom + at, mmu::user_page(stack.addr() + at, true, false))?;
        }
        space.used = image.len() + app.stack_size;
        let entry = app.interp.as_ref().map_or(IMAGE_AT + app.entry, |i| interp_at + i.entry);
        let mut regs = Regs::new(entry, STACK_TOP);
        let mut stack = stack;
        let (sp, auxv) = initial_stack(&mut stack, app, start, random, app.interp.as_ref().map_or(0, |_| interp_at))?;
        regs.sp = sp;
        let named = [(IMAGE_AT, &app.segments, start.path)].into_iter().chain(app.interp.as_ref().map(|i| (interp_at, &i.segments, crate::app::LDSO)));
        let images = named.flat_map(|(base, segments, name)| segments.iter().map(move |s| (base + s.pages().start, base + s.pages().end, s.file.start as u64 & !(PAGE - 1), s.flags, String::from(name)))).collect();
        let brk = IMAGE_AT + image.len();
        let dir = space.id();
        let mm = Mm {
            space: core::mem::ManuallyDrop::new(space),
            vmas: Vec::new(),
            _image: image,
            _stack: stack,
            stack_bottom,
            brk_start: brk,
            brk,
            brk_end: brk,
            mmap_at: brk,
            exe: String::from(start.path),
            auxv,
            images,
            hold: (0, 0),
            pin: 0,
            cursor: 0,
            lock_future: false,
        };
        let mm = Rc::new(RefCell::new(mm));
        pageout::track(&mm);
        Ok(Self { regs, tls: 0, dir, mm, tid_address: 0, starved: false, step: false, core: 0, affinity: u64::MAX })
    }

    pub fn resume(&mut self) -> Trap {
        let dir = self.dir;
        self.core = crate::smp::core_id();
        let current = &CURRENT[self.core];
        let fresh = current.load(Ordering::Relaxed) != dir;
        mmu::set_user_window(dir);
        if fresh {
            prepare_el0();
            current.store(dir, Ordering::Release);
        }
        unsafe { set_sysreg!(tpidr_el0, self.tls) };
        let stepping = &STEPPING[crate::smp::core_id()];
        if stepping.load(Ordering::Relaxed) != self.step {
            unsafe {
                set_sysreg!(oslar_el1, 0);
                set_sysreg!(mdscr_el1, if self.step { MDSCR_SS } else { 0 });
            }
            cpu::isb();
            stepping.store(self.step, Ordering::Relaxed);
        }
        self.regs.spsr &= NZCV | if self.step { SPSR_SS } else { 0 };
        let kind = unsafe { exception::enter(&mut self.regs) };
        self.tls = sysreg!(tpidr_el0);
        let ec = self.regs.esr >> 26;
        match kind {
            KIND_IRQ_EL0 => Trap::Irq,
            KIND_SYNC_EL0 if ec == EC_SVC64 => Trap::Svc,
            KIND_SYNC_EL0 if ec == EC_WFX => {
                self.regs.pc += 4;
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
        self.starved = false;
        let (esr, far) = (self.regs.esr, self.regs.far);
        let ec = esr >> 26;
        if kind != KIND_SYNC_EL0 || !matches!(ec, EC_DATA_ABORT | EC_INSTRUCTION_ABORT) || !(FSC_TRANSLATION..=FSC_PERMISSION_END).contains(&(esr & FSC)) {
            return false;
        }
        let write = ec == EC_DATA_ABORT && esr & ISS_WRITE != 0 && esr & ISS_CM == 0;
        let found = self.mm.borrow_mut().fault(far, write, ec == EC_INSTRUCTION_ABORT);
        match found {
            Fault::Done => true,
            Fault::Denied => false,
            Fault::NoMemory if crate::swap::oom(self.memory(), &self.exe()) => true,
            Fault::NoMemory | Fault::OverLimit => {
                self.starved = true;
                false
            }
        }
    }

    pub fn starved(&self) -> bool {
        self.starved
    }

    pub fn fork(&self, stack: u64) -> Result<Task, String> {
        let mm = self.mm.borrow().copy()?;
        let mut regs = self.regs.clone();
        regs.x[0] = 0;
        if stack != 0 {
            regs.sp = stack;
        }
        let dir = mm.space.id();
        regs.spsr &= !SPSR_SS;
        let mm = Rc::new(RefCell::new(mm));
        pageout::track(&mm);
        Ok(Task { regs, tls: self.tls, dir, mm, tid_address: 0, starved: false, step: false, core: self.core, affinity: self.affinity })
    }

    pub fn thread(&self, stack: u64) -> Task {
        let mut regs = self.regs.clone();
        regs.x[0] = 0;
        regs.sp = stack;
        regs.spsr &= !SPSR_SS;
        Task { regs, tls: self.tls, dir: self.dir, mm: self.mm.clone(), tid_address: 0, starved: false, step: false, core: self.core, affinity: self.affinity }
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
        Some(if e & mmu::SW_SHARED != 0 { (mmu::page_frame(e)? + (va & (PAGE - 1))) | SHARED_KEY } else { va })
    }

    pub fn stack_size(&self) -> u64 {
        self.mm.borrow().stack_size()
    }

    pub fn exe(&self) -> String {
        self.mm.borrow().exe.clone()
    }

    pub fn maps(&self) -> String {
        self.mm.borrow().maps()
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

    pub fn brk(&mut self, want: u64) -> u64 {
        self.mm.borrow_mut().brk(want)
    }

    pub fn mmap(&mut self, at: u64, len: u64, prot: u64, flags: u64) -> Result<u64, MapError> {
        self.mm.borrow_mut().mmap(at, len, prot, flags, None)
    }

    pub fn map_object(&mut self, at: u64, len: u64, prot: u64, flags: u64, backing: (Rc<Object>, u64, bool)) -> Result<u64, MapError> {
        self.mm.borrow_mut().mmap(at, len, prot, (flags & !MAP_TYPE) | MAP_SHARED, Some(backing))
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
        for v in mm.vmas.iter_mut().filter(|v| v.va >= at && v.end() <= end && v.object.is_none()) {
            v.offset = offset + (v.va - at);
            v.file = Some(file.clone());
        }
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

impl Mm {
    fn copy(&self) -> Result<Mm, String> {
        let image = Block::copy_of(&self._image)?;
        let stack_copy = Block::copy_of(&self._stack)?;
        let mut space = Space::new(self.space.limit)?;
        space.mirror(&self.space, IMAGE_AT, &self._image, &image)?;
        space.mirror(&self.space, STACK_TOP - stack_copy.len(), &self._stack, &stack_copy)?;
        space.used = image.len() + stack_copy.len();
        let mut vmas = Vec::new();
        vmas.try_reserve(self.vmas.len()).map_err(|_| String::from("not enough memory"))?;
        let mut failed = None;
        for v in &self.vmas {
            self.space.each(v.va, v.len, |va, e| {
                if failed.is_some() || *e & (OWNERSHIP | mmu::SW_SWAP) == 0 {
                    return;
                }
                if *e & mmu::SW_SWAP != 0 {
                    crate::swap::dup(pageout::slot_of(*e));
                } else if *e & mmu::SW_OWNED != 0
                    && let Some(f) = mmu::page_frame(*e)
                {
                    *e = mmu::read_only(*e) | mmu::SW_COW;
                    pageout::share(f);
                }
                let entry = *e;
                if let Err(why) = space.map(va, entry) {
                    drop_entry(entry);
                    failed = Some(why);
                    return;
                }
                space.used += PAGE;
            });
            if let Some(why) = failed {
                mmu::flush_tlb();
                return Err(why);
            }
            vmas.push(v.clone());
        }
        mmu::flush_tlb();
        cache::invalidate_icache();
        Ok(Mm {
            space: core::mem::ManuallyDrop::new(space),
            vmas,
            _image: image,
            _stack: stack_copy,
            stack_bottom: self.stack_bottom,
            brk_start: self.brk_start,
            brk: self.brk,
            brk_end: self.brk_end,
            mmap_at: self.mmap_at,
            exe: self.exe.clone(),
            auxv: self.auxv.clone(),
            images: self.images.clone(),
            hold: (0, 0),
            pin: 0,
            cursor: 0,
            lock_future: self.lock_future,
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
        for v in self.vmas.iter_mut().filter(|v| v.va >= at && v.end() <= end) {
            v.locked = on;
        }
        let mut i = self.vmas.partition_point(|v| v.end() <= at).saturating_sub(1);
        while i + 1 < self.vmas.len() && self.vmas[i].va < end {
            if self.vmas[i].joins(&self.vmas[i + 1]) {
                let next = self.vmas.remove(i + 1);
                self.vmas[i].len += next.len;
            } else {
                i += 1;
            }
        }
        true
    }

    fn in_guard(&self, addr: u64) -> bool {
        (self.stack_bottom - GUARD..self.stack_bottom).contains(&addr)
    }

    fn vma(&self, va: u64) -> Option<usize> {
        let i = self.vmas.partition_point(|v| v.va <= va);
        (i > 0 && va < self.vmas[i - 1].end()).then(|| i - 1)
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

    fn fault(&mut self, va: u64, write: bool, exec: bool) -> Fault {
        let page = va & !(PAGE - 1);
        if let Some(e) = self.space.entry(page).filter(|&e| e != 0) {
            if e & mmu::SW_SWAP != 0 {
                let Some(i) = self.vma(page) else { return Fault::Denied };
                let prot = self.vmas[i].prot;
                if prot & PROT_ALL == 0 || (write && prot & PROT_WRITE == 0) || (exec && prot & PROT_EXEC == 0) {
                    return Fault::Denied;
                }
                return pageout::swap_in(self, page, e, prot);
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
        let object = v.object.as_ref().map(|s| (s.0.clone(), (v.offset + page - v.va) / PAGE));
        let (frame, owner) = match &object {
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
            cache::clean_invalidate(frame as usize, PAGE as usize);
            cache::invalidate_icache();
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
        o.mark((v.offset + page - v.va) / PAGE);
        let entry = entry_like(frame, v.prot, e) | mmu::SW_SHARED;
        if self.space.map(page, entry).is_err() {
            return Fault::Denied;
        }
        mmu::flush_tlb();
        Fault::Done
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
        self._image.len() + self._stack.len()
    }

    fn committed(&self) -> u64 {
        self.vmas.iter().filter(|v| v.charged()).map(|v| v.len).sum()
    }

    fn afford(&self, more: u64) -> bool {
        self.fixed().saturating_add(self.committed()).saturating_add(more) <= self.space.limit.saturating_mul(OVERCOMMIT)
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
            if end > self.stack_bottom - GUARD || !self.range_free(self.brk_end, grow) || !self.afford(grow) {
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

    fn gap(&self, from: u64, hi: u64, len: u64) -> Option<u64> {
        let mut base = from;
        let i = self.vmas.partition_point(|v| v.end() <= base);
        for v in &self.vmas[i..] {
            if base >= hi || base.checked_add(len)? <= v.va {
                break;
            }
            base = base.max(v.end());
        }
        base.checked_add(len).filter(|&end| end <= hi).map(|_| base)
    }

    fn place(&mut self, at: u64, len: u64) -> Option<u64> {
        let hint = at & !(PAGE - 1);
        let ceiling = self.stack_bottom - GUARD;
        if hint < ceiling {
            for start in [self.mmap_at.max(hint).max(self.brk_end), hint.max(self.brk_end)] {
                if let Some(base) = self.gap(start, ceiling, len) {
                    self.mmap_at = base + len;
                    return Some(base);
                }
            }
        }
        self.gap(hint.max(STACK_TOP), USER_END, len).or_else(|| self.gap(STACK_TOP, USER_END, len))
    }

    fn insert(&mut self, vma: Vma) -> Result<(), MapError> {
        self.vmas.try_reserve(1).map_err(|_| MapError::NoMemory)?;
        let i = self.vmas.partition_point(|v| v.va < vma.va);
        self.vmas.insert(i, vma);
        if i + 1 < self.vmas.len() && self.vmas[i].joins(&self.vmas[i + 1]) {
            let next = self.vmas.remove(i + 1);
            self.vmas[i].len += next.len;
        }
        if i > 0 && self.vmas[i - 1].joins(&self.vmas[i]) {
            let this = self.vmas.remove(i);
            self.vmas[i - 1].len += this.len;
        }
        Ok(())
    }

    fn split(&mut self, at: u64) -> Result<(), MapError> {
        let Some(i) = self.vma(at) else { return Ok(()) };
        if self.vmas[i].va == at {
            return Ok(());
        }
        self.vmas.try_reserve(1).map_err(|_| MapError::NoMemory)?;
        let mut tail = self.vmas[i].clone();
        let cut = at - tail.va;
        tail.va = at;
        tail.len -= cut;
        tail.offset += cut;
        self.vmas[i].len = cut;
        self.vmas.insert(i + 1, tail);
        Ok(())
    }

    fn carve(&mut self, base: u64, len: u64) {
        let end = base + len;
        let _ = self.split(base);
        let _ = self.split(end);
        self.vmas.retain(|v| v.end() <= base || v.va >= end);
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
        self.carve(base, len);
    }

    fn file_spans(&self, base: u64, len: u64) -> Vec<(Rc<Object>, u64, u64)> {
        let end = base.saturating_add(len);
        let i = self.vmas.partition_point(|v| v.end() <= base);
        self.vmas[i..]
            .iter()
            .take_while(|v| v.va < end)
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
        if prot & PROT_EXEC != 0 && prot & PROT_WRITE != 0 {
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
        if object.is_some() && (prot & PROT_EXEC != 0 || (prot & PROT_WRITE != 0 && !writable)) {
            return Err(MapError::Access);
        }
        let vma = Vma { va: 0, len, prot, noreserve: flags & MAP_NORESERVE != 0, writable, object: object.map(|o| Share::new(o, writable)), offset, file: None, locked: self.lock_future };
        if vma.charged() && !self.afford(len) {
            return Err(MapError::NoMemory);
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
                if v.object.is_some() && (prot & PROT_EXEC != 0 || (prot & PROT_WRITE != 0 && !v.writable)) {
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
        if prot & PROT_EXEC != 0 && prot & PROT_WRITE != 0 {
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
        if extra > 0 && !self.afford(extra) {
            return Err(MapError::NoMemory);
        }
        self.split(at)?;
        self.split(end)?;
        for v in self.vmas.iter_mut().filter(|v| v.va >= at && v.end() <= end) {
            v.prot = prot;
        }
        let mut i = self.vmas.partition_point(|v| v.end() <= at).saturating_sub(1);
        while i + 1 < self.vmas.len() && self.vmas[i].va < end {
            if self.vmas[i].joins(&self.vmas[i + 1]) {
                let next = self.vmas.remove(i + 1);
                self.vmas[i].len += next.len;
            } else {
                i += 1;
            }
        }
        let executable = prot & PROT_EXEC != 0;
        self.space.each(at, len, |_, e| {
            let Some(frame) = mmu::page_frame(*e) else { return };
            if executable {
                cache::clean_invalidate(frame as usize, PAGE as usize);
            }
            let keep = if (*e & mmu::SW_SHARED != 0 && !mmu::page_writable(*e)) || *e & mmu::SW_COW != 0 { prot & !PROT_WRITE } else { prot };
            *e = entry_like(frame, keep, *e) | (*e & SOFT);
        });
        mmu::flush_tlb();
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
        let Some(i) = self.vma(at).filter(|&i| self.vmas[i].end() >= end) else {
            if (at..end).step_by(PAGE as usize).all(|va| self.space.mapped(va).is_some()) {
                return if new == old { Ok(at) } else { Err(MapError::NoMemory) };
            }
            return Err(MapError::Fault);
        };
        let v = self.vmas[i].clone();
        let grow = new.saturating_sub(old);
        if v.charged() && grow > 0 && !self.afford(grow) {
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
        let mut page = va & !(PAGE - 1);
        while page < end {
            let e = self.space.entry(page).unwrap_or(0);
            if e & mmu::SW_SHARED != 0 && !mmu::page_writable(e) && !matches!(self.upgrade(page, e, true, false), Fault::Done) {
                return false;
            }
            page += PAGE;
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
        out.push(Region { start: self.stack_bottom, end: STACK_TOP, prot: PROT_READ | PROT_WRITE, kept: Kept::Private, name: String::new(), offset: 0 });
        for v in &self.vmas {
            let (kept, name) = match &v.object {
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
            out.copy_from_slice(page_bytes(frame));
            return out.iter().any(|&b| b != 0);
        }
        let Some(i) = self.vma(va) else { return false };
        let v = &self.vmas[i];
        let Some(Share(o, _)) = &v.object else { return false };
        out.fill(0);
        o.read(v.offset + va - v.va, out) > 0 && out.iter().any(|&b| b != 0)
    }

    fn maps(&self) -> String {
        let mut out = String::new();
        let line = |out: &mut String, start: u64, end: u64, prot: u64, shared: bool, offset: u64, name: &str| {
            let r = if prot & PROT_READ != 0 { 'r' } else { '-' };
            let w = if prot & PROT_WRITE != 0 { 'w' } else { '-' };
            let x = if prot & PROT_EXEC != 0 { 'x' } else { '-' };
            let s = if shared { 's' } else { 'p' };
            let _ = writeln!(out, "{start:08x}-{end:08x} {r}{w}{x}{s} {offset:08x} 00:00 0{}{name}", if name.is_empty() { "" } else { "          " });
        };
        let prot_of = |e: u64| {
            if !mmu::page_readable(e) {
                0
            } else {
                PROT_READ | if mmu::page_writable(e) { PROT_WRITE } else { 0 } | if mmu::page_executable(e) { PROT_EXEC } else { 0 }
            }
        };
        let image_end = IMAGE_AT + self._image.len();
        let mut run: Option<(u64, u64)> = None;
        for va in (IMAGE_AT..image_end).step_by(PAGE as usize) {
            let prot = self.space.entry(va).filter(|&e| e != 0).map_or(0, prot_of);
            match run {
                Some((start, p)) if p != prot => {
                    line(&mut out, start, va, p, false, start - IMAGE_AT, &self.exe);
                    run = Some((va, prot));
                }
                None => run = Some((va, prot)),
                _ => {}
            }
        }
        if let Some((start, p)) = run {
            line(&mut out, start, image_end, p, false, start - IMAGE_AT, &self.exe);
        }
        let mut stack = false;
        for v in &self.vmas {
            if !stack && v.va >= STACK_TOP {
                line(&mut out, self.stack_bottom, STACK_TOP, PROT_READ | PROT_WRITE, false, 0, "[stack]");
                stack = true;
            }
            let name = match (&v.object, &v.file) {
                (Some(s), _) => s.0.name(),
                (None, Some(f)) => String::from(&**f),
                (None, None) if v.va >= self.brk_start && v.end() <= self.brk_end => String::from("[heap]"),
                (None, None) => String::new(),
            };
            line(&mut out, v.va, v.end(), v.prot, v.object.is_some(), v.offset, &name);
        }
        if !stack {
            line(&mut out, self.stack_bottom, STACK_TOP, PROT_READ | PROT_WRITE, false, 0, "[stack]");
        }
        out
    }
}

fn initial_stack(stack: &mut Block, app: &App, start: &Start, random: [u8; 16], base: u64) -> Result<(u64, Vec<u8>), String> {
    let hwcap = crate::cpu::hwcap();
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
        (AT_HWCAP2, hwcap.1),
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
    let mut env_at = Vec::new();
    for var in start.env {
        env_at.push(strings.len() as u64);
        strings.extend_from_slice(var.as_bytes());
        strings.push(0);
    }
    let execfn = strings.len() as u64;
    strings.extend_from_slice(start.path.as_bytes());
    strings.push(0);
    let random_at = strings.len().next_multiple_of(8) as u64;
    let words = 3 + argv_at.len() + env_at.len() + 2 * (auxv.len() + 3);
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
    for (key, value) in auxv {
        image.extend_from_slice(&key.to_le_bytes());
        image.extend_from_slice(&value.to_le_bytes());
    }
    image.extend_from_slice(&AT_RANDOM.to_le_bytes());
    image.extend_from_slice(&(strings_va + random_at).to_le_bytes());
    image.extend_from_slice(&AT_EXECFN.to_le_bytes());
    image.extend_from_slice(&(strings_va + execfn).to_le_bytes());
    image.extend_from_slice(&AT_NULL.to_le_bytes());
    image.extend_from_slice(&0u64.to_le_bytes());
    let mut vector_bytes = Vec::new();
    vector_bytes.try_reserve(image.len() - vector).map_err(|_| String::from("not enough memory"))?;
    vector_bytes.extend_from_slice(&image[vector..]);
    image.resize(total as usize, 0);
    image[strings_at..strings_at + strings.len()].copy_from_slice(&strings);
    image[strings_at + random_at as usize..][..16].copy_from_slice(&random);
    let mut done = 0;
    for chunk in (at..STACK_TOP).step_by(PAGE as usize) {
        let n = ((STACK_TOP - chunk) as usize).min(image.len() - done);
        let offset = (chunk - base) as usize;
        stack.bytes()[offset..offset + n].copy_from_slice(&image[done..done + n]);
        done += n;
    }
    cache::clean_invalidate((stack.addr() + (at - base)) as usize, (size - (at - base)) as usize);
    let sp = STACK_TOP - total;
    Ok((sp, vector_bytes))
}

pub fn window(core: usize) -> u64 {
    CURRENT[core].load(Ordering::Acquire)
}

pub fn release_window(dir: u64) {
    let current = &CURRENT[crate::smp::core_id()];
    if current.load(Ordering::Relaxed) == dir {
        mmu::set_user_window(0);
        current.store(0, Ordering::Release);
    }
}

impl Drop for Mm {
    fn drop(&mut self) {
        let dir = self.space.id();
        release_window(dir);
        if crate::smp::release(dir) {
            unsafe { core::mem::ManuallyDrop::drop(&mut self.space) };
        }
    }
}

fn fill(image: &mut Block, app: &App, file: &[u8]) {
    let bytes = image.bytes();
    for s in &app.segments {
        bytes[s.at as usize..][..s.file.len()].copy_from_slice(&file[s.file.clone()]);
    }
    for r in app.relocs() {
        let at = r.at() as usize;
        let value = match r {
            Reloc::Add(_) => u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap()).wrapping_add(IMAGE_AT),
            Reloc::Set(_, addend) => addend.wrapping_add(IMAGE_AT),
        };
        bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }
    for s in app.segments.iter().filter(|s| s.flags & EXECUTE != 0) {
        cache::clean_invalidate((image.addr() + s.at) as usize, s.size as usize);
    }
    cache::invalidate_icache();
}

fn place(image: &mut Block, base: u64, interp: &Interp) {
    let bytes = image.bytes();
    for s in &interp.segments {
        bytes[(base + s.at) as usize..][..s.file.len()].copy_from_slice(&interp.file[s.file.clone()]);
    }
    for s in interp.segments.iter().filter(|s| s.flags & EXECUTE != 0) {
        cache::clean_invalidate((image.addr() + base + s.at) as usize, s.size as usize);
    }
    cache::invalidate_icache();
}

fn prepare_el0() {
    let sctlr = sysreg!(sctlr_el1) & !(SCTLR_UMA | SCTLR_NTWI | SCTLR_NTWE);
    unsafe {
        set_sysreg!(sctlr_el1, sctlr | SCTLR_SA0 | SCTLR_DZE | SCTLR_UCT | SCTLR_UCI);
        set_sysreg!(cntkctl_el1, 0);
        set_sysreg!(tpidrro_el0, 0);
    }
    cpu::isb();
}
