use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::{copy_nonoverlapping, read_volatile, write_volatile};

use crate::dma;
use crate::mmio::Mmio;

const BASE: usize = 0x0a00_0000;
const SLOTS: usize = 32;
const STRIDE: usize = 0x200;
const MAGIC: u32 = 0x7472_6976;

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
const CONFIG: usize = 0x100;

const ACKNOWLEDGE: u32 = 1;
const DRIVER: u32 = 2;
const DRIVER_OK: u32 = 4;
const FEATURES_OK: u32 = 8;

const F_MAC: u32 = 1 << 5;
const F_STATUS: u32 = 1 << 16;
const F_VERSION_1: u32 = 1;

const PAGE: usize = 4096;
const RX_SLOTS: u16 = 64;
const TX_SLOTS: u16 = 32;
const BUF: usize = 1536;
const DESC_WRITE: u16 = 2;
const AVAIL_NO_INTERRUPT: u16 = 1;

fn read16(addr: usize) -> u16 {
    unsafe { read_volatile(addr as *const u16) }
}

fn write16(addr: usize, value: u16) {
    unsafe { write_volatile(addr as *mut u16, value) }
}

struct Queue {
    index: u32,
    size: u16,
    desc: usize,
    avail: usize,
    used: usize,
    bufs: usize,
    avail_idx: u16,
    used_idx: u16,
}

impl Queue {
    fn new(m: &Mmio, index: u32, want: u16, legacy: bool) -> Option<Self> {
        m.write(QUEUE_SEL, index);
        let max = m.read(QUEUE_NUM_MAX);
        if max == 0 {
            return None;
        }
        let size = want.min(max.min(u16::MAX as u32) as u16);
        let n = size as usize;
        let avail_off = 16 * n;
        let used_off = (avail_off + 6 + 2 * n).next_multiple_of(PAGE);
        let base = dma::alloc(used_off + 6 + 8 * n, PAGE)?;
        let bufs = dma::alloc(BUF * n, 64)?;
        m.write(QUEUE_NUM, n as u32);
        let q = Queue { index, size, desc: base, avail: base + avail_off, used: base + used_off, bufs, avail_idx: 0, used_idx: 0 };
        write16(q.avail, AVAIL_NO_INTERRUPT);
        if legacy {
            m.write(QUEUE_ALIGN, PAGE as u32);
            m.write(QUEUE_PFN, (base / PAGE) as u32);
        } else {
            for (reg, addr) in [(QUEUE_DESC, q.desc), (QUEUE_AVAIL, q.avail), (QUEUE_USED, q.used)] {
                m.write(reg, addr as u32);
                m.write(reg + 4, (addr as u64 >> 32) as u32);
            }
            m.write(QUEUE_READY, 1);
        }
        Some(q)
    }

    fn buf(&self, id: u16) -> usize {
        self.bufs + id as usize * BUF
    }

    fn set_desc(&self, id: u16, len: usize, flags: u16) {
        let d = self.desc + 16 * id as usize;
        dma::write64(d, self.buf(id) as u64);
        dma::write32(d + 8, len as u32);
        write16(d + 12, flags);
        write16(d + 14, 0);
    }

    fn offer(&mut self, id: u16) {
        write16(self.avail + 4 + 2 * (self.avail_idx % self.size) as usize, id);
        self.avail_idx = self.avail_idx.wrapping_add(1);
    }

    fn publish(&self, m: &Mmio) {
        dma::publish();
        write16(self.avail + 2, self.avail_idx);
        dma::publish();
        m.write(QUEUE_NOTIFY, self.index);
    }

    fn take(&mut self) -> Option<(u16, usize)> {
        if read16(self.used + 2) == self.used_idx {
            return None;
        }
        dma::publish();
        let e = self.used + 4 + 8 * (self.used_idx % self.size) as usize;
        let (id, len) = (dma::read32(e) as u16, dma::read32(e + 4) as usize);
        self.used_idx = self.used_idx.wrapping_add(1);
        (id < self.size).then_some((id, len))
    }
}

struct VirtioNet {
    m: Mmio,
    name: String,
    mac: [u8; 6],
    status: bool,
    hdr: usize,
    rx: Queue,
    tx: Queue,
    free: Vec<u16>,
}

unsafe impl Send for VirtioNet {}

impl VirtioNet {
    fn config(&self) -> (u32, u32) {
        (self.m.read(CONFIG), self.m.read(CONFIG + 4))
    }

