//! Host tests for the priority-inheriting lock table: `pi.rs` included by
//! path, under a model of the threads and the words they lock with.
//!
//! Run: `timeout 120 ~/.cargo/bin/cargo test --release` in this directory.

#![allow(dead_code)]

extern crate alloc;

pub mod sync {
    use core::cell::UnsafeCell;
    use core::ops::{Deref, DerefMut};

    pub struct SpinLock<T> {
        value: UnsafeCell<T>,
    }

    unsafe impl<T: Send> Sync for SpinLock<T> {}
    unsafe impl<T: Send> Send for SpinLock<T> {}

    impl<T> SpinLock<T> {
        pub const fn new(value: T) -> Self {
            SpinLock {
                value: UnsafeCell::new(value),
            }
        }

        pub fn lock(&self) -> Guard<'_, T> {
            Guard { lock: self }
        }
    }

    pub struct Guard<'a, T> {
        lock: &'a SpinLock<T>,
    }

    impl<T> Deref for Guard<'_, T> {
        type Target = T;
        fn deref(&self) -> &T {
            unsafe { &*self.lock.value.get() }
        }
    }

    impl<T> DerefMut for Guard<'_, T> {
        fn deref_mut(&mut self) -> &mut T {
            unsafe { &mut *self.lock.value.get() }
        }
    }
}

pub mod futex {
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicU32, Ordering};

    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    pub struct Key {
        pub space: u64,
        pub addr: u64,
    }

    impl Key {
        pub fn shared(addr: u64) -> Self {
            Key { space: 0, addr }
        }
    }

    /// The wait a PI waiter sleeps in. On the machine this is the futex
    /// bucket's sleeper; here it is a number, enough to tell one wait from
    /// another in the wake a hand-over names.
    pub struct Sleeper {
        id: AtomicU32,
    }

    static NEXT: AtomicU32 = AtomicU32::new(1);

    impl Sleeper {
        pub fn new() -> Arc<Sleeper> {
            Arc::new(Sleeper { id: AtomicU32::new(NEXT.fetch_add(1, Ordering::Relaxed)) })
        }

        pub fn id(&self) -> u32 {
            self.id.load(Ordering::Relaxed)
        }
    }
}

#[path = "../../../src/pi.rs"]
pub mod pi;

#[cfg(test)]
mod tests;
