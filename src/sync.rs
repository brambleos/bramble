use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::cpu;

static MMU_ON: AtomicBool = AtomicBool::new(false);

pub fn mmu_on() {
    MMU_ON.store(true, Ordering::Release);
}

pub struct SpinLock<T> {
    ticket: AtomicU32,
    value: UnsafeCell<T>,
}

const NEXT: u32 = 1 << 16;
const OWNER: u32 = 0xffff;

unsafe impl<T: Send> Sync for SpinLock<T> {}
unsafe impl<T: Send> Send for SpinLock<T> {}

impl<T> SpinLock<T> {
    pub const fn new(value: T) -> Self {
        Self { ticket: AtomicU32::new(0), value: UnsafeCell::new(value) }
    }

    pub fn lock(&self) -> SpinGuard<'_, T> {
        let daif = cpu::irq_save();
        if !MMU_ON.load(Ordering::Relaxed) {
            return SpinGuard { lock: self, daif: Some(daif), held: false };
        }
        let mine = (self.ticket.fetch_add(NEXT, Ordering::Acquire) >> 16) as u16;
        while self.ticket.load(Ordering::Acquire) as u16 != mine {
            core::hint::spin_loop();
        }
        SpinGuard { lock: self, daif: Some(daif), held: true }
    }

    /// `lock`, but the waiter keeps the interrupts on. On the one virtual
    /// processor a waiter that disables them starves the process that holds
    /// the lock and the machine freezes, so the locks taken from more than
    /// one process at once wait this way instead: the timer keeps the holder
    /// running between the waiter's turns and the ticket itself is atomic.
    /// Only for locks no interrupt handler ever takes.
    pub fn lock_soft(&self) -> SpinGuard<'_, T> {
        if !MMU_ON.load(Ordering::Relaxed) {
            return SpinGuard { lock: self, daif: None, held: false };
        }
        let mine = (self.ticket.fetch_add(NEXT, Ordering::Acquire) >> 16) as u16;
        while self.ticket.load(Ordering::Acquire) as u16 != mine {
            core::hint::spin_loop();
        }
        SpinGuard { lock: self, daif: None, held: true }
    }

    pub fn try_lock(&self) -> Option<SpinGuard<'_, T>> {
        let daif = cpu::irq_save();
        let now = self.ticket.load(Ordering::Relaxed);
        if (now >> 16) as u16 == now as u16 && self.ticket.compare_exchange(now, now.wrapping_add(NEXT), Ordering::Acquire, Ordering::Relaxed).is_ok() {
            Some(SpinGuard { lock: self, daif: Some(daif), held: true })
        } else {
            cpu::irq_restore(daif);
            None
        }
    }

    fn unlock(&self) {
        let mut now = self.ticket.load(Ordering::Relaxed);
        loop {
            let served = (now & !OWNER) | ((now as u16).wrapping_add(1) as u32);
            match self.ticket.compare_exchange_weak(now, served, Ordering::Release, Ordering::Relaxed) {
                Ok(_) => return,
                Err(seen) => now = seen,
            }
        }
    }
}

pub struct SpinGuard<'a, T> {
    lock: &'a SpinLock<T>,
    /// The interrupts as they were before the lock turned them off; none when it left them alone.
    daif: Option<u64>,
    held: bool,
}

impl<T> Deref for SpinGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for SpinGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for SpinGuard<'_, T> {
    fn drop(&mut self) {
        if self.held {
            self.lock.unlock();
        }
        if let Some(daif) = self.daif {
            cpu::irq_restore(daif);
        }
    }
}

pub struct Owned<T> {
    taken: AtomicBool,
    value: UnsafeCell<T>,
}

unsafe impl<T: Send> Sync for Owned<T> {}

impl<T> Owned<T> {
    pub const fn new(value: T) -> Self {
        Self { taken: AtomicBool::new(false), value: UnsafeCell::new(value) }
    }

    pub fn take(&self) -> Option<OwnedGuard<'_, T>> {
        self.taken
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| OwnedGuard { owner: self })
    }
}

pub struct OwnedGuard<'a, T> {
    owner: &'a Owned<T>,
}

impl<T> Deref for OwnedGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.owner.value.get() }
    }
}

impl<T> DerefMut for OwnedGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.owner.value.get() }
    }
}

impl<T> Drop for OwnedGuard<'_, T> {
    fn drop(&mut self) {
        self.owner.taken.store(false, Ordering::Release);
    }
}
