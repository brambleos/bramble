//! The I/O APIC: the window through which device interrupts reach the local
//! APICs.
//!
//! A machine has one or more I/O APICs, each a page of MMIO; the MADT (a
//! later file, another agent's) names their bases and which one owns which
//! range of interrupt numbers (GSIs). This file owns the register window and
//! the redirection entries. All numbers are the 82093AA datasheet as the
//! SDM's APIC chapter restates it.
//!
//! The window is two registers: IOREGSEL at base+0x00 picks an internal
//! register, IOWIN at base+0x10 is its data. The redirection entry for
//! interrupt n lives in internal registers 0x10+2n (low 32 bits) and
//! 0x11+2n (high 32). Every access is a select-then-touch pair, so a
//! concurrent route on another core needs the caller to hold a lock: the
//! entries themselves are written low-then-high or high-then-low with the
//! mask bit holding the interrupt down across the pair (see [`route`]), but
//! IOREGSEL is one register shared by the whole chip.
//!
//! Nothing here is hard-wired to a core: the destination is an argument on
//! every route, so a driver can move its interrupt by re-routing one entry.

#[cfg(target_arch = "x86_64")]
use core::sync::atomic::{AtomicBool, Ordering};

/// The MMIO offsets of the two window registers.
pub const IOREGSEL: u16 = 0x00;
/// 0x10: the data window, one 32-bit register wide.
pub const IOWIN: u16 = 0x10;

/// Redirection entries start at internal register 0x10; entry n is the pair
/// (0x10 + 2n, 0x11 + 2n).
pub const fn redir_reg(entry: u32, high: bool) -> u32 {
    0x10 + entry * 2 + high as u32
}

// Bits of a 64-bit redirection entry.
/// Bits 7:0: the vector delivered when the interrupt fires.
const ENTRY_VECTOR: u64 = 0xFF;
/// Bits 10:8: delivery mode. 000B = Fixed, the only mode this file writes and
/// the one every normal route wants. There is no constant for it on purpose:
/// the next value up, 001B, is Arbitration, which is reserved on every part we
/// run on, and 100B/111B are SMI and NMI. Lowest priority is 010B, not bit 12.
const ENTRY_DELIVERY_FIXED: u64 = 0;
/// Bit 11: destination mode, 1 = logical. 0 = physical, what a route to one
/// APIC id needs.
const ENTRY_PHYSICAL: u64 = 0;
/// Bit 13: polarity, 1 = active low.
pub const ENTRY_POLARITY_LOW: u64 = 1 << 13;
/// Bit 15: trigger, 1 = level.
pub const ENTRY_TRIGGER_LEVEL: u64 = 1 << 15;
/// Bit 16: masked, 1 = the interrupt cannot pass. Boot default for every
/// entry: everything starts masked and a driver unmasks its own.
pub const ENTRY_MASKED: u64 = 1 << 16;
/// Bits 63:56: the destination, the local-APIC id (x2APIC: its top byte).
const ENTRY_DEST_SHIFT: u32 = 56;

/// The interrupt-polarity and trigger-mode values the MADT's source entries
/// and the `route` call exchange.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Polarity {
    /// Active high, the ISA default.
    High,
    /// Active low, what most level-shared devices actually use.
    Low,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Trigger {
    /// Edge, the ISA default: one fire per transition.
    Edge,
    /// Level: held asserted until the device is serviced.
    Level,
}

/// Build the 64-bit value of one redirection entry. Pure, and the whole
/// point of this file's tests.
pub const fn entry(vector: u8, polarity: Polarity, trigger: Trigger, masked: bool, dest: u8) -> u64 {
    (vector as u64 & ENTRY_VECTOR)
        | ENTRY_DELIVERY_FIXED
        | ENTRY_PHYSICAL
        | if masked { ENTRY_MASKED } else { 0 }
        | if matches!(polarity, Polarity::Low) { ENTRY_POLARITY_LOW } else { 0 }
        | if matches!(trigger, Trigger::Level) { ENTRY_TRIGGER_LEVEL } else { 0 }
        | ((dest as u64) << ENTRY_DEST_SHIFT)
}

/// The chip: its MMIO base and the number of redirection entries, from
/// register 1 at discovery. One instance per I/O APIC; the BSP discovers
/// them from the MADT and hands callers the GSI base each one owns.
pub struct IoApic {
    base: u64,
    /// The GSI this chip's entry 0 answers for; the second chip on a big
    /// board starts at 24 and the caller says so.
    pub gsi_base: u32,
    max_entry: u8,
    /// Guards the IOREGSEL/IOWIN pair; a route, mask or unmask may run
    /// concurrently on any core.
    #[cfg(target_arch = "x86_64")]
    lock: AtomicBool,
}

/// The highest entry number this chip answers, so a caller can check a GSI
/// is really routed here before asking for it.
pub fn redir_index(gsi: u32, gsi_base: u32) -> Option<u32> {
    gsi.checked_sub(gsi_base)
}

impl IoApic {
    /// Adopt the chip at MMIO `base` owning GSIs from `gsi_base`. The page
    /// must be mapped uncached. Reads register 1 for the entry count.
    ///
    /// # Safety
    /// `base` must be the mapped MMIO of a real I/O APIC.
    #[cfg(target_arch = "x86_64")]
    pub unsafe fn discover(base: u64, gsi_base: u32) -> IoApic {
        // Register 1, bits 23:16: the maximum redirection-entry index.
        let mredl = unsafe {
            core::ptr::write_volatile((base + IOREGSEL as u64) as *mut u32, 1);
            core::ptr::read_volatile((base + IOWIN as u64) as *const u32)
        };
        IoApic { base, gsi_base, max_entry: (mredl >> 16) as u8, lock: AtomicBool::new(false) }
    }

