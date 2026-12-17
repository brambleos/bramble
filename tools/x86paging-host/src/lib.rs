#![cfg_attr(not(test), no_std)]
#![allow(dead_code)]

// `paging::HeapBackend` takes its table frames from the allocator, so the
// suite needs the crate linked even though it is `no_std` out of test.
extern crate alloc;

extern crate core;

/// The boot code's kernel root, as the machine has it: `entry.rs` is not part
/// of this suite (it reaches UEFI, the framebuffer and the whole kernel), so
/// the host build gives `paging::map_device` a plain atomic to read, which a
/// test can point at a table it built itself. The real one is the same type
/// and the same meaning: a frame number, zero until paging is ours.
pub mod entry {
    use core::sync::atomic::AtomicU64;
    pub static KERNEL_CR3: AtomicU64 = AtomicU64::new(0);
}

/// CPUID as the suite knows it, for `prepopulate_kernel_pdpts`. The machine this
/// stands in for is the Wyse 5070's Goldmont: 40 physical address bits, which is
/// why the 64-bit BAR window sits at 0xC0_0000_0000 - slot 1 of the top level.
/// Fourty bits means two slots to claim, so the test is deterministic and small.
pub mod cpu {
    pub fn cpuid(leaves: u32, _sub: u32) -> (u32, u32, u32, u32) {
        match leaves {
            0x8000_0008 => (40, 48, 0, 0),
            _ => (0, 0, 0, 0),
        }
    }
}

#[path = "../../../src/arch/x86_64/msr.rs"]
mod msr;

// Public, because `tests/exhaustion.rs` is a binary of its own and the point of it
// is that the engine in there starts empty: an integration test reaches the engine
// through this, and nothing else in this crate.
#[path = "../../../src/arch/x86_64/paging.rs"]
pub mod paging;

#[path = "../../../src/arch/x86_64/memmap.rs"]
mod memmap;

#[path = "../../../src/arch/x86_64/tramp_page.rs"]
mod tramp_page;

#[cfg(test)]
mod tests;
