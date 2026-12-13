//! Emulator exit for QEMU tests: isa-debug-exit at port 0xf4, whose status
//! mapping makes QEMU exit with (value << 1) | 1, so we write the inverse of
//! the code the Pi semihosting path would report (docs/arch.md).

use super::port;

pub fn exit(code: u32) -> ! {
    unsafe {
        port::outb(0xf4, ((code << 1) | 1) as u8);
    }
    crate::arch::x86_64::entry::halt()
}
