use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering};

use crate::dma;
use crate::mmio::Mmio;

const BASE: usize = 0x0a00_0000;
const SLOTS: usize = 32;
const STRIDE: usize = 0x200;
const MAGIC: u32 = 0x7472_6976;
const ENTROPY: u32 = 4;

const VERSION: usize = 0x004;
const DEVICE_ID: usize = 0x008;
const DEVICE_FEATURES: usize = 0x010;
const DEVICE_FEATURES_SEL: usize = 0x014;
const DRIVER_FEATURES: usize = 0x020;
const DRIVER_FEATURES_SEL: usize = 0x024;
const GUEST_PAGE_SIZE: usize = 0x028;
const QUEUE_SEL: usize = 0x030;
const QUEUE_NUM_MAX: usize = 0x034;
const QUEUE_NUM: usize = 0x038;
const QUEUE_ALIGN: usize = 0x03c;
const QUEUE_PFN: usize = 0x040;
const QUEUE_READY: usize = 0x044;
const QUEUE_NOTIFY: usize = 0x050;
const STATUS: usize = 0x070;
const QUEUE_DESC: usize = 0x080;
const QUEUE_AVAIL: usize = 0x090;
const QUEUE_USED: usize = 0x0a0;

const ACKNOWLEDGE: u32 = 1;
const DRIVER: u32 = 2;
const DRIVER_OK: u32 = 4;
const FEATURES_OK: u32 = 8;
const F_VERSION_1: u32 = 1;

const PAGE: usize = 4096;
const SIZE: usize = 2;
const LEN: usize = 64;
const DESC_WRITE: u16 = 2;
const AVAIL_NO_INTERRUPT: u16 = 1;

static AT: AtomicUsize = AtomicUsize::new(0);
static RING: AtomicUsize = AtomicUsize::new(0);
static USED_IDX: AtomicU16 = AtomicU16::new(0);
static AVAIL_IDX: AtomicU16 = AtomicU16::new(0);
static WAITING: AtomicBool = AtomicBool::new(false);

fn r16(a: usize) -> u16 {
    unsafe { read_volatile(a as *const u16) }
}

fn w16(a: usize, v: u16) {
    unsafe { write_volatile(a as *mut u16, v) }
}

fn avail(ring: usize) -> usize {
    ring + 16 * SIZE
}

fn used(ring: usize) -> usize {
    (avail(ring) + 6 + 2 * SIZE).next_multiple_of(PAGE)
}

fn buf(ring: usize) -> usize {
    used(ring) + 256
}

pub fn start() -> Option<usize> {
    if !cfg!(feature = "virt") {
        return None;
    }
    for slot in 0..SLOTS {
        let at = BASE + slot * STRIDE;
        let m = unsafe { Mmio::new(at) };
        let (magic, version, id) = (m.read(0), m.read(VERSION), m.read(DEVICE_ID));
        if magic != MAGIC || !(1..=2).contains(&version) || id != ENTROPY {
            continue;
        }
        if open(m, version == 1) {
            AT.store(at, Ordering::Release);
            ask();
            return Some(at);
        }
    }
    None
}

fn open(m: Mmio, legacy: bool) -> bool {
    m.write(STATUS, 0);
    m.write(STATUS, ACKNOWLEDGE);
    m.write(STATUS, ACKNOWLEDGE | DRIVER);
    m.write(DRIVER_FEATURES_SEL, 0);
    m.write(DRIVER_FEATURES, 0);
    if legacy {
        m.write(GUEST_PAGE_SIZE, PAGE as u32);
    } else {
        m.write(DEVICE_FEATURES_SEL, 1);
        if m.read(DEVICE_FEATURES) & F_VERSION_1 == 0 {
            return false;
        }
        m.write(DRIVER_FEATURES_SEL, 1);
        m.write(DRIVER_FEATURES, F_VERSION_1);
        m.write(STATUS, ACKNOWLEDGE | DRIVER | FEATURES_OK);
        if m.read(STATUS) & FEATURES_OK == 0 {
            return false;
        }
    }
    m.write(QUEUE_SEL, 0);
    if (m.read(QUEUE_NUM_MAX) as usize) < SIZE {
        return false;
    }
    let Some(ring) = dma::alloc(PAGE * 2, PAGE) else { return false };
    m.write(QUEUE_NUM, SIZE as u32);
    w16(avail(ring), AVAIL_NO_INTERRUPT);
    if legacy {
        m.write(QUEUE_ALIGN, PAGE as u32);
        m.write(QUEUE_PFN, (ring / PAGE) as u32);
    } else {
        for (reg, addr) in [(QUEUE_DESC, ring), (QUEUE_AVAIL, avail(ring)), (QUEUE_USED, used(ring))] {
            m.write(reg, addr as u32);
            m.write(reg + 4, (addr as u64 >> 32) as u32);
        }
        m.write(QUEUE_READY, 1);
    }
    dma::write64(ring, buf(ring) as u64);
    dma::write32(ring + 8, LEN as u32);
    w16(ring + 12, DESC_WRITE);
    w16(ring + 14, 0);
    RING.store(ring, Ordering::Release);
    m.write(STATUS, ACKNOWLEDGE | DRIVER | if legacy { 0 } else { FEATURES_OK } | DRIVER_OK);
    true
}

fn ask() {
    let (at, ring) = (AT.load(Ordering::Acquire), RING.load(Ordering::Acquire));
    if at == 0 || ring == 0 || WAITING.load(Ordering::Acquire) {
        return;
    }
    let idx = AVAIL_IDX.load(Ordering::Relaxed);
    w16(avail(ring) + 4 + 2 * (idx as usize % SIZE), 0);
    dma::publish();
    w16(avail(ring) + 2, idx.wrapping_add(1));
    AVAIL_IDX.store(idx.wrapping_add(1), Ordering::Relaxed);
    WAITING.store(true, Ordering::Release);
    dma::publish();
    unsafe { Mmio::new(at) }.write(QUEUE_NOTIFY, 0);
}

pub fn read(out: &mut [u32]) -> usize {
    let ring = RING.load(Ordering::Acquire);
    if ring == 0 || !WAITING.load(Ordering::Acquire) {
        ask();
        return 0;
    }
    let seen = USED_IDX.load(Ordering::Relaxed);
    if r16(used(ring) + 2) == seen {
        return 0;
    }
    dma::publish();
    let e = used(ring) + 4 + 8 * (seen as usize % SIZE);
    let len = (dma::read32(e + 4) as usize).min(LEN);
    USED_IDX.store(seen.wrapping_add(1), Ordering::Relaxed);
    let n = (len / 4).min(out.len());
    let b = buf(ring);
    for (i, w) in out[..n].iter_mut().enumerate() {
        *w = dma::read32(b + 4 * i);
        dma::write32(b + 4 * i, 0);
    }
    WAITING.store(false, Ordering::Release);
    ask();
    n
}
