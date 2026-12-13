//! System reset and power-off. Armv8 platforms use the PSCI firmware calls,
//! taking the SMC conduit on Raspberry Pi boards and the HVC conduit under
//! QEMU virt. Both return when the firmware offers no conduit (older Pi
//! firmware paths fall back to board code in src/power.rs).

/// PSCI SYSTEM_RESET: reboot the machine.
pub fn system_reset() {
    #[cfg(any(feature = "pi5", feature = "virt"))]
    {
        const SYSTEM_RESET: u64 = 0x8400_0009;
        #[cfg(feature = "pi5")]
        unsafe {
            core::arch::asm!("smc #0", inout("x0") SYSTEM_RESET => _, clobber_abi("C"), options(nostack))
        };
        #[cfg(feature = "virt")]
        unsafe {
            core::arch::asm!("hvc #0", inout("x0") SYSTEM_RESET => _, clobber_abi("C"), options(nostack))
        };
    }
}

/// PSCI SYSTEM_OFF: remove power.
pub fn system_off() {
    #[cfg(any(feature = "pi5", feature = "virt"))]
    {
        const SYSTEM_OFF: u64 = 0x8400_0008;
        #[cfg(feature = "pi5")]
        unsafe {
            core::arch::asm!("smc #0", inout("x0") SYSTEM_OFF => _, clobber_abi("C"), options(nostack))
        };
        #[cfg(feature = "virt")]
        unsafe {
            core::arch::asm!("hvc #0", inout("x0") SYSTEM_OFF => _, clobber_abi("C"), options(nostack))
        };
    }
}
