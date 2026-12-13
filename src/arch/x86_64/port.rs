//! x86 port I/O.

#[cfg(target_arch = "x86_64")]
use core::arch::asm;

/// Read a byte from `port`.
///
/// # Safety
///
/// The port must exist and be readable; an absent or locked port faults the
/// CPU.
#[cfg(target_arch = "x86_64")]
#[inline]
#[must_use]
pub unsafe fn inb(port: u16) -> u8 {
    let result: u8;
    unsafe {
        asm!(
            "in al, dx",
            in("dx") port,
            out("al") result,
            options(nomem, nostack, preserves_flags)
        );
    }
    result
}

/// Write a byte to `port`.
///
/// # Safety
///
/// The port must exist and be writable; an absent or locked port faults the
/// CPU.
#[cfg(target_arch = "x86_64")]
#[inline]
pub unsafe fn outb(port: u16, value: u8) {
    unsafe {
        asm!(
            "out dx, al",
            in("dx") port,
            in("al") value,
            options(nomem, nostack, preserves_flags)
        );
    }
}

/// Read a halfword from `port`.
///
/// # Safety
///
/// The port must exist and be readable; an absent or locked port faults the
/// CPU.
#[cfg(target_arch = "x86_64")]
#[inline]
#[must_use]
pub unsafe fn inw(port: u16) -> u16 {
    let result: u16;
    unsafe {
        asm!(
            "in ax, dx",
            in("dx") port,
            out("ax") result,
            options(nomem, nostack, preserves_flags)
        );
    }
    result
}

/// Write a halfword to `port`.
///
/// # Safety
///
/// The port must exist and be writable; an absent or locked port faults the
/// CPU.
#[cfg(target_arch = "x86_64")]
#[inline]
pub unsafe fn outw(port: u16, value: u16) {
    unsafe {
        asm!(
            "out dx, ax",
            in("dx") port,
            in("ax") value,
            options(nomem, nostack, preserves_flags)
        );
    }
}

/// Read a dword from `port`.
///
/// # Safety
///
/// The port must exist and be readable; an absent or locked port faults the
/// CPU.
#[cfg(target_arch = "x86_64")]
#[inline]
#[must_use]
pub unsafe fn inl(port: u16) -> u32 {
    let result: u32;
    unsafe {
        asm!(
            "in eax, dx",
            in("dx") port,
            out("eax") result,
            options(nomem, nostack, preserves_flags)
        );
    }
    result
}

/// Write a dword to `port`.
///
/// # Safety
///
/// The port must exist and be writable; an absent or locked port faults the
/// CPU.
#[cfg(target_arch = "x86_64")]
#[inline]
pub unsafe fn outl(port: u16, value: u32) {
    unsafe {
        asm!(
            "out dx, eax",
            in("dx") port,
            in("eax") value,
            options(nomem, nostack, preserves_flags)
        );
    }
}

/// Pause the CPU until the I/O device has caught up.
///
/// # Safety
///
/// Port 0x80 must be accessible; on platforms where it is not, this faults
/// the CPU.
#[cfg(target_arch = "x86_64")]
#[inline]
pub unsafe fn io_wait() {
    unsafe {
        outb(0x80, 0);
    }
}

// Stubs for non-Intel targets so the pure parts of the tree compile.
#[cfg(not(target_arch = "x86_64"))]
#[inline]
pub unsafe fn inb(_port: u16) -> u8 {
    0
}

#[cfg(not(target_arch = "x86_64"))]
#[inline]
pub unsafe fn outb(_port: u16, _value: u8) {}

#[cfg(not(target_arch = "x86_64"))]
#[inline]
pub unsafe fn inw(_port: u16) -> u16 {
    0
}

#[cfg(not(target_arch = "x86_64"))]
#[inline]
pub unsafe fn outw(_port: u16, _value: u16) {}

#[cfg(not(target_arch = "x86_64"))]
#[inline]
pub unsafe fn inl(_port: u16) -> u32 {
    0
}

#[cfg(not(target_arch = "x86_64"))]
#[inline]
pub unsafe fn outl(_port: u16, _value: u32) {}

#[cfg(not(target_arch = "x86_64"))]
#[inline]
pub unsafe fn io_wait() {}
