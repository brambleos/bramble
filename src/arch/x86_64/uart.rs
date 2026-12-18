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
//! Transmit is queued as soon as the interrupt is live: `putc` puts the byte
//! in a ring and returns, and the transmitter-empty interrupt moves 16 bytes
//! at a time into the FIFO. At 115200 baud a character takes 87 us on the
//! wire, so a caller that waited for each one paid 7 ms for an 80-column
//! line. A full ring drops and counts; nobody waits for a serial line. Panic
//! and fault reports call [`sync_output`] first and then write polled.
//!
//! Cost: a lock and a store per byte queued; while there is output, one
//! interrupt of about 17 port writes per 16 characters (720 a second at
//! most). On receive, one interrupt per FIFO trigger (one byte at trigger level 1, or the
//! character timeout), on core 0, where the console reader runs; no core
//! polls the port once the line is routed.

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::sync::SpinLock;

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
/// IER bit 1, ETBEI: interrupt when the transmit FIFO has emptied.
const IER_ETBEI: u8 = 1 << 1;
/// LSR bit 5, THRE: the transmit FIFO is empty, so it takes [`FIFO`] bytes.
const LSR_THRE: u8 = 1 << 5;
/// Transmit FIFO depth (PC16550D).
const FIFO: usize = 16;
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

/// Transmit ring: the Pi's ring is 16 KiB; a boot log here is longer.
const TX_LEN: usize = 64 << 10;

struct Tx {
    buf: [u8; TX_LEN],
    head: usize,
    len: usize,
    /// ETBEI is set and an interrupt is owed, so a push need not touch the port.
    busy: bool,
    /// When a full FIFO was handed over, for the measured character time; 0 = none.
    began: u64,
}

static TX: SpinLock<Tx> = SpinLock::new(Tx { buf: [0; TX_LEN], head: 0, len: 0, busy: false, began: 0 });
/// Output goes through the ring.
static QUEUED: AtomicBool = AtomicBool::new(false);
/// No port answers: output is discarded without touching it.
static ABSENT: AtomicBool = AtomicBool::new(false);
static TX_SENT: AtomicU64 = AtomicU64::new(0);
static TX_DROPPED: AtomicU64 = AtomicU64::new(0);
/// Full FIFOs timed from hand-over to empty, and the ticks they took.
static TX_TIMED: AtomicU64 = AtomicU64::new(0);
static TX_TICKS: AtomicU64 = AtomicU64::new(0);

/// Write IER: receive as the boot left it, transmit as asked.
fn set_ier(tx: bool) {
    let rx = if RX_IRQ_ON.load(Ordering::Relaxed) { IER_ERBFI } else { 0 };
    unsafe { port::outb(PORT + IER, rx | if tx { IER_ETBEI } else { 0 }) };
}

impl Tx {
    fn pop(&mut self) -> u8 {
        let b = self.buf[self.head];
        self.head = (self.head + 1) % TX_LEN;
        self.len -= 1;
        b
    }

    /// One FIFO's worth if the last has gone. Never waits.
    fn fill(&mut self) {
        if unsafe { port::inb(PORT + LSR) } & LSR_THRE == 0 {
            return;
        }
        let now = crate::timer::now();
        if self.began != 0 {
            TX_TIMED.fetch_add(1, Ordering::Relaxed);
            TX_TICKS.fetch_add(now.saturating_sub(self.began), Ordering::Relaxed);
        }
        let n = self.len.min(FIFO);
        for _ in 0..n {
            let b = self.pop();
            unsafe { port::outb(PORT, b) };
        }
        TX_SENT.fetch_add(n as u64, Ordering::Relaxed);
        self.began = if n == FIFO { now } else { 0 };
    }
}

