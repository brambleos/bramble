//! 16550 UART as the shared console expects it (crate::uart). The Wyse build
//! has no PL011 and no mailbox; this is the COM1 port from serial.rs, driven
//! through port.rs. Output matches the Pi console API byte for byte.
//!
//! Receive is polled until the boot routes COM1 through the I/O APIC, then
//! [`enable_rx_irq`] turns on the received-data interrupt and from that point
//! only [`on_irq`] touches the receiver: it drains the FIFO into the ring and
//! readers take bytes from the ring alone. Two readers of RBR would race (the
//! interrupt can land between a poll's LSR check and its RBR read and take the
//! byte), so the poll stops the moment the interrupt path starts.
//!
//! Cost: one interrupt per FIFO trigger (one byte at trigger level 1, or the
//! character timeout), on core 0, where the console reader runs; no core
//! polls the port once the line is routed.

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::port;
use super::serial;

/// COM1 port base; serial.rs owns the same address but does not expose it.
const PORT: u16 = 0x3F8;

/// Register offsets (PC16550D datasheet, table 2).
const RBR: u16 = 0;
const IER: u16 = 1;
const IIR: u16 = 2;
const MCR: u16 = 4;
const LSR: u16 = 5;
const MSR: u16 = 6;

/// LSR bit 0, Data Ready: at least one byte is in RBR or the receive FIFO.
const LSR_DR: u8 = 1 << 0;
/// IER bit 0, ERBFI: interrupt on received data available and on the FIFO
/// character timeout.
const IER_ERBFI: u8 = 1 << 0;
/// MCR: DTR (bit 0), RTS (bit 1) and OUT2 (bit 3). On PC-compatible boards
/// OUT2 gates the port's interrupt output onto the ISA IRQ line; without it
/// the I/O APIC never sees the port.
const MCR_DTR_RTS_OUT2: u8 = 0x0B;

/// IIR bit 0: set when no interrupt is pending (0 = pending, 1 = none).
const IIR_NO_PENDING: u8 = 1;
/// IIR bits 3:1, the interrupt identification, in priority order.
const IIR_ID: u8 = 0x0E;
const IIR_LINE_STATUS: u8 = 0x06;
const IIR_RX_DATA: u8 = 0x04;
const IIR_RX_TIMEOUT: u8 = 0x0C;
const IIR_THRE: u8 = 0x02;
const IIR_MODEM: u8 = 0x00;

/// Bounds for one interrupt. A sound port clears its source well inside
/// them (16-byte FIFO); they only stop a port that never clears (a missing
/// port reads all ones) from holding core 0 in the handler.
const MAX_SOURCES: usize = 64;
const MAX_BYTES: usize = 256;

/// A 4096-deep byte ring, one producer (the receive interrupt, or the poll
/// before it) and one consumer (the console read).
const RX_LEN: usize = 4096;
static RX: [AtomicUsize; RX_LEN] = [const { AtomicUsize::new(0) }; RX_LEN];
static RX_HEAD: AtomicUsize = AtomicUsize::new(0);
static RX_TAIL: AtomicUsize = AtomicUsize::new(0);

/// Set once the receive interrupt owns the receiver.
static RX_IRQ_ON: AtomicBool = AtomicBool::new(false);
/// Interrupts taken, bytes queued, bytes dropped on a full ring.
static RX_IRQS: AtomicUsize = AtomicUsize::new(0);
static RX_BYTES: AtomicUsize = AtomicUsize::new(0);
static RX_DROPPED: AtomicUsize = AtomicUsize::new(0);

/// Bring the port up: 115200 8N1 with FIFOs (serial.rs), every interrupt
/// source off until the vector is routed.
pub fn init() {
    serial::COM1.init();
    unsafe { port::outb(PORT + IER, 0) };
}

