//! Host tests for the PCI front ends of the AHCI, HD Audio and RTL8111 drivers:
//! `src/ahci_pci.rs`, `src/hda/pci.rs` and `src/net/rtl8111/pci.rs`, included by
//! path so the checks run against exactly what the kernel builds.
//!
//! Run: `~/.cargo/bin/cargo test` in this directory. Nothing touches hardware:
//! config space is a byte array, and the BARs the front ends would open are
//! refused by the kernel's fault probe, which reports every address as faulting
//! on the host. The checks are the finding, the BAR choice, the command register
//! and the interrupt programming.

#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]

extern crate alloc;

#[path = "../../../src/pci.rs"]
mod pci;

/// Stand-in for the kernel's `block` module: what `src/ahci.rs` names.
pub mod block {
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Error {
        Gone,
        Io,
        ReadOnly,
        Range,
        Busy,
    }

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Flush {
        Queued(u64),
        Busy,
        Unsupported,
    }

    pub trait Device: Send {
        fn block_size(&self) -> usize;
        fn blocks(&self) -> u64;
        fn read_only(&self) -> bool;
        fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), Error>;
        fn write(&mut self, lba: u64, buf: &[u8]) -> Result<(), Error>;
        fn flush(&mut self) -> Result<(), Error> {
            Ok(())
        }
        fn queue_flush(&mut self, _req: u64) -> Flush {
            Flush::Unsupported
        }
        fn queues(&self) -> bool {
            false
        }
        fn queue(&mut self, _req: u64, _runs: &[(u64, u64, usize)], _write: bool) -> bool {
            false
        }
        fn room(&self) -> usize {
            0
        }
        fn depth(&self) -> usize {
            0
        }
        fn progress(&mut self, _done: &mut dyn FnMut(u64, bool)) {}
    }
}

/// The kernel's `sync` module, single-threaded here: the lock hands the value
/// out directly.
pub mod sync {
    pub struct SpinLock<T> {
        value: core::cell::UnsafeCell<T>,
    }
    pub struct SpinGuard<'a, T> {
        inner: &'a mut T,
    }
    impl<T> SpinLock<T> {
        pub fn new(value: T) -> Self {
            SpinLock { value: core::cell::UnsafeCell::new(value) }
        }
        pub fn lock(&self) -> SpinGuard<'_, T> {
            SpinGuard { inner: unsafe { &mut *self.value.get() } }
        }
    }
    unsafe impl<T: Send> Sync for SpinLock<T> {}
    unsafe impl<T: Send> Send for SpinLock<T> {}
    impl<T> core::ops::Deref for SpinGuard<'_, T> {
        type Target = T;
        fn deref(&self) -> &T {
            self.inner
        }
    }
    impl<T> core::ops::DerefMut for SpinGuard<'_, T> {
        fn deref_mut(&mut self) -> &mut T {
            self.inner
        }
    }
}

/// The kernel's fault probe. On the host every address faults, which is the
/// honest answer for a test that must not touch memory it does not own.
pub mod exception {
    pub fn probe_faults(_addr: u64, _write: bool) -> bool {
        true
    }
}

/// The kernel's log; the host keeps nothing.
pub mod console {
    pub fn log_line(_s: &str) {}
}

/// The kernel's clock: a tick is a microsecond here.
pub mod timer {
    pub fn us_to_ticks(us: u64) -> u64 {
        us
    }
}

/// The kernel's DMA pool: the front ends take the allocator as a closure, so
/// only the shape matters here.
pub mod dma {
    pub fn alloc(_size: usize, _align: usize) -> Option<usize> {
        None
    }
}

#[macro_export]
macro_rules! println {
    ($($t:tt)*) => {{}};
}

#[path = "../../../src/ahci.rs"]
mod ahci;
#[path = "../../../src/hda/mod.rs"]
mod hda;
pub mod net {
    pub use crate::rtl8111 as rtl8111;
}

/// The kernel's `net::mii` module, named by the RTL8111 driver.
pub mod mii {
    #[derive(Clone, Copy, Debug, Default)]
    pub struct Link {
        pub mbps: u32,
        pub full: bool,
    }
}

#[path = "../../../src/net/rtl8111/mod.rs"]
pub mod rtl8111;
#[path = "../../../src/ahci_pci.rs"]
mod ahci_pci;
#[path = "../../../src/hda/pci.rs"]
mod hda_pci;
#[path = "../../../src/net/rtl8111/pci.rs"]
mod rtl_pci;

#[cfg(test)]
mod tests;
