#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]

extern crate alloc;

#[path = "../../../src/ahci.rs"]
mod ahci;

/// Stand-in for the kernel's `block` module: just what the driver's
/// `PortDev` adapter names — the `Device` trait with its default
/// methods and the `Error` enum.
pub mod block {
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Error {
        Gone,
        Io,
        ReadOnly,
        Range,
        Busy,
    }

    #[derive(Clone, Copy, PartialEq, Debug)]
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

/// Stand-in for the kernel's `sync` module: the host build is
/// single-threaded, so the lock hands the value out directly.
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
    // Mirrors the kernel contract: the lock itself makes a sendable
    // payload shareable.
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

#[cfg(test)]
mod tests;
