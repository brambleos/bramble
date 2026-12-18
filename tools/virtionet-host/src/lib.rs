//! Host tests for the virtio-net driver (`src/net/virtio.rs`) and its PCI
//! front end (`src/net/virtio_pci.rs`). The kernel sources are pulled in by
//! path and run against a fake config space, fake BAR arrays and a
//! deterministic DMA pool, so the register sequences the driver produces
//! can be checked without the kernel.
//!
//! Run: `~/.cargo/bin/cargo test` in this directory.

#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]

extern crate alloc;

#[path = "../../../src/pci.rs"]
mod pci;

/// The virt board's MMIO window does not exist on a host, so this one
/// reads zero: probe() finds no magic number and registers nothing.
pub mod mmio {
    #[derive(Clone, Copy)]
    pub struct Mmio {
        base: usize,
    }

    impl Mmio {
        pub const unsafe fn new(base: usize) -> Self {
            Self { base }
        }

        pub fn read(&self, _offset: usize) -> u32 {
            0
        }

        pub fn write(&self, _offset: usize, _value: u32) {}
    }
}

/// A DMA pool handing out real host memory: the driver's rings and buffers
/// live here, and the fake device reads and writes them through the very
/// addresses the driver programmed into the registers. Sizes are rounded to
/// whole pages, like the kernel pool, so the bases are predictable.
///
/// The arena is thread-local in the test build: every test thread starts it
/// at 0x1_0000_0000 and `reset()` puts it back, so tests that assert absolute
/// addresses stay deterministic no matter which other test runs when.
pub mod dma {
    pub fn read32(addr: usize) -> u32 {
        unsafe { (addr as *const u32).read_volatile() }
    }

    pub fn write16(addr: usize, value: u16) {
        unsafe { (addr as *mut u16).write_volatile(value) };
    }

    pub fn write32(addr: usize, value: u32) {
        unsafe { (addr as *mut u32).write_volatile(value) }
    }

    pub fn read64(addr: usize) -> u64 {
        unsafe { (addr as *const u64).read_volatile() }
    }

    pub fn write64(addr: usize, value: u64) {
        unsafe { (addr as *mut u64).write_volatile(value) }
    }

    pub fn zero(addr: usize, len: usize) {
        unsafe { core::slice::from_raw_parts_mut(addr as *mut u8, len).fill(0) };
    }

    pub fn copy_in(addr: usize, data: &[u8]) {
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), addr as *mut u8, data.len()) };
    }

    pub fn copy_out(addr: usize, out: &mut [u8]) {
        unsafe { core::ptr::copy_nonoverlapping(addr as *const u8, out.as_mut_ptr(), out.len()) };
    }

    pub fn publish() {
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    }

    pub fn usage() -> (usize, usize) {
        (0, 0)
    }

    pub fn pool_range() -> (u64, u64) {
        (0, 0)
    }

    pub fn init() {}

    #[cfg(not(test))]
    pub fn alloc(_size: usize, _align: usize) -> Option<usize> {
        None // never run outside the tests
    }

    #[cfg(test)]
    mod arena {
        use super::*;
        use core::cell::RefCell;

        struct Arena {
            next: usize,
            kept: Vec<Vec<u8>>,
            log: Vec<(usize, usize, usize)>,
        }

        thread_local! {
            static ARENA: RefCell<Arena> = RefCell::new(Arena {
                next: 0x1_0000_0000,
                kept: Vec::new(),
                log: Vec::new(),
            });
        }

        /// Start a new test's allocation log.
        ///
        /// Deliberately does *not* drop the pages earlier tests were handed. Tests
        /// run in parallel and every one of them dereferences these addresses as
        /// Volatile memory, so freeing a finished test's rings would hand a live
        /// test's receive ring back to the allocator - which shows up as a driver
        /// whose available index reads back zero in one test and not in another, and
        /// is a property of the model, not of the driver.
        pub fn reset() {
            ARENA.with(|a| a.borrow_mut().log.clear());
        }

        pub fn alloc(size: usize, align: usize) -> Option<usize> {
            ARENA.with(|a| {
                let mut a = a.borrow_mut();
                let size = size.next_multiple_of(4096).max(4096);
                let slack = align.saturating_sub(1);
                let base = a.next;
                a.next = base + size + slack;
                let mut bytes = vec![0u8; size + slack];
                let buf_start = bytes.as_ptr() as usize;
                let ptr = buf_start.next_multiple_of(align.max(1));
                debug_assert!(ptr.saturating_sub(buf_start) + size <= size + slack);
                a.kept.push(bytes);
                a.log.push((size, align, ptr));
                Some(ptr)
            })
        }

        /// (size, alignment, address) of every allocation, in order.
        pub fn log() -> Vec<(usize, usize, usize)> {
            ARENA.with(|a| a.borrow().log.clone())
        }
    }

    #[cfg(test)]
    pub fn reset() {
        arena::reset()
    }

    #[cfg(test)]
    pub fn alloc(size: usize, align: usize) -> Option<usize> {
        arena::alloc(size, align)
    }

    #[cfg(test)]
    pub fn log() -> Vec<(usize, usize, usize)> {
        arena::log()
    }
}

/// The core index the kernel reads with RDTSCP; the tests set it.
pub mod cpu {
    extern crate std;

    use std::cell::Cell;

    // One per thread: the tests run side by side, and one test's core must not
    // move under another.
    std::thread_local!(static CORE: Cell<usize> = const { Cell::new(0) });

    pub fn core_id() -> usize {
        CORE.get()
    }

    pub fn set_core(id: usize) {
        CORE.set(id);
    }
}

pub mod timer {
    use core::sync::atomic::{AtomicU64, Ordering};

    static NOW: AtomicU64 = AtomicU64::new(0);

    /// The clock advances one thousand ticks per read, so the driver's
    /// bounded waits run out in a bounded number of iterations.
    pub fn now() -> u64 {
        NOW.fetch_add(1000, Ordering::SeqCst)
    }

    pub fn us_to_ticks(us: u64) -> u64 {
        us * 1000
    }

    pub fn ticks_to_us(ticks: u64) -> u64 {
        ticks / 1000
    }
}

#[macro_export]
macro_rules! println {
    ($($t:tt)*) => {{
        #[cfg(test)]
        std::println!($($t)*);
    }};
}

pub mod net;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod walk_tests;
#[cfg(test)]
mod layout_tests;
#[cfg(test)]
mod queue_tests;
