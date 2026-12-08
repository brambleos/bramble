use alloc::alloc::{alloc_zeroed, dealloc};
use alloc::format;
use alloc::string::String;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::alloc::Layout;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::app::{App, EXECUTE, WRITE};
use crate::cpu::{self, set_sysreg, sysreg};
use crate::exception::{self, KIND_IRQ_EL0, KIND_SYNC_EL0, Regs};
use crate::{cache, mmu};

pub const PAGE: u64 = 4096;
pub const IMAGE_AT: u64 = mmu::USER_BASE + 0x1_0000;
pub const LIMIT_CAP: u64 = 256 << 20;
pub const MIN_LIMIT: u64 = 1 << 20;
pub const STACK_TOP: u64 = mmu::USER_BASE + mmu::USER_SIZE;
const GUARD: u64 = 64 << 10;
static CURRENT: [AtomicU64; crate::smp::MAX_CORES] = [const { AtomicU64::new(0) }; crate::smp::MAX_CORES];
const ENTRIES: usize = 512;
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
const PROT_WRITE: u64 = 2;
const PROT_EXEC: u64 = 4;
const MAP_FIXED: u64 = 0x10;
const MAP_FIXED_NOREPLACE: u64 = 0x100000;
const MAP_ANONYMOUS: u64 = 0x20;
const EC_SVC64: u64 = 0x15;

const SCTLR_SA0: u64 = 1 << 4;
const SCTLR_UMA: u64 = 1 << 9;
const SCTLR_DZE: u64 = 1 << 14;
const SCTLR_UCT: u64 = 1 << 15;
const SCTLR_NTWI: u64 = 1 << 16;
const SCTLR_NTWE: u64 = 1 << 18;
const SCTLR_UCI: u64 = 1 << 26;

pub enum MapError {
    Access,
    Invalid,
    NoMemory,
    Exists,
}

pub enum Trap {
    Irq,
    Svc,
    Fault(u64),
}

struct Block {
    ptr: NonNull<u8>,
    layout: Layout,
}

struct Area {
    va: u64,
    len: u64,
    live: u64,
    _block: Block,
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

fn index(va: u64) -> Option<(usize, usize)> {
    let offset = va.checked_sub(mmu::USER_BASE).filter(|&o| o < mmu::USER_SIZE)?;
    Some(((offset >> 21) as usize % ENTRIES, (offset >> 12) as usize % ENTRIES))
}

struct Space {
    l2: Block,
    l3: Vec<Block>,
    areas: Vec<Area>,
    used: u64,
    limit: u64,
}

impl Space {
    fn new(limit: u64) -> Result<Self, String> {
        Ok(Self { l2: Block::zeroed(PAGE)?, l3: Vec::new(), areas: Vec::new(), used: 0, limit })
    }

    fn charge(&mut self, len: u64) -> Result<(), String> {
        match self.used.checked_add(len) {
            Some(total) if total <= self.limit => {
                self.used = total;
                Ok(())
            }
            _ => Err(String::from("no memory left")),
        }
    }

    fn add(&mut self, va: u64, len: u64, writable: bool, executable: bool) -> Result<(), String> {
        if len == 0 || !va.is_multiple_of(PAGE) || !len.is_multiple_of(PAGE) {
            return Err(String::from("an unaligned mapping"));
        }
        self.areas.try_reserve(1).map_err(|_| String::from("not enough memory"))?;
        self.charge(len)?;
        let block = match Block::zeroed(len) {
            Ok(block) => block,
            Err(e) => {
                self.used -= len;
                return Err(e);
            }
        };
        for at in (0..len).step_by(PAGE as usize) {
            if let Err(e) = self.map(va + at, mmu::user_page(block.addr() + at, writable, executable)) {
                self.clear(va, at);
                mmu::flush_tlb();
                self.used -= len;
                return Err(e);
            }
        }
        self.areas.push(Area { va, len, live: len / PAGE, _block: block });
        Ok(())
    }

    fn clear(&mut self, va: u64, len: u64) {
        for at in (va..va + len).step_by(PAGE as usize) {
            if let Some((i2, i3)) = index(at)
                && let Some(l3) = mmu::next_table(table(self.l2.addr())[i2])
            {
                table(l3)[i3] = 0;
            }
        }
    }

    fn unmap(&mut self, va: u64, len: u64) {
        let mut cleared = false;
        for at in (va..va + len).step_by(PAGE as usize) {
            if self.mapped(at).is_none() {
                continue;
            }
            let Some(i) = self.areas.iter().position(|a| at >= a.va && at - a.va < a.len) else { continue };
            self.areas[i].live -= 1;
            self.clear(at, PAGE);
            cleared = true;
        }
        if !cleared {
            return;
        }
        mmu::flush_tlb();
        let mut freed = 0;
        self.areas.retain(|a| {
            if a.live == 0 {
                freed += a.len;
            }
            a.live != 0
        });
        self.used -= freed;
    }

