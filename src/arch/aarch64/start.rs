//! Secondary core start-up: the boot state shared with the `_secondary`
//! trampoline in boot.s, and the per-board call that wakes a parked core.

use crate::cache;
use crate::cpu::sysreg;

/// EL1 system registers for cores still spinning in boot.s; `_secondary`
/// restores them from this block before it turns the MMU on. Written here,
/// read by the trampoline while the MMU is off, so it is cleaned to memory.
#[unsafe(no_mangle)]
#[allow(non_upper_case_globals)]
static mut secondary_boot: [u64; 4] = [0; 4];

unsafe extern "C" {
    fn _secondary();
}

/// Copy this core's MMU state into the secondary boot block.
pub fn snapshot() {
    let regs = [sysreg!(mair_el1), sysreg!(tcr_el1), sysreg!(ttbr0_el1), sysreg!(sctlr_el1)];
    unsafe {
        let p = &raw mut secondary_boot;
        p.write_volatile(regs);
        cache::clean_invalidate(p as usize, 32);
    }
}

/// Start a parked core at the `_secondary` trampoline; reports whether the
/// wake call was accepted, not that the core came online.
pub fn wake(core: usize) -> bool {
    wake_at(core, _secondary as *const () as usize as u64)
}

#[cfg(any(feature = "pi3", feature = "pi4"))]
fn wake_at(core: usize, entry: u64) -> bool {
    crate::mmu::write_low(0xd8 + core as u64 * 8, entry);
    true
}

#[cfg(any(feature = "pi5", feature = "virt"))]
fn wake_at(core: usize, entry: u64) -> bool {
    const CPU_ON: u64 = 0xC400_0003;
    let target = if cfg!(feature = "pi5") { (core as u64) << 8 } else { core as u64 };
    let mut r = CPU_ON;
    #[cfg(feature = "pi5")]
    unsafe {
        core::arch::asm!("smc #0", inout("x0") r, in("x1") target, in("x2") entry, in("x3") 0u64, clobber_abi("C"), options(nostack))
    };
    #[cfg(feature = "virt")]
    unsafe {
        core::arch::asm!("hvc #0", inout("x0") r, in("x1") target, in("x2") entry, in("x3") 0u64, clobber_abi("C"), options(nostack))
    };
    r == 0
}
