//! 16550 UART console.

use core::hint::spin_loop;
use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};

use super::port;

const LSR: u16 = 5;
const FCR: u16 = 2;
const IER: u16 = 1;
/// Divisor high byte; shares its offset with IER while DLAB is set.
const DLR_HIGH: u16 = 1;
const LCR: u16 = 3;
const MCR: u16 = 4;
const SCR: u16 = 7;

const LSR_THRE: u8 = 1 << 5;
const SCR_VALUE: u8 = 0x55;
const SCR_CHECK: u8 = 0xAA;

/// Bounded poll count for the transmitter-empty bit; the write is dropped
/// past it rather than stalling.
const THRE_TIMEOUT: u32 = 100_000;
/// Bounded spin count for the console lock; past it a writer goes ahead
/// anyway, so a panic on one core while another holds the lock cannot
/// deadlock the rest.
const LOCK_SPIN_LIMIT: u32 = 10_000;

/// Serialiser for write_str: any core may print.
static CONSOLE_LOCK: AtomicBool = AtomicBool::new(false);

fn console_lock() -> bool {
    if CONSOLE_LOCK
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_ok()
    {
        return true;
    }
    for _ in 0..LOCK_SPIN_LIMIT {
        spin_loop();
        if CONSOLE_LOCK
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            return true;
        }
    }
    false
}

fn console_unlock() {
    CONSOLE_LOCK.store(false, Ordering::Release);
}

/// A 16550-compatible UART at a fixed port base.
#[derive(Clone, Copy)]
pub struct Serial {
    base: u16,
}

/// COM1.
pub const COM1: Serial = Serial { base: 0x3F8 };

impl Serial {
    /// True if a serial port answers on the base: a missing port reads the
    /// LSR as all ones, and the scratch register must round-trip two
    /// different values.
    pub fn present(&self) -> bool {
        unsafe {
            if port::inb(self.base + LSR) == 0xFF {
                return false;
            }
            port::outb(self.base + SCR, SCR_VALUE);
            let first = port::inb(self.base + SCR);
            port::outb(self.base + SCR, SCR_CHECK);
            let second = port::inb(self.base + SCR);
            first == SCR_VALUE && second == SCR_CHECK
        }
    }

    /// Configure 115200 8N1 with FIFOs.
    pub fn init(&self) {
        unsafe {
            port::outb(self.base + IER, 0x00);
            // Divisor latch: 1.8432 MHz / 115200 = 16.
            port::outb(self.base + LCR, 0x80);
            port::outb(self.base, 16);
            port::outb(self.base + DLR_HIGH, 0x00);
            // 8N1, divisor latch off.
            port::outb(self.base + LCR, 0x03);
            // Enable FIFOs and clear them.
            port::outb(self.base + FCR, 0x07);
            // DTR and RTS.
            port::outb(self.base + MCR, 0x03);
        }
    }

    /// Write one byte, waiting at most `THRE_TIMEOUT` polls for the
    /// transmitter to be empty.
    pub fn write_byte(&self, byte: u8) {
        unsafe {
            for _ in 0..THRE_TIMEOUT {
                if port::inb(self.base + LSR) & LSR_THRE != 0 {
                    break;
                }
            }
            port::outb(self.base, byte);
        }
    }

    /// Write a string, turning newlines into CRLF. Bytes pass through
    /// unchanged, so UTF-8 is preserved. Held under the console lock across
    /// the whole string so output from different cores is not interleaved;
    /// the wait is bounded.
    pub fn write_str(&self, s: &str) {
        let held = console_lock();
        for b in s.bytes() {
            match b {
                b'\n' => {
                    self.write_byte(b'\r');
                    self.write_byte(b'\n');
                }
                b => self.write_byte(b),
            }
        }
        if held {
            console_unlock();
        }
    }
}

impl fmt::Write for Serial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let this: &Serial = &*self;
        this.write_str(s);
        Ok(())
    }
}