    fn mapped(&self, va: u64) -> Option<(u64, bool, bool)> {
        let entry = self.entry(va)?;
        Some((mmu::page_frame(entry)?, mmu::page_writable(entry), mmu::page_executable(entry)))
    }

    fn remap(&mut self, va: u64, writable: bool, executable: bool) -> bool {
        let Some((frame, _, _)) = self.mapped(va) else { return false };
        let entry = mmu::user_page(frame, writable, executable);
        match index(va) {
            Some((i2, i3)) => {
                let l3 = mmu::next_table(table(self.l2.addr())[i2]).unwrap();
                table(l3)[i3] = entry;
                true
            }
            None => false,
        }
    }

    fn map(&mut self, va: u64, entry: u64) -> Result<(), String> {
        let (i2, i3) = index(va).ok_or("address outside the app window")?;
        let l2 = table(self.l2.addr());
        let l3 = match mmu::next_table(l2[i2]) {
            Some(t) => t,
            None => {
                let t = Block::zeroed(PAGE)?;
                self.l3.try_reserve(1).map_err(|_| String::from("not enough memory"))?;
                l2[i2] = mmu::table_entry(t.addr());
                self.l3.push(t);
                mmu::next_table(l2[i2]).unwrap()
            }
        };
        table(l3)[i3] = entry;
        Ok(())
    }

    fn entry(&self, va: u64) -> Option<u64> {
        let (i2, i3) = index(va)?;
        let l3 = mmu::next_table(table(self.l2.addr())[i2])?;
        Some(table(l3)[i3])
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

pub struct Start<'a> {
    pub argv: &'a [String],
    pub env: &'a [String],
    pub path: &'a str,
    pub uid: u32,
    pub gid: u32,
}

struct Mm {
    space: core::mem::ManuallyDrop<Space>,
    _image: Block,
    _stack: Block,
    stack_bottom: u64,
    brk_start: u64,
    brk: u64,
    brk_end: u64,
    mmap_at: u64,
}

pub struct Task {
    regs: Regs,
    tls: u64,
    l2: u64,
    mm: Rc<RefCell<Mm>>,
    tid_address: u64,
}

impl Task {
    pub fn load(app: &App, file: &[u8], start: &Start, random: [u8; 16], limit: u64) -> Result<Self, String> {
        let mut image = Block::zeroed(app.image_size)?;
        fill(&mut image, app, file);
        let stack = Block::zeroed(app.stack_size)?;
        let mut space = Space::new(limit)?;
        for s in &app.segments {
            for at in s.pages().step_by(PAGE as usize) {
                let entry = mmu::user_page(image.addr() + at, s.flags & WRITE != 0, s.flags & EXECUTE != 0);
                space.map(IMAGE_AT + at, entry)?;
            }
        }
        let stack_bottom = STACK_TOP - app.stack_size;
        for at in (0..app.stack_size).step_by(PAGE as usize) {
            space.map(stack_bottom + at, mmu::user_page(stack.addr() + at, true, false))?;
        }
        space.used = app.image_size + app.stack_size;
        let mut regs = Regs::new(IMAGE_AT + app.entry, STACK_TOP);
        let mut stack = stack;
        regs.sp = initial_stack(&mut stack, app, start, random)?;
        let brk = IMAGE_AT + app.image_size;
        let l2 = space.l2.addr();
        let mm = Mm {
            space: core::mem::ManuallyDrop::new(space),
            _image: image,
            _stack: stack,
            stack_bottom,
            brk_start: brk,
            brk,
            brk_end: brk,
            mmap_at: brk,
        };
        Ok(Self { regs, tls: 0, l2, mm: Rc::new(RefCell::new(mm)), tid_address: 0 })
    }