    fn reclaim(&mut self) {
        while let Some((id, _)) = self.tx.take() {
            self.free.push(id);
        }
    }
}

impl super::Device for VirtioNet {
    fn name(&self) -> &str {
        &self.name
    }

    fn mac(&self) -> [u8; 6] {
        self.mac
    }

    fn link_up(&self) -> bool {
        !self.status || self.config().1 & 0x1_0000 != 0
    }

    fn transmit(&mut self, frame: &[u8]) -> bool {
        self.reclaim();
        if frame.len() + self.hdr > BUF {
            return false;
        }
        let Some(id) = self.free.pop() else { return false };
        let buf = self.tx.buf(id);
        dma::zero(buf, self.hdr);
        unsafe { copy_nonoverlapping(frame.as_ptr(), (buf + self.hdr) as *mut u8, frame.len()) };
        self.tx.set_desc(id, self.hdr + frame.len(), 0);
        self.tx.offer(id);
        self.tx.publish(&self.m);
        true
    }

    fn receive(&mut self) -> Option<Vec<u8>> {
        let (id, len) = self.rx.take()?;
        let len = len.clamp(self.hdr, BUF);
        let mut frame = alloc::vec![0u8; len - self.hdr];
        unsafe { copy_nonoverlapping((self.rx.buf(id) + self.hdr) as *const u8, frame.as_mut_ptr(), frame.len()) };
        self.rx.set_desc(id, BUF, DESC_WRITE);
        self.rx.offer(id);
        self.rx.publish(&self.m);
        Some(frame)
    }

    fn poll(&mut self, _now: u64) {
        self.reclaim();
    }
}

pub fn probe() {
    let mut count = 0;
    for slot in 0..SLOTS {
        let m = unsafe { Mmio::new(BASE + slot * STRIDE) };
        let (magic, version, id) = (m.read(0), m.read(VERSION), m.read(DEVICE_ID));
        if magic != MAGIC || !(1..=2).contains(&version) || id != 1 {
            continue;
        }
        match start(m, version == 1, format!("eth{count}")) {
            Some(dev) => {
                super::register(Box::new(dev));
                count += 1;
            }
            None => crate::println!("net: virtio-net at slot {slot} did not start"),
        }
    }
}

fn start(m: Mmio, legacy: bool, name: String) -> Option<VirtioNet> {
    m.write(STATUS, 0);
    m.write(STATUS, ACKNOWLEDGE);
    m.write(STATUS, ACKNOWLEDGE | DRIVER);
    m.write(DEVICE_FEATURES_SEL, 0);
    let offered = m.read(DEVICE_FEATURES);
    let low = offered & (F_MAC | F_STATUS);
    m.write(DRIVER_FEATURES_SEL, 0);
    m.write(DRIVER_FEATURES, low);
    if legacy {
        m.write(GUEST_PAGE_SIZE, PAGE as u32);
    } else {
        m.write(DEVICE_FEATURES_SEL, 1);
        if m.read(DEVICE_FEATURES) & F_VERSION_1 == 0 {
            return None;
        }
        m.write(DRIVER_FEATURES_SEL, 1);
        m.write(DRIVER_FEATURES, F_VERSION_1);
        m.write(STATUS, ACKNOWLEDGE | DRIVER | FEATURES_OK);
        if m.read(STATUS) & FEATURES_OK == 0 {
            return None;
        }
    }
    let rx = Queue::new(&m, 0, RX_SLOTS, legacy)?;
    let tx = Queue::new(&m, 1, TX_SLOTS, legacy)?;
    let mut dev = VirtioNet {
        m,
        name,
        mac: [0x52, 0x54, 0, 0x12, 0x34, 0x56],
        status: low & F_STATUS != 0,
        hdr: if legacy { 10 } else { 12 },
        free: (0..tx.size).rev().collect(),
        rx,
        tx,
    };
    if low & F_MAC != 0 {
        let (a, b) = dev.config();
        let (a, b) = (a.to_le_bytes(), b.to_le_bytes());
        dev.mac = [a[0], a[1], a[2], a[3], b[0], b[1]];
    }
    for id in 0..dev.rx.size {
        dev.rx.set_desc(id, BUF, DESC_WRITE);
        dev.rx.offer(id);
    }
    m.write(STATUS, ACKNOWLEDGE | DRIVER | if legacy { 0 } else { FEATURES_OK } | DRIVER_OK);
    dev.rx.publish(&m);
    Some(dev)
}
