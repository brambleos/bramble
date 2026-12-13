use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};

use crate::sync::SpinLock;
use crate::{board, cpu, mailbox, mmio::Mmio};

const UART: Mmio = unsafe { Mmio::new(board::UART_BASE) };

const DR: usize = 0x00;
const FR: usize = 0x18;
const IBRD: usize = 0x24;
const FBRD: usize = 0x28;
const LCRH: usize = 0x2C;
const CR: usize = 0x30;
const IMSC: usize = 0x38;
const ICR: usize = 0x44;

const FR_RXFE: u32 = 1 << 4;
const FR_TXFF: u32 = 1 << 5;
const INT_RX: u32 = 1 << 4;
const INT_RT: u32 = 1 << 6;

const UART_CLOCK_ID: u32 = 2;
const DEFAULT_CLOCK: u32 = 48_000_000;
const BAUD: u64 = 115_200;
const TX_SPIN_LIMIT: u32 = 1_000_000;

const RX_LEN: usize = 256;
static RX: [AtomicU8; RX_LEN] = [const { AtomicU8::new(0) }; RX_LEN];
static RX_HEAD: AtomicUsize = AtomicUsize::new(0);
static RX_TAIL: AtomicUsize = AtomicUsize::new(0);
static RX_PAUSED: AtomicBool = AtomicBool::new(false);

const TX_LEN: usize = 16 << 10;

struct Tx {
    buf: [u8; TX_LEN],
    head: usize,
    len: usize,
}

static TX: SpinLock<Tx> = SpinLock::new(Tx { buf: [0; TX_LEN], head: 0, len: 0 });
static QUEUED: AtomicBool = AtomicBool::new(false);
static PENDING: AtomicBool = AtomicBool::new(false);
static DROPPED: AtomicU64 = AtomicU64::new(0);

#[cfg(any(feature = "pi3", feature = "pi4"))]
fn route_pins() {
    const GPIO: Mmio = unsafe { Mmio::new(board::GPIO_BASE) };
    const GPFSEL1: usize = 0x04;
    const GPFSEL3: usize = 0x0C;
    const ALT0: u32 = 0b100;
    let fsel1 = GPIO.read(GPFSEL1) & !((7 << 12) | (7 << 15));
    GPIO.write(GPFSEL1, fsel1 | (ALT0 << 12) | (ALT0 << 15));
    GPIO.write(GPFSEL3, GPIO.read(GPFSEL3) & !((7 << 6) | (7 << 9)));
}

#[cfg(any(feature = "pi5", feature = "virt"))]
fn route_pins() {}

pub fn init() {
    UART.write(CR, 0);
    let clock = mailbox::clock_rate(UART_CLOCK_ID).unwrap_or(DEFAULT_CLOCK);
    route_pins();
    let divisor = (4 * clock as u64 + BAUD / 2) / BAUD;
    UART.write(ICR, 0x7ff);
    UART.write(IBRD, (divisor >> 6) as u32);
    UART.write(FBRD, (divisor & 0x3f) as u32);
    UART.write(LCRH, (0b11 << 5) | (1 << 4));
    UART.write(IMSC, INT_RX | INT_RT);
    UART.write(CR, (1 << 0) | (1 << 8) | (1 << 9));
}

fn room() -> bool {
    UART.read(FR) & FR_TXFF == 0
}

impl Tx {
    fn push(&mut self, b: u8) -> bool {
        if self.len == TX_LEN {
            return false;
        }
        self.buf[(self.head + self.len) % TX_LEN] = b;
        self.len += 1;
        true
    }

    fn send(&mut self) {
        while self.len > 0 && room() {
            UART.write(DR, self.buf[self.head] as u32);
            self.head = (self.head + 1) % TX_LEN;
            self.len -= 1;
        }
        if self.len == 0 {
            self.note_dropped();
        }
        PENDING.store(self.len > 0, Ordering::Relaxed);
    }

    fn note_dropped(&mut self) {
        let n = DROPPED.swap(0, Ordering::Relaxed);
        if n == 0 {
            return;
        }
        let mut digits = [0u8; 20];
        let mut k = digits.len();
        let mut v = n;
        loop {
            k -= 1;
            digits[k] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        for &b in b"\r\nuart: ".iter().chain(&digits[k..]).chain(b" bytes of log output were dropped\r\n") {
            self.push(b);
        }
        PENDING.store(true, Ordering::Relaxed);
    }
}

pub fn queue_output() {
    QUEUED.store(true, Ordering::Release);
}

pub fn pending() -> bool {
    PENDING.load(Ordering::Relaxed)
}

pub fn drain() {
    if !pending() {
        return;
    }
    if let Some(mut tx) = TX.try_lock() {
        tx.send();
    }
}

pub fn sync_output() {
    QUEUED.store(false, Ordering::Release);
    let Some(mut tx) = TX.try_lock() else { return };
    while tx.len > 0 {
        let b = tx.buf[tx.head];
        tx.head = (tx.head + 1) % TX_LEN;
        tx.len -= 1;
        put_now(b);
    }
    PENDING.store(false, Ordering::Relaxed);
}

pub fn putc(b: u8) {
    if QUEUED.load(Ordering::Acquire)
        && let Some(mut tx) = TX.try_lock()
    {
        tx.send();
        if tx.len == 0 && room() {
            UART.write(DR, b as u32);
        } else if tx.push(b) {
            PENDING.store(true, Ordering::Relaxed);
        } else {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
        return;
    }
    put_now(b);
}

fn put_now(b: u8) {
    let mut spins = 0;
    while UART.read(FR) & FR_TXFF != 0 {
        spins += 1;
        if spins > TX_SPIN_LIMIT {
            return;
        }
        core::hint::spin_loop();
    }
    UART.write(DR, b as u32);
}

pub fn on_irq() {
    UART.write(ICR, INT_RX | INT_RT);
    while UART.read(FR) & FR_RXFE == 0 {
        let head = RX_HEAD.load(Ordering::Relaxed);
        let next = (head + 1) % RX_LEN;
        if next == RX_TAIL.load(Ordering::Acquire) {
            RX_PAUSED.store(true, Ordering::Relaxed);
            UART.write(IMSC, 0);
            return;
        }
        RX[head].store(UART.read(DR) as u8, Ordering::Relaxed);
        RX_HEAD.store(next, Ordering::Release);
    }
}

#[allow(dead_code)]
pub fn has_input() -> bool {
    RX_TAIL.load(Ordering::Relaxed) != RX_HEAD.load(Ordering::Acquire)
}

#[allow(dead_code)]
pub fn read_byte() -> Option<u8> {
    let tail = RX_TAIL.load(Ordering::Relaxed);
    if tail == RX_HEAD.load(Ordering::Acquire) {
        return None;
    }
    let b = RX[tail].load(Ordering::Relaxed);
    let tail = (tail + 1) % RX_LEN;
    RX_TAIL.store(tail, Ordering::Release);
    let used = (RX_HEAD.load(Ordering::Acquire) + RX_LEN - tail) % RX_LEN;
    if RX_PAUSED.load(Ordering::Relaxed) && used <= RX_LEN / 2 {
        let daif = cpu::irq_save();
        RX_PAUSED.store(false, Ordering::Relaxed);
        UART.write(IMSC, INT_RX | INT_RT);
        on_irq();
        cpu::irq_restore(daif);
    }
    Some(b)
}
