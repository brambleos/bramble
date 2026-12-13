//! Host checks for the Wyse 5070's eMMC path: the PCI front end in
//! `sdhci.rs`, the eMMC card protocol in `mod.rs` and the 96-bit ADMA2
//! descriptor builder, all included by path so the checks run against exactly
//! what the kernel builds, over a fake controller that answers commands and
//! moves data the way the real block does.
//!
//! Run: `~/.cargo/bin/cargo test` in this directory. Nothing here touches
//! hardware. The kernel's register window, DMA pool, caches, timers and the
//! modules the Wyse subset drops stand in as the stubs below.

#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]
#![allow(internal_features)]

extern crate alloc;

#[cfg(test)]
pub mod fake;

#[path = "../../../src/pci.rs"]
pub mod pci;

#[path = "../../../src/sd/mod.rs"]
pub mod sd;

#[path = "../../../src/sync.rs"]
pub mod sync;

// The kernel's clock. A logical one: every read steps it, so a bounded wait
// that the fake controller never answers still ends, and one it answers is
// over on the first look.
pub mod timer {
    use core::sync::atomic::{AtomicU64, Ordering};

    static NOW: AtomicU64 = AtomicU64::new(1_000);

    pub fn now() -> u64 {
        NOW.fetch_add(1, Ordering::Relaxed)
    }

    pub fn deadline_us(us: u64) -> u64 {
        now().saturating_add(us)
    }

    pub fn us_to_ticks(us: u64) -> u64 {
        us
    }

    pub fn delay_us(_us: u64) {}

    pub fn suspend_state() -> (u64, u64) {
        (0, 0)
    }

    pub fn arm_deadline(_at: u64) {}

    pub fn resume_state(_state: (u64, u64)) {}
}

pub mod cpu {
    pub fn isb() {}
    pub fn wfi() {}
    pub fn wait_event_irqs() {}
    pub fn irq_save() -> u64 {
        0
    }
    pub fn irq_restore(_flags: u64) {}
}

pub mod cache {
    pub fn dcache_line() -> usize {
        64
    }
    pub fn clean(_at: usize, _len: usize) {}
    pub fn invalidate(_at: usize, _len: usize) {}
    pub fn clean_invalidate(_at: usize, _len: usize) {}
}

/// The DMA pool: real host memory, so the fake controller can walk the
/// descriptors and move the bytes itself.
pub mod dma {
    pub fn alloc(size: usize, align: usize) -> Option<usize> {
        #[cfg(test)]
        {
            let layout = std::alloc::Layout::from_size_align(size, align.max(8)).ok()?;
            let p = unsafe { std::alloc::alloc_zeroed(layout) };
            if p.is_null() {
                None
            } else {
                Some(p as usize) // leaked; the checks are one-shot
            }
        }
        #[cfg(not(test))]
        {
            let _ = (size, align);
            None
        }
    }

    pub fn read32(addr: usize) -> u32 {
        unsafe { (addr as *const u32).read_unaligned() }
    }

    pub fn write32(addr: usize, value: u32) {
        unsafe { (addr as *mut u32).write_unaligned(value) }
    }

    pub fn publish() {}
}

/// The kernel's `Mmio` reads and writes through raw pointers. Here every
/// access goes to the one fake controller instead, so a write to a register
/// can make the controller respond before the driver looks again.
pub mod mmio {
    pub struct Mmio;

    impl Mmio {
        pub const unsafe fn new(_base: usize) -> Self {
            Mmio
        }

        pub fn read(&self, offset: usize) -> u32 {
            crate::bus_read(offset)
        }

        pub fn write(&self, offset: usize, value: u32) {
            crate::bus_write(offset, value)
        }
    }
}

/// The one fake controller, when the checks are running; nothing otherwise.
pub fn bus_read(offset: usize) -> u32 {
    #[cfg(test)]
    return crate::fake::read(offset);
    #[cfg(not(test))]
    {
        let _ = offset;
        0
    }
}

pub fn bus_write(offset: usize, value: u32) {
    #[cfg(test)]
    crate::fake::write(offset, value);
    #[cfg(not(test))]
    {
        let _ = (offset, value);
    }
}

/// Just what the driver's `Card` adapter names: the `Device` trait with its
/// default methods, the `Error` enum, and the registry `init()` posts to so a
/// check can take the card back out and drive it.
pub mod block {
    use alloc::boxed::Box;
    use alloc::format;
    use alloc::string::String;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Error {
        Gone,
        Io,
        ReadOnly,
        Range,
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

    #[cfg(test)]
    static DEVICE: std::sync::Mutex<Option<Box<dyn Device>>> = std::sync::Mutex::new(None);

    pub fn add_system(_name: &str, _label: &str, dev: Box<dyn Device>) -> u32 {
        add(_name, _label, false, dev)
    }

    pub fn add(_name: &str, _label: &str, _removable: bool, dev: Box<dyn Device>) -> u32 {
        #[cfg(test)]
        {
            *DEVICE.lock().unwrap() = Some(dev);
        }
        #[cfg(not(test))]
        drop(dev);
        1
    }

    #[cfg(test)]
    pub fn remove(_id: u32) {
        *DEVICE.lock().unwrap() = None;
    }

    #[cfg(not(test))]
    pub fn remove(_id: u32) {}

    pub fn size_text(bytes: u128) -> String {
        format!("{bytes} bytes")
    }

    /// Take the card `init()` registered, if there is one.
    #[cfg(test)]
    pub fn take() -> Option<Box<dyn Device>> {
        DEVICE.lock().unwrap().take()
    }
}

pub mod power {
    pub fn watchdog_pet(_seconds: u32) {}
}

pub mod usb {
    pub fn poll_input(_now: u64) {}
}

pub const WATCHDOG_SECONDS: u32 = 15;

/// The kernel's `println!`, captured so a check can read what the driver
/// said instead of only what it did.
#[macro_export]
macro_rules! println {
    ($($arg:tt)*) => { $crate::log_line(core::format_args!($($arg)*)) };
}

pub fn log_line(_args: core::fmt::Arguments<'_>) {
    #[cfg(test)]
    crate::fake::log(_args);
}

#[cfg(test)]
mod tests;