    pub fn resume(&mut self) -> Trap {
        let l2 = self.l2;
        let current = &CURRENT[crate::smp::core_id()];
        if current.load(Ordering::Relaxed) != l2 {
            mmu::set_user_window(Some(l2));
            prepare_el0();
            current.store(l2, Ordering::Release);
        }
        unsafe { set_sysreg!(tpidr_el0, self.tls) };
        self.regs.spsr &= NZCV;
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

    pub fn fork(&self, stack: u64) -> Result<Task, String> {
        let mm = self.mm.borrow().copy()?;
        let mut regs = self.regs.clone();
        regs.x[0] = 0;
        if stack != 0 {
            regs.sp = stack;
        }
        let l2 = mm.space.l2.addr();
        Ok(Task { regs, tls: self.tls, l2, mm: Rc::new(RefCell::new(mm)), tid_address: 0 })
    }

    pub fn thread(&self, stack: u64) -> Task {
        let mut regs = self.regs.clone();
        regs.x[0] = 0;
        regs.sp = stack;
        Task { regs, tls: self.tls, l2: self.l2, mm: self.mm.clone(), tid_address: 0 }
    }

    pub fn shares_memory(&self, other: &Task) -> bool {
        Rc::ptr_eq(&self.mm, &other.mm)
    }

    pub fn memory(&self) -> u64 {
        self.mm.borrow().space.used
    }

    pub fn space_id(&self) -> u64 {
        self.l2
    }

    pub fn regs(&mut self) -> &mut Regs {
        &mut self.regs
    }

    pub fn in_guard(&self, addr: u64) -> bool {
        self.mm.borrow().in_guard(addr)
    }

    pub fn read(&self, va: u64, len: u64) -> Option<Vec<u8>> {
        self.mm.borrow().read(va, len)
    }

    pub fn write(&mut self, va: u64, data: &[u8]) -> bool {
        self.mm.borrow_mut().write(va, data)
    }

    pub fn stack_size(&self) -> u64 {
        self.mm.borrow().stack_size()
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
        self.mm.borrow_mut().mmap(at, len, prot, flags)
    }

    pub fn munmap(&mut self, at: u64, len: u64) -> Result<(), MapError> {
        self.mm.borrow_mut().munmap(at, len)
    }

    pub fn mprotect(&mut self, at: u64, len: u64, prot: u64) -> Result<(), MapError> {
        self.mm.borrow_mut().mprotect(at, len, prot)
    }

    pub fn mremap(&mut self) -> Result<u64, MapError> {
        self.mm.borrow_mut().mremap()
    }
}

impl Mm {
    fn copy(&self) -> Result<Mm, String> {
        let image = Block::copy_of(&self._image)?;
        let stack_copy = Block::copy_of(&self._stack)?;
        let mut space = Space::new(self.space.limit)?;
        space.mirror(&self.space, IMAGE_AT, &self._image, &image)?;
        space.mirror(&self.space, STACK_TOP - stack_copy.len(), &self._stack, &stack_copy)?;
        space.areas.try_reserve(self.space.areas.len()).map_err(|_| String::from("not enough memory"))?;
        for a in &self.space.areas {
            let block = Block::copy_of(&a._block)?;
            space.mirror(&self.space, a.va, &a._block, &block)?;
            space.areas.push(Area { va: a.va, len: a.len, live: a.live, _block: block });
        }
        space.used = self.space.used;
        cache::invalidate_icache();
        Ok(Mm {
            space: core::mem::ManuallyDrop::new(space),
            _image: image,
            _stack: stack_copy,
            stack_bottom: self.stack_bottom,
            brk_start: self.brk_start,
            brk: self.brk,
            brk_end: self.brk_end,
            mmap_at: self.mmap_at,
        })
    }

    fn in_guard(&self, addr: u64) -> bool {
        (self.stack_bottom - GUARD..self.stack_bottom).contains(&addr)
    }