/// Hand the receiver to the interrupt path. Call once, after COM1's line is
/// routed to a vector whose handler calls [`on_irq`]. Bytes already waiting
/// raise the interrupt as soon as ERBFI is set, so nothing typed early is
/// lost.
pub fn enable_rx_irq() {
    RX_IRQ_ON.store(true, Ordering::Release);
    unsafe {
        port::outb(PORT + MCR, MCR_DTR_RTS_OUT2);
        port::outb(PORT + IER, IER_ERBFI);
    }
}

/// Interrupts taken, bytes queued and bytes dropped since boot.
pub fn rx_stats() -> (usize, usize, usize) {
    (
        RX_IRQS.load(Ordering::Relaxed),
        RX_BYTES.load(Ordering::Relaxed),
        RX_DROPPED.load(Ordering::Relaxed),
    )
}

pub fn queue_output() {}

pub fn pending() -> bool {
    false
}

pub fn drain() {
    while has_input() {
        let _ = read_byte();
    }
}

/// 16550 has no FIFO-depth read-back worth polling mid-write; the transmitter
/// is drained byte by byte, so this is a no-op kept for API parity.
pub fn sync_output() {}

pub fn putc(b: u8) {
    if b == b'\n' {
        serial::COM1.write_byte(b'\r');
    }
    serial::COM1.write_byte(b);
}

/// Called from the COM1 vector handler. Services every pending source in
/// priority order until the port reports none: the line is edge-triggered,
/// so a source left set would never interrupt again.
pub fn on_irq() {
    RX_IRQS.fetch_add(1, Ordering::Relaxed);
    for _ in 0..MAX_SOURCES {
        let iir = unsafe { port::inb(PORT + IIR) };
        if iir & IIR_NO_PENDING != 0 {
            return;
        }
        match iir & IIR_ID {
            // Reading LSR clears an overrun, parity, framing or break report.
            IIR_LINE_STATUS => {
                let _ = unsafe { port::inb(PORT + LSR) };
            }
            IIR_RX_DATA | IIR_RX_TIMEOUT => drain_fifo(),
            // Reading MSR clears a modem-status change (not enabled, but a
            // port left in an odd state can still report one).
            IIR_MODEM => {
                let _ = unsafe { port::inb(PORT + MSR) };
            }
            // Reading IIR has already cleared a transmitter-empty report.
            IIR_THRE => {}
            _ => {}
        }
    }
}

/// Move every byte the FIFO holds into the ring, checking LSR.DR before each
/// RBR read so no read ever takes a stale holding register.
fn drain_fifo() {
    for _ in 0..MAX_BYTES {
        if unsafe { port::inb(PORT + LSR) } & LSR_DR == 0 {
            return;
        }
        push(unsafe { port::inb(PORT + RBR) });
    }
}

/// Producer side of the ring; on overflow the byte is dropped and counted.
fn push(byte: u8) {
    let head = RX_HEAD.load(Ordering::Relaxed);
    let next = (head + 1) % RX_LEN;
    if next == RX_TAIL.load(Ordering::Acquire) {
        RX_DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    RX[head].store(byte as usize, Ordering::Relaxed);
    RX_HEAD.store(next, Ordering::Release);
    RX_BYTES.fetch_add(1, Ordering::Relaxed);
}

/// Before the interrupt owns the receiver, a byte still sitting in the port.
fn polled() -> bool {
    !RX_IRQ_ON.load(Ordering::Acquire) && unsafe { port::inb(PORT + LSR) } & LSR_DR != 0
}

pub fn has_input() -> bool {
    RX_TAIL.load(Ordering::Acquire) != RX_HEAD.load(Ordering::Acquire) || polled()
}

pub fn read_byte() -> Option<u8> {
    let tail = RX_TAIL.load(Ordering::Relaxed);
    if tail != RX_HEAD.load(Ordering::Acquire) {
        let b = RX[tail].load(Ordering::Relaxed) as u8;
        RX_TAIL.store((tail + 1) % RX_LEN, Ordering::Release);
        return Some(b);
    }
    if polled() {
        return Some(unsafe { port::inb(PORT + RBR) });
    }
    None
}