/// Characters sent from the ring, dropped on a full ring, still waiting, and
/// the measured time of one character on the wire in nanoseconds (0 = not
/// measured yet).
pub fn tx_stats() -> (u64, u64, usize, u64) {
    let timed = TX_TIMED.load(Ordering::Relaxed);
    let ns = crate::timer::ticks_to_us(TX_TICKS.load(Ordering::Relaxed)) * 1000;
    let waiting = TX.try_lock().map_or(0, |t| t.len);
    let each = ns.checked_div(timed * FIFO as u64).unwrap_or(0);
    (TX_SENT.load(Ordering::Relaxed), TX_DROPPED.load(Ordering::Relaxed), waiting, each)
}

/// Bring the port up: 115200 8N1 with FIFOs (serial.rs), every interrupt
/// source off until the vector is routed.
pub fn init() {
    serial::COM1.init();
    unsafe { port::outb(PORT + IER, 0) };
    // A missing port floats: every register reads all ones.
    ABSENT.store(unsafe { port::inb(PORT + LSR) } == 0xFF, Ordering::Relaxed);
}

/// False if nothing answers at COM1.
pub fn present() -> bool {
    !ABSENT.load(Ordering::Relaxed)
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
    queue_output();
}

/// Interrupts taken, bytes queued and bytes dropped since boot.
pub fn rx_stats() -> (usize, usize, usize) {
    (
        RX_IRQS.load(Ordering::Relaxed),
        RX_BYTES.load(Ordering::Relaxed),
        RX_DROPPED.load(Ordering::Relaxed),
    )
}

/// Queue output from here on. Only the interrupt empties the ring, so this
/// does nothing until the line is routed.
pub fn queue_output() {
    if RX_IRQ_ON.load(Ordering::Acquire) {
        QUEUED.store(true, Ordering::Release);
    }
}

/// Whether the idle loop must keep coming back to send output. Never: the
/// interrupt does it.
pub fn pending() -> bool {
    false
}

/// Nothing to do from the loops, for the same reason.
pub fn drain() {}

/// Send what is queued and write polled from now on: for a panic, a fault
/// report and a restart, where no interrupt may come.
pub fn sync_output() {
    QUEUED.store(false, Ordering::Release);
    let Some(mut tx) = TX.try_lock() else { return };
    while tx.len > 0 {
        let b = tx.pop();
        put_now(b);
    }
    tx.busy = false;
    set_ier(false);
}

/// Send one byte. No output post-processing here: the kernel console and the
/// terminal layers expand `\n` to `\r\n` themselves before calling this, as
/// on every other board, and translating here too put a second carriage
/// return on the wire for every line (`\r\r\n`).
pub fn putc(b: u8) {
    if ABSENT.load(Ordering::Relaxed) {
        return;
    }
    put(b);
}

fn put(b: u8) {
    if !QUEUED.load(Ordering::Acquire) {
        return put_now(b);
    }
    // The lock masks interrupts, so this core's handler cannot spin on it.
    let mut tx = TX.lock();
    if tx.len == TX_LEN {
        // One look at the port now and then, in case an interrupt was lost.
        if TX_DROPPED.fetch_add(1, Ordering::Relaxed) % 1024 == 0 {
            tx.fill();
        }
        return;
    }
    let at = (tx.head + tx.len) % TX_LEN;
    tx.buf[at] = b;
    tx.len += 1;
    if !tx.busy {
        // Idle transmitter: hand it the byte and ask to be told when it has
        // gone. If it is still busy, the interrupt comes all the same.
        tx.busy = true;
        tx.fill();
        set_ier(true);
    }
}

fn put_now(b: u8) {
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
            IIR_THRE => send_next(),
            _ => {}
        }
    }
    // Still asking after MAX_SOURCES: drop the line and raise it again, so
    // the edge-triggered input sees the rest.
    let tx = TX.lock();
    unsafe { port::outb(PORT + IER, 0) };
    set_ier(tx.busy);
}

/// The FIFO has emptied: the next 16 bytes, or stop asking.
fn send_next() {
    let mut tx = TX.lock();
    if tx.len == 0 {
        tx.began = 0;
        if tx.busy {
            tx.busy = false;
            set_ier(false);
        }
        return;
    }
    tx.fill();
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