    fn read(&self, va: u64, len: u64) -> Option<Vec<u8>> {
        if !self.walk(va, len, false, |_, _| {}) {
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
        if !self.walk(va, len, true, |_, _| {}) {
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

    fn brk(&mut self, want: u64) -> u64 {
        if want < self.brk_start {
            return self.brk;
        }
        let Some(end) = want.checked_next_multiple_of(PAGE) else { return self.brk };
        if end < self.brk_end {
            self.space.unmap(end, self.brk_end - end);
        } else if end > self.brk_end
            && (end > self.stack_bottom - GUARD
                || !self.range_free(self.brk_end, end - self.brk_end)
                || self.space.add(self.brk_end, end - self.brk_end, true, false).is_err())
        {
            return self.brk;
        }
        self.brk = want;
        self.brk_end = end;
        self.brk
    }

    fn range_free(&self, base: u64, len: u64) -> bool {
        (base..base + len).step_by(PAGE as usize).all(|at| self.space.entry(at).is_none_or(|e| mmu::page_frame(e).is_none()))
    }

    fn window(&self, at: u64, len: u64) -> Result<(u64, u64), MapError> {
        if !at.is_multiple_of(PAGE) || len == 0 {
            return Err(MapError::Invalid);
        }
        let len = len.checked_next_multiple_of(PAGE).ok_or(MapError::NoMemory)?;
        let end = at.checked_add(len).ok_or(MapError::NoMemory)?;
        if at < self.brk_end || end > self.stack_bottom - GUARD {
            return Err(MapError::NoMemory);
        }
        Ok((at, len))
    }

    fn mmap(&mut self, at: u64, len: u64, prot: u64, flags: u64) -> Result<u64, MapError> {
        if prot & PROT_EXEC != 0 && prot & PROT_WRITE != 0 {
            return Err(MapError::Access);
        }
        if flags & MAP_ANONYMOUS == 0 || len == 0 {
            return Err(MapError::Invalid);
        }
        let writable = prot & PROT_WRITE != 0;
        let executable = prot & PROT_EXEC != 0;
        if flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0 {
            let (base, len) = self.window(at, len)?;
            if !self.range_free(base, len) {
                if flags & MAP_FIXED_NOREPLACE != 0 {
                    return Err(MapError::Exists);
                }
                self.space.unmap(base, len);
            }
            return self.space.add(base, len, writable, executable).map(|_| base).map_err(|_| MapError::NoMemory);
        }
        let len = len.checked_next_multiple_of(PAGE).ok_or(MapError::NoMemory)?;
        let ceiling = self.stack_bottom - GUARD;
        let hint = (at & !(PAGE - 1)).max(self.brk_end);
        for start in [self.mmap_at.max(hint), hint] {
            let mut base = start;
            while base.checked_add(len).is_some_and(|end| end <= ceiling) {
                if self.range_free(base, len) {
                    if self.space.add(base, len, writable, executable).is_err() {
                        return Err(MapError::NoMemory);
                    }
                    self.mmap_at = base + len;
                    return Ok(base);
                }
                base += PAGE;
            }
        }
        Err(MapError::NoMemory)
    }

    fn munmap(&mut self, at: u64, len: u64) -> Result<(), MapError> {
        let (base, len) = self.window(at, len)?;
        self.space.unmap(base, len);
        Ok(())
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
        if (at..end).step_by(PAGE as usize).any(|va| self.space.mapped(va).is_none()) {
            return Err(MapError::NoMemory);
        }
        let writable = prot & PROT_WRITE != 0;
        let executable = prot & PROT_EXEC != 0;
        for va in (at..end).step_by(PAGE as usize) {
            if executable && let Some((frame, _, _)) = self.space.mapped(va) {
                cache::clean_invalidate(frame as usize, PAGE as usize);
            }
            self.space.remap(va, writable, executable);
        }
        mmu::flush_tlb();
        if executable {
            cache::invalidate_icache();
        }
        Ok(())
    }

    fn mremap(&mut self) -> Result<u64, MapError> {
        Err(MapError::NoMemory)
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
}

fn initial_stack(stack: &mut Block, app: &App, start: &Start, random: [u8; 16]) -> Result<u64, String> {
    let hwcap = crate::cpu::hwcap();
    let auxv = [
        (AT_PHDR, IMAGE_AT + app.phdr),
        (AT_PHENT, PHENT),
        (AT_PHNUM, app.phnum as u64),
        (AT_PAGESZ, PAGE),
        (AT_BASE, 0),
        (AT_FLAGS, 0),
        (AT_ENTRY, IMAGE_AT + app.entry),
        (AT_UID, start.uid as u64),
        (AT_EUID, start.uid as u64),
        (AT_GID, start.gid as u64),
        (AT_EGID, start.gid as u64),
        (AT_HWCAP, hwcap.0),
        (AT_HWCAP2, hwcap.1),
        (AT_CLKTCK, 100),
        (AT_SECURE, 0),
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
    Ok(sp)
}

pub fn window(core: usize) -> u64 {
    CURRENT[core].load(Ordering::Acquire)
}

pub fn release_window(l2: u64) {
    let current = &CURRENT[crate::smp::core_id()];
    if current.load(Ordering::Relaxed) == l2 {
        mmu::set_user_window(None);
        current.store(0, Ordering::Release);
    }
}

impl Drop for Mm {
    fn drop(&mut self) {
        let l2 = self.space.l2.addr();
        release_window(l2);
        if crate::smp::release(l2) {
            unsafe { core::mem::ManuallyDrop::drop(&mut self.space) };
        }
    }
}

fn fill(image: &mut Block, app: &App, file: &[u8]) {
    let bytes = image.bytes();
    for s in &app.segments {
        bytes[s.at as usize..][..s.file.len()].copy_from_slice(&file[s.file.clone()]);
    }
    for at in app.relocs().map(|r| r as usize) {
        let value = u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap()).wrapping_add(IMAGE_AT);
        bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }
    for s in app.segments.iter().filter(|s| s.flags & EXECUTE != 0) {
        cache::clean_invalidate((image.addr() + s.at) as usize, s.size as usize);
    }
    cache::invalidate_icache();
}

fn prepare_el0() {
    let sctlr = sysreg!(sctlr_el1) & !(SCTLR_UMA | SCTLR_UCI | SCTLR_NTWI | SCTLR_NTWE);
    unsafe {
        set_sysreg!(sctlr_el1, sctlr | SCTLR_SA0 | SCTLR_DZE | SCTLR_UCT);
        set_sysreg!(cntkctl_el1, 0);
        set_sysreg!(tpidrro_el0, 0);
    }
    cpu::isb();
}
