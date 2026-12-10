use core::sync::atomic::{AtomicBool, Ordering};

use crate::{console, cpu, timer};

pub const PANIC_REBOOT_SECONDS: u64 = 10;

static PANICKING: AtomicBool = AtomicBool::new(false);
static WATCHDOG: AtomicBool = AtomicBool::new(false);

#[cfg(not(feature = "virt"))]
mod pm {
    use crate::{board, mmio::Mmio};

    const PM: Mmio = unsafe { Mmio::new(board::PM_BASE) };
    const RSTC: usize = 0x1C;
    const WDOG: usize = 0x24;
    const PASSWORD: u32 = 0x5A00_0000;
    const RSTC_CONFIG_MASK: u32 = 0x30;
    const RSTC_FULL_RESET: u32 = 0x20;
    const WDOG_TICKS_PER_SECOND: u32 = 1 << 16;
    const WDOG_MAX: u32 = 0xF_FFFF;

    pub fn arm(seconds: u32) {
        let ticks = (seconds * WDOG_TICKS_PER_SECOND).min(WDOG_MAX);
        PM.write(WDOG, PASSWORD | ticks);
        PM.write(RSTC, PASSWORD | (PM.read(RSTC) & !RSTC_CONFIG_MASK) | RSTC_FULL_RESET);
    }

    #[cfg(not(feature = "qemu"))]
    pub fn halt() {
        const RSTS: usize = 0x20;
        const RSTS_PARTITION_CLEAR: u32 = 0xFFFF_FAAA;
        const PARTITION_HALT: u32 = 0x555;
        PM.write(RSTS, PASSWORD | (PM.read(RSTS) & RSTS_PARTITION_CLEAR) | PARTITION_HALT);
        reset();
    }

    pub fn reset() {
        PM.write(WDOG, PASSWORD | 10);
        PM.write(RSTC, PASSWORD | (PM.read(RSTC) & !RSTC_CONFIG_MASK) | RSTC_FULL_RESET);
    }
}

#[cfg_attr(feature = "qemu-exit", allow(dead_code))]
pub fn watchdog_start(seconds: u32) -> bool {
    #[cfg(all(not(feature = "virt"), not(feature = "qemu")))]
    {
        WATCHDOG.store(true, Ordering::Relaxed);
        pm::arm(seconds);
    }
    let _ = seconds;
    WATCHDOG.load(Ordering::Relaxed)
}

pub fn watchdog_pet(seconds: u32) {
    #[cfg(not(feature = "virt"))]
    if WATCHDOG.load(Ordering::Relaxed) {
        pm::arm(seconds);
    }
    let _ = seconds;
}

const PSCI_SYSTEM_RESET: u64 = 0x8400_0009;

pub fn reboot() -> ! {
    crate::vfs::sync_all();
    cpu::irq_disable();
    #[cfg(feature = "pi5")]
    unsafe {
        core::arch::asm!("smc #0", inout("x0") PSCI_SYSTEM_RESET => _, clobber_abi("C"), options(nostack))
    };
    #[cfg(not(feature = "virt"))]
    pm::reset();
    #[cfg(feature = "virt")]
    unsafe {
        core::arch::asm!("hvc #0", inout("x0") PSCI_SYSTEM_RESET => _, clobber_abi("C"), options(nostack))
    };
    let _ = PSCI_SYSTEM_RESET;
    let deadline = timer::deadline_us(1_000_000);
    while timer::now() < deadline {
        core::hint::spin_loop();
    }
    console::print_unlocked(format_args!("reboot failed; halted\n"));
    loop {
        cpu::wfe();
    }
}

#[cfg_attr(feature = "qemu-exit", allow(dead_code))]
pub fn poweroff() -> ! {
    crate::vfs::sync_all();
    cpu::irq_disable();
    #[cfg(any(feature = "qemu-exit", feature = "sim"))]
    crate::semihost::exit(0);
    #[cfg(not(any(feature = "qemu-exit", feature = "sim")))]
    halt_system()
}

#[cfg(not(any(feature = "qemu-exit", feature = "sim")))]
fn halt_system() -> ! {
    const PSCI_SYSTEM_OFF: u64 = 0x8400_0008;
    #[cfg(feature = "pi5")]
    unsafe {
        core::arch::asm!("smc #0", inout("x0") PSCI_SYSTEM_OFF => _, clobber_abi("C"), options(nostack))
    };
    #[cfg(feature = "virt")]
    unsafe {
        core::arch::asm!("hvc #0", inout("x0") PSCI_SYSTEM_OFF => _, clobber_abi("C"), options(nostack))
    };
    #[cfg(all(not(feature = "virt"), not(feature = "qemu")))]
    pm::halt();
    let _ = PSCI_SYSTEM_OFF;
    console::print_unlocked(format_args!("System halted. It is now safe to switch off the power.\n"));
    loop {
        cpu::wfe();
    }
}

pub fn panic(info: &core::panic::PanicInfo) -> ! {
    cpu::irq_disable();
    if PANICKING.swap(true, Ordering::Relaxed) {
        reboot();
    }
    console::restore_screen();
    console::print_unlocked(format_args!("\nPANIC: {info} (core {})\n", crate::smp::core_id()));
    #[cfg(feature = "qemu-exit")]
    crate::semihost::exit(1);
    #[allow(unreachable_code)]
    {
        for left in (1..=PANIC_REBOOT_SECONDS).rev() {
            console::print_unlocked(format_args!("\rrebooting in {left:2} s "));
            let deadline = timer::deadline_us(1_000_000);
            while timer::now() < deadline {
                watchdog_pet(5);
                core::hint::spin_loop();
            }
        }
        console::print_unlocked(format_args!("\rrebooting now   \n"));
        reboot()
    }
}