    /// Off-Intel the chip cannot be probed; the fields still stand for tests
    /// that exercise the pure path.
    #[cfg(not(target_arch = "x86_64"))]
    pub const fn discover(base: u64, gsi_base: u32) -> IoApic {
        IoApic { base, gsi_base, max_entry: 0 }
    }

    #[cfg(target_arch = "x86_64")]
    unsafe fn read_reg(&self, reg: u32) -> u32 {
        unsafe {
            core::ptr::write_volatile((self.base + IOREGSEL as u64) as *mut u32, reg);
            core::ptr::read_volatile((self.base + IOWIN as u64) as *const u32)
        }
    }

    #[cfg(target_arch = "x86_64")]
    unsafe fn write_reg(&self, reg: u32, value: u32) {
        unsafe {
            core::ptr::write_volatile((self.base + IOREGSEL as u64) as *mut u32, reg);
            core::ptr::write_volatile((self.base + IOWIN as u64) as *mut u32, value);
        }
    }

    #[cfg(target_arch = "x86_64")]
    fn acquire(&self) {
        while self.lock.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
    }

    #[cfg(target_arch = "x86_64")]
    fn release(&self) {
        self.lock.store(false, Ordering::Release);
    }

    /// Read the whole 64-bit entry for one GSI, or `None` if this chip does
    /// not own it.
    #[cfg(target_arch = "x86_64")]
    pub fn read_entry(&self, gsi: u32) -> Option<u64> {
        let n = redir_index(gsi, self.gsi_base)?;
        if n > self.max_entry as u32 {
            return None;
        }
        self.acquire();
        let lo = unsafe { self.read_reg(redir_reg(n, false)) } as u64;
        let hi = unsafe { self.read_reg(redir_reg(n, true)) } as u64;
        self.release();
        Some(lo | (hi << 32))
    }

    /// Off-Intel the read would fault; tests use [`entry`] directly.
    #[cfg(not(target_arch = "x86_64"))]
    pub fn read_entry(&self, _gsi: u32) -> Option<u64> {
        None
    }

    /// Route `gsi` to `vector` on the local APIC `dest`, with the polarity
    /// and trigger the MADT asked for. The entry is written masked, then
    /// the full value with the vector lands, then it is unmasked last: an
    /// interrupt that fired mid-pair could otherwise deliver the half-written
    /// entry, and the datasheet's own rule is mask-change-mask.
    #[cfg(target_arch = "x86_64")]
    pub fn route(&self, gsi: u32, vector: u8, dest: u8, polarity: Polarity, trigger: Trigger) -> bool {
        let Some(n) = redir_index(gsi, self.gsi_base) else { return false };
        if n > self.max_entry as u32 {
            return false;
        }
        let value = entry(vector, polarity, trigger, true, dest);
        self.acquire();
        // Mask first (read, set bit 16, write back low-high).
        let lo = unsafe { self.read_reg(redir_reg(n, false)) };
        unsafe { self.write_reg(redir_reg(n, false), lo | (ENTRY_MASKED as u32)) };
        unsafe { self.write_reg(redir_reg(n, true), (value >> 32) as u32) };
        unsafe { self.write_reg(redir_reg(n, false), (value & 0xFFFF_FFFF) as u32) };
        // Unmask: clear bit 16 of the low half now that the entry is whole.
        unsafe { self.write_reg(redir_reg(n, false), (value & 0xFFFF_FFFF & !ENTRY_MASKED) as u32) };
        self.release();
        true
    }

    /// Off-Intel refusal.
    #[cfg(not(target_arch = "x86_64"))]
    pub fn route(&self, _gsi: u32, _vector: u8, _dest: u8, _polarity: Polarity, _trigger: Trigger) -> bool {
        false
    }

    /// Set the mask bit of one entry without touching anything else: the
    /// way a driver parks its interrupt around a reset.
    #[cfg(target_arch = "x86_64")]
    pub fn set_mask(&self, gsi: u32, masked: bool) -> bool {
        let Some(n) = redir_index(gsi, self.gsi_base) else { return false };
        if n > self.max_entry as u32 {
            return false;
        }
        self.acquire();
        let lo = unsafe { self.read_reg(redir_reg(n, false)) };
        let lo = if masked { lo | (ENTRY_MASKED as u32) } else { lo & !(ENTRY_MASKED as u32) };
        unsafe { self.write_reg(redir_reg(n, false), lo) };
        self.release();
        true
    }

    /// Off-Intel refusal.
    #[cfg(not(target_arch = "x86_64"))]
    pub fn set_mask(&self, _gsi: u32, _masked: bool) -> bool {
        false
    }

    /// Mask one GSI.
    #[cfg(target_arch = "x86_64")]
    pub fn mask(&self, gsi: u32) -> bool {
        self.set_mask(gsi, true)
    }

    /// Unmask one GSI. Only call this once the handler for its vector is
    /// ready to acknowledge the device: an unmasked level line that is
    /// already asserted fires at once.
    #[cfg(target_arch = "x86_64")]
    pub fn unmask(&self, gsi: u32) -> bool {
        self.set_mask(gsi, false)
    }

    /// Off-Intel refusals.
    #[cfg(not(target_arch = "x86_64"))]
    pub fn mask(&self, _gsi: u32) -> bool {
        false
    }
    #[cfg(not(target_arch = "x86_64"))]
    pub fn unmask(&self, _gsi: u32) -> bool {
        false
    }

    /// The last entry number this chip answers.
    pub fn max_entry(&self) -> u32 {
        self.max_entry as u32
    }
}
