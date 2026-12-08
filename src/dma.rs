use core::ptr::{copy_nonoverlapping, read_volatile, write_bytes, write_volatile};

use crate::sync::SpinLock;

pub const POOL_SIZE: u64 = 2 << 20;

struct Pool {
    next: usize,
    end: usize,
}

static POOL: SpinLock<Pool> = SpinLock::new(Pool { next: 0, end: 0 });

pub fn pool_range() -> (u64, u64) {
    let start = crate::mmu::kernel_block() + crate::mmu::KERNEL_SPAN;
    (start, start + POOL_SIZE)
}

pub fn init() {
    let (start, end) = pool_range();
    let mut pool = POOL.lock();
    pool.next = start as usize;
    pool.end = end as usize;
}

pub fn usage() -> (usize, usize) {
    let (start, end) = pool_range();
    let pool = POOL.lock();
    (pool.next.saturating_sub(start as usize), (end - start) as usize)
}

pub fn alloc(size: usize, align: usize) -> Option<usize> {
    let mut pool = POOL.lock();
    let start = pool.next.next_multiple_of(align.max(64));
    let end = start.checked_add(size)?;
    if pool.next == 0 || end > pool.end {
        return None;
    }
    pool.next = end;
    unsafe { write_bytes(start as *mut u8, 0, size) };
    Some(start)
}

#[inline(always)]
pub fn read32(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

#[inline(always)]
pub fn write32(addr: usize, value: u32) {
    unsafe { write_volatile(addr as *mut u32, value) }
}

#[cfg_attr(feature = "pi3", allow(dead_code))]
#[inline(always)]
pub fn read64(addr: usize) -> u64 {
    read32(addr) as u64 | (read32(addr + 4) as u64) << 32
}

#[cfg_attr(feature = "pi3", allow(dead_code))]
#[inline(always)]
pub fn write64(addr: usize, value: u64) {
    write32(addr, value as u32);
    write32(addr + 4, (value >> 32) as u32);
}

#[cfg_attr(feature = "pi3", allow(dead_code))]
pub fn zero(addr: usize, len: usize) {
    unsafe { write_bytes(addr as *mut u8, 0, len) };
}

pub fn copy_in(addr: usize, data: &[u8]) {
    unsafe { copy_nonoverlapping(data.as_ptr(), addr as *mut u8, data.len()) };
    publish();
}

pub fn copy_out(addr: usize, out: &mut [u8]) {
    publish();
    unsafe { copy_nonoverlapping(addr as *const u8, out.as_mut_ptr(), out.len()) };
}

#[inline(always)]
pub fn publish() {
    unsafe { core::arch::asm!("dsb sy", options(nostack, preserves_flags)) };
}
