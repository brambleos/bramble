// virtio-net over two transports: the virt board's MMIO window (4.2.2) and
// virtio-PCI (OASIS VIRTIO 1.2, 4.1.4.1: the common config, the notify
// address and the device config each live in the BARs their vendor
// capability names). The driver code is shared; a transport supplies the
// register window, the notify target and the layout, so the MMIO path
// writes exactly the registers the old driver wrote.
//
// Split virtqueues are 2.7; the network device is 5.1: feature bits 5.1.3
// (VIRTIO_NET_F_CTRL_VQ 17, VIRTIO_NET_F_MQ 22, VIRTIO_F_VERSION_1 32),
// automatic receive steering 5.1.6.5.5, VQ_PAIRS_SET 5.1.7.12. Multiqueue
// spreads pairs over cores: a frame sent on core c goes to pair
// c % pairs, and (with MSI-X, 4.1.5.1.2) pair n's rx and tx interrupts go
// to core n, so each core completes its own pair. Without MSI-X the driver
// reports it and falls back to one pair on the ISR-read path (4.1.4.5).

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

// The virt board's MMIO window (4.2.2). VERSION and DEVICE_ID are read by
// probe only; the rest of the map is in Layout.
const VERSION: usize = 0x004;
const DEVICE_ID: usize = 0x008;
const MMIO_DEV_FEATS: usize = 0x010;
const MMIO_DEV_FEATS_SEL: usize = 0x014;
const MMIO_DRV_FEATS: usize = 0x020;
const MMIO_DRV_FEATS_SEL: usize = 0x024;
const MMIO_PAGE_SIZE: usize = 0x028;
const MMIO_QUEUE_SEL: usize = 0x030;
const MMIO_QUEUE_NUM_MAX: usize = 0x034;
const MMIO_QUEUE_NUM: usize = 0x038;
const MMIO_QUEUE_ALIGN: usize = 0x03c;
const MMIO_QUEUE_PFN: usize = 0x040;
const MMIO_QUEUE_READY: usize = 0x044;
const MMIO_QUEUE_NOTIFY: usize = 0x050;
const MMIO_STATUS: usize = 0x070;
const MMIO_QUEUE_DESC: usize = 0x080;
const MMIO_QUEUE_AVAIL: usize = 0x090;
const MMIO_QUEUE_USED: usize = 0x0a0;
const MMIO_CONFIG: usize = 0x100;

// The virtio-PCI common config (4.1.4.3), fields in spec order. The 64-bit
// queue addresses are two 32-bit halves each, low first (4.1.3.1).
const PCI_DEV_FEATS_SEL: usize = 0x000;
const PCI_DEV_FEATS: usize = 0x004;
const PCI_DRV_FEATS_SEL: usize = 0x008;
const PCI_DRV_FEATS: usize = 0x00c;
const PCI_CONFIG_MSIX: usize = 0x010;
const PCI_NUM_QUEUES: usize = 0x012;
const PCI_STATUS: usize = 0x014;
const PCI_QUEUE_SEL: usize = 0x016;
const PCI_QUEUE_SIZE: usize = 0x018;
const PCI_QUEUE_MSIX: usize = 0x01a;
const PCI_QUEUE_ENABLE: usize = 0x01c;
const PCI_QUEUE_NOTIFY_OFF: usize = 0x01e;
const PCI_QUEUE_DESC: usize = 0x020;
const PCI_QUEUE_DRIVER: usize = 0x028;
const PCI_QUEUE_DEVICE: usize = 0x030;

const ACKNOWLEDGE: u32 = 1;
const DRIVER: u32 = 2;
const DRIVER_OK: u32 = 4;
const FEATURES_OK: u32 = 8;

const F_MAC: u32 = 0x0020;
const F_STATUS: u32 = 1 << 16;
const F_CTRL_VQ: u32 = 1 << 17;
const F_MQ: u32 = 1 << 22;
/// Bit 32 of the 64-bit feature space (VIRTIO_F_VERSION_1), read in the
/// upper word after the sel register is set to 1.
const F_VERSION_1: u32 = 1;

const PAGE: usize = 4096;
const RX_SLOTS: u16 = 64;
const TX_SLOTS: u16 = 32;
const CTRL_SLOTS: u16 = 16;
const BUF: usize = 1536;
const CTRL_BUF: usize = 32;
const DESC_WRITE: u16 = 2;
const AVAIL_NO_INTERRUPT: u16 = 1;
/// QueueMSIXVector value meaning the queue raises no vector (4.1.4.3).
const NO_VECTOR: u32 = 0xFFFF;
/// 5.1.7.12: VIRTIO_NET_CTRL_MQ_VQ_PAIRS_SET, class 0 (transport).
const MQ_VQ_PAIRS_SET: u32 = 5;
/// Bounded wait for the multiqueue command to be accepted, in us.
const MQ_WAIT_US: u64 = 100_000;

fn read16(addr: usize) -> u16 {
    unsafe { read_volatile(addr as *const u16) }
}

fn write16(addr: usize, value: u16) {
    unsafe { write_volatile(addr as *mut u16, value) }
}

/// The width a register field is accessed at. The PCI common config mixes
/// 8-, 16- and 32-bit fields in one window (4.1.3.1), so a blind 32-bit
/// write would clobber its neighbours; MMIO is all 32-bit.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Width {
    /// The transport has no such register.
    None,
    B,
    H,
    W,
}

/// A register of one transport: its offset in the window and the width it
/// is accessed at.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Reg {
    pub off: usize,
    pub w: Width,
}

impl Reg {
    const fn none() -> Reg {
        Reg { off: 0, w: Width::None }
    }
    const fn b(off: usize) -> Reg {
        Reg { off, w: Width::B }
    }
    const fn h(off: usize) -> Reg {
        Reg { off, w: Width::H }
    }
    const fn w(off: usize) -> Reg {
        Reg { off, w: Width::W }
    }
}

/// Where the registers of one transport live. MMIO keeps the classic
/// all-32-bit map, 0.9.5 and 1.0; PCI (4.1.4.3) has its own offsets and
/// mixes widths. The device config is the MMIO 0x100 window for MMIO and
/// its own BAR for PCI, so it is served by the transport, not the layout.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Layout {
    pub legacy: bool,
    pub dev_feats: Reg,
    pub dev_feats_sel: Reg,
    pub drv_feats: Reg,
    pub drv_feats_sel: Reg,
    pub page_size: Reg,
    pub queue_sel: Reg,
    pub queue_size: Reg,
    pub queue_num: Reg,
    pub queue_align: Reg,
    pub queue_pfn: Reg,
    pub queue_ready: Reg,
    pub queue_notify: Reg,
    pub msix_vector: Reg,
    pub config_msix: Reg,
    pub num_queues: Reg,
    pub notify_off: Reg,
    pub status: Reg,
    pub queue_desc: Reg,
    pub queue_avail: Reg,
    pub queue_used: Reg,
}

impl Layout {
    pub const fn mmio(legacy: bool) -> Layout {
        Layout {
            legacy,
            dev_feats: Reg::w(MMIO_DEV_FEATS),
            dev_feats_sel: Reg::w(MMIO_DEV_FEATS_SEL),
            drv_feats: Reg::w(MMIO_DRV_FEATS),
            drv_feats_sel: Reg::w(MMIO_DRV_FEATS_SEL),
            page_size: Reg::w(MMIO_PAGE_SIZE),
            queue_sel: Reg::w(MMIO_QUEUE_SEL),
            queue_size: Reg::w(MMIO_QUEUE_NUM_MAX),
            queue_num: Reg::w(MMIO_QUEUE_NUM),
            queue_align: Reg::w(MMIO_QUEUE_ALIGN),
            queue_pfn: Reg::w(MMIO_QUEUE_PFN),
            queue_ready: Reg::w(MMIO_QUEUE_READY),
            queue_notify: Reg::w(MMIO_QUEUE_NOTIFY),
            msix_vector: Reg::none(),
            config_msix: Reg::none(),
            num_queues: Reg::none(),
            notify_off: Reg::none(),
            status: Reg::w(MMIO_STATUS),
            queue_desc: Reg::w(MMIO_QUEUE_DESC),
            queue_avail: Reg::w(MMIO_QUEUE_AVAIL),
            queue_used: Reg::w(MMIO_QUEUE_USED),
        }
    }

    pub const fn pci() -> Layout {
        Layout {
            legacy: false,
            dev_feats: Reg::w(PCI_DEV_FEATS),
            dev_feats_sel: Reg::w(PCI_DEV_FEATS_SEL),
            drv_feats: Reg::w(PCI_DRV_FEATS),
            drv_feats_sel: Reg::w(PCI_DRV_FEATS_SEL),
            page_size: Reg::none(),
            queue_sel: Reg::h(PCI_QUEUE_SEL),
            queue_size: Reg::h(PCI_QUEUE_SIZE),
            queue_num: Reg::none(),
            queue_align: Reg::none(),
            queue_pfn: Reg::none(),
            // queue_enable (4.1.4.3) is the PCI per-queue ready.
            queue_ready: Reg::h(PCI_QUEUE_ENABLE),
            queue_notify: Reg::none(),
            msix_vector: Reg::h(PCI_QUEUE_MSIX),
            config_msix: Reg::h(PCI_CONFIG_MSIX),
            num_queues: Reg::h(PCI_NUM_QUEUES),
            notify_off: Reg::h(PCI_QUEUE_NOTIFY_OFF),
            status: Reg::b(PCI_STATUS),
            queue_desc: Reg::w(PCI_QUEUE_DESC),
            queue_avail: Reg::w(PCI_QUEUE_DRIVER),
            queue_used: Reg::w(PCI_QUEUE_DEVICE),
        }
    }
}

/// A register window. The common-config side (everything in Layout) is
/// read and written at each field's natural width; `cfg_read`/`cfg_read16`
/// serve the device-specific config (the PCI device BAR, 4.1.4.1 type 4;
/// MMIO: offset 0x100 of the window); `notify` tells a queue it has work
/// (4.1.4.4: MMIO writes the queue index to its notify register, PCI writes
/// it to the notify address the capability named); `isr` reads and clears
/// the ISR status (4.1.4.5, PCI only).
pub trait Transport: Send {
    fn read_w(&self, r: &Reg) -> u32;
    fn write_w(&self, r: &Reg, v: u32);
    fn read64(&self, off: usize) -> u64;
    fn write64(&self, off: usize, v: u64);
    fn cfg_read(&self, off: usize) -> u32;
    fn cfg_read16(&self, off: usize) -> u16;
    fn notify(&self, off: usize, index: u32);
    fn isr(&self) -> u32;
    fn layout(&self) -> Layout;
}

/// The virt board: one window per slot, the classic register map.
pub struct MmioTransport {
    pub m: Mmio,
    pub legacy: bool,
}

impl Transport for MmioTransport {
    fn read_w(&self, r: &Reg) -> u32 {
        self.m.read(r.off)
    }
    fn write_w(&self, r: &Reg, v: u32) {
        self.m.write(r.off, v)
    }
    fn read64(&self, off: usize) -> u64 {
        (self.m.read(off) as u64) | ((self.m.read(off + 4) as u64) << 32)
    }
    fn write64(&self, off: usize, v: u64) {
        self.m.write(off, v as u32);
        self.m.write(off + 4, (v >> 32) as u32);
    }
    fn cfg_read(&self, off: usize) -> u32 {
        self.m.read(MMIO_CONFIG + off)
    }
    fn cfg_read16(&self, off: usize) -> u16 {
        self.m.read(MMIO_CONFIG + off) as u16
    }
    fn notify(&self, _off: usize, index: u32) {
        self.m.write(self.layout().queue_notify.off, index)
    }
    fn isr(&self) -> u32 {
        0 // the virt board's MMIO has no ISR status register
    }
    fn layout(&self) -> Layout {
        Layout::mmio(self.legacy)
    }
}

/// One split virtqueue (2.7): descriptor ring, avail ring and used ring
/// packed in one DMA allocation, plus a buffer pool for the slots.
struct Queue {
    index: u32,
    size: u16,
    desc: usize,
    avail: usize,
    used: usize,
    bufs: usize,
    buf: usize,
    avail_idx: u16,
    used_idx: u16,
    notify_off: usize,
}

impl Queue {
    /// Stand the queue up on a transport, writing the registers the layout
    /// names: queue number (MMIO), the three address pairs, the per-queue
    /// ready (MMIO) and, when a vector is given, the MSI-X entry (PCI,
    /// 4.1.4.3). MMIO legacy writes the page frame instead of addresses.
    fn new(t: &dyn Transport, index: u32, want: u16, buf: usize, vector: Option<u32>) -> Option<Self> {
        let l = t.layout();
        t.write_w(&l.queue_sel, index as u32);
        let max = t.read_w(&l.queue_size) as u16;
        if max == 0 {
            return None;
        }
        let size = want.min(max);
        let n = size as usize;
        let avail_off = 16 * n;
        let used_off = (avail_off + 6 + 2 * n).next_multiple_of(PAGE);
        let base = dma::alloc(used_off + 6 + 8 * n, PAGE)?;
        let bufs = dma::alloc(buf * n, 64)?;
        if l.queue_num.w != Width::None {
            t.write_w(&l.queue_num, n as u32);
        }
        let notify_off = if l.notify_off.w != Width::None {
            t.read_w(&l.notify_off) as usize
        } else {
            0
        };
        let q = Queue {
            index,
            size,
            desc: base,
            avail: base + avail_off,
            used: base + used_off,
            bufs,
            buf,
            avail_idx: 0,
            used_idx: 0,
            notify_off,
        };
        write16(q.avail, AVAIL_NO_INTERRUPT);
        if l.legacy {
            t.write_w(&l.queue_align, PAGE as u32);
            t.write_w(&l.queue_pfn, (base / PAGE) as u32);
        } else {
            for (reg, addr) in [(l.queue_desc, q.desc), (l.queue_avail, q.avail), (l.queue_used, q.used)] {
                t.write64(reg.off, addr as u64);
            }
            if l.msix_vector.w != Width::None {
                if let Some(vector) = vector {
                    t.write_w(&l.msix_vector, vector);
                    // The device confirms by echoing the value; NO_VECTOR
                    // means it refuses the entry (4.1.4.3).
                    if t.read_w(&l.msix_vector) == NO_VECTOR {
                        return None;
                    }
                }
            }
            // Enable the queue last, once its addresses and vector are set.
            if l.queue_ready.w != Width::None {
                t.write_w(&l.queue_ready, 1);
            }
        }
        Some(q)
    }

    fn buf(&self, id: u16) -> usize {
        self.bufs + id as usize * self.buf
    }

    fn set_desc(&self, id: u16, len: usize, flags: u16) {
        let d = self.desc + 16 * id as usize;
        dma::write64(d, self.buf(id) as u64);
        dma::write32(d + 8, len as u32);
        dma::write32(d + 12, u32::from(flags));
        dma::write32(d + 16, 0);
    }

    fn offer(&mut self, id: u16) {
        write16(self.avail + 4 + 2 * (self.avail_idx % self.size) as usize, id);
        self.avail_idx = self.avail_idx.wrapping_add(1);
    }

    /// One used entry at a time: the caller loops until the ring is
    /// drained, and the entry sits at used_idx % size so the 16-bit
    /// counters wrap the way the device's do (2.7).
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

    fn publish(&self, t: &dyn Transport) {
        dma::publish();
        write16(self.avail + 2, self.avail_idx);
        dma::publish();
        t.notify(self.notify_off, self.index);
    }
}

/// One rx/tx pair: the device steers receive by index (5.1.6.5.5), so a
/// pair is the unit the multiqueue command counts.
struct Pair {
    rx: Queue,
    tx: Queue,
    free: Vec<u16>,
}

impl Pair {
    fn new(t: &dyn Transport, n: u32, rx_vec: Option<u32>, tx_vec: Option<u32>) -> Option<Self> {
        let rx = Queue::new(t, 2 * n, RX_SLOTS, BUF, rx_vec)?;
        let tx = Queue::new(t, 2 * n + 1, TX_SLOTS, BUF, tx_vec)?;
        let free = (0..tx.size).rev().collect();
        Some(Pair { rx, tx, free })
    }

    fn reclaim(&mut self) {
        while let Some((id, _)) = self.tx.take() {
            self.free.push(id);
        }
    }
}

/// The VIRTIO_NET_F_CTRL_VQ control queue (5.1.7): one-shot commands, the
/// only one of them the driver sends being VQ_PAIRS_SET (5.1.7.12).
struct CtrlQ {
    q: Queue,
    free: Vec<u16>,
}

impl CtrlQ {
    fn new(t: &dyn Transport, index: u32) -> Option<Self> {
        let q = Queue::new(t, index, CTRL_SLOTS, CTRL_BUF, None)?;
        let free = (0..q.size).rev().collect();
        Some(CtrlQ { q, free })
    }
}

/// The device: a transport, one or more rx/tx pairs, an optional control
/// queue. A pair is touched only by the core that owns it, so no lock.
struct VirtioNet {
    t: Box<dyn Transport>,
    name: String,
    mac: [u8; 6],
    status: bool,
    hdr: usize,
    pairs: Vec<Pair>,
    ctrl: Option<CtrlQ>,
    rx_turn: usize,
}

unsafe impl Send for VirtioNet {}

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
        let i = self.tx_pair();
        let pair = &mut self.pairs[i];
        pair.reclaim();
        if frame.len() + self.hdr > BUF {
            return false;
        }
        let Some(id) = pair.free.pop() else {
            return false;
        };
        let buf = pair.tx.buf(id);
        dma::zero(buf, self.hdr);
        unsafe {
            copy_nonoverlapping(frame.as_ptr(), (buf + self.hdr) as *mut u8, frame.len());
        }
        pair.tx.set_desc(id, self.hdr + frame.len(), 0);
        pair.tx.offer(id);
        pair.tx.publish(self.t.as_ref());
        true
    }

    /// Receive round-robin: each core polls its own pair first and the rest
    /// in turn, so a frame the device steered to another core's pair is
    /// still drained.
    /// One round-robin step: try this turn's pair, say whether it had a
    /// frame. The turn moves whether or not this attempt found one, so
    /// successive calls walk all the pairs. (The loop-shaped spelling of
    /// this is the same code with a first-iteration exit, so it is written
    /// as what it is.)
    fn receive(&mut self) -> Option<Vec<u8>> {
        let n = self.pairs.len();
        if n == 0 {
            return None;
        }
        let p = self.rx_turn;
        self.rx_turn = (p + 1) % n;
        let pair = &mut self.pairs[p];
        let (id, len) = pair.rx.take()?;
        let len = len.clamp(self.hdr, BUF);
        let mut frame = alloc::vec![0u8; len - self.hdr];
        unsafe {
            copy_nonoverlapping((pair.rx.buf(id) + self.hdr) as *const u8, frame.as_mut_ptr(), frame.len());
        }
        pair.rx.set_desc(id, BUF, DESC_WRITE);
        pair.rx.offer(id);
        pair.rx.publish(self.t.as_ref());
        Some(frame)
    }

    fn poll(&mut self, _now: u64) {
        for pair in &mut self.pairs {
            pair.reclaim();
        }
    }

    fn quiet(&self, _now: u64) -> bool {
        self.pairs.iter().all(|p| read16(p.rx.used + 2) == p.rx.used_idx)
    }
}

impl VirtioNet {
    fn config(&self) -> (u32, u32) {
        (self.t.cfg_read(0), self.t.cfg_read(4))
    }

    /// Pair c % pairs owns the traffic of core c, so no two cores share a
    /// ring and there is no lock between pairs.
    fn tx_pair(&self) -> usize {
        if self.pairs.len() == 1 {
            0
        } else {
            crate::cpu::core_id() % self.pairs.len()
        }
    }

    /// The ISR status (4.1.4.5): on a device without MSI-X, a 1 in bit 0
    /// is a used-buffer notification. Served by the transport, which knows
    /// where its ISR register lives (a separate BAR on PCI; none on MMIO).
    pub fn isr(&self) -> u32 {
        self.t.isr()
    }
}

/// What the feature negotiation settled on (5.1.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Negotiated {
    pub version_1: bool,
    pub mac: bool,
    pub status: bool,
    pub ctrl_vq: bool,
    pub mq: bool,
}

/// Driver status through FEATURES_OK (4.1.4.3 / 4.2.2). MMIO takes MAC and
/// STATUS as before; PCI also takes CTRL_VQ and MQ when offered, and both
/// transports require VIRTIO_F_VERSION_1 (bit 32) on the non-legacy path:
/// a device that does not offer it speaks no modern virtio at all (4.1.1).
pub fn negotiate(t: &dyn Transport) -> Option<Negotiated> {
    let l = t.layout();
    t.write_w(&l.status, 0);
    t.write_w(&l.status, ACKNOWLEDGE);
    t.write_w(&l.status, ACKNOWLEDGE | DRIVER);
    t.write_w(&l.dev_feats_sel, 0);
    let offered_lo = t.read_w(&l.dev_feats);
    let take = F_MAC | F_STATUS | if l.msix_vector.w != Width::None { F_CTRL_VQ | F_MQ } else { 0 };
    let low = offered_lo & take;
    t.write_w(&l.drv_feats_sel, 0);
    t.write_w(&l.drv_feats, low);
    if l.page_size.w != Width::None {
        t.write_w(&l.page_size, PAGE as u32);
    }
    if l.legacy {
        return Some(Negotiated {
            version_1: false,
            mac: low & F_MAC != 0,
            status: low & F_STATUS != 0,
            ctrl_vq: false,
            mq: false,
        });
    }
    t.write_w(&l.dev_feats_sel, 1);
    let offered_hi = t.read_w(&l.dev_feats);
    if offered_hi & F_VERSION_1 == 0 {
        return None;
    }
    t.write_w(&l.drv_feats_sel, 1);
    t.write_w(&l.drv_feats, F_VERSION_1);
    t.write_w(&l.status, ACKNOWLEDGE | DRIVER | FEATURES_OK);
    if t.read_w(&l.status) & FEATURES_OK == 0 {
        return None;
    }
    Some(Negotiated {
        version_1: true,
        mac: low & F_MAC != 0,
        status: low & F_STATUS != 0,
        ctrl_vq: low & F_CTRL_VQ != 0,
        mq: low & F_MQ != 0,
    })
}

/// How many queue pairs a device with `max_pairs` offers against `cores`:
/// the minimum of the two, at least one (5.1.6.5.5).
pub fn pair_count(max_pairs: u16, cores: usize) -> usize {
    (max_pairs as usize).min(cores.max(1)).max(1)
}

/// Build a device over a negotiated transport: queue setup, the
/// device-wide ready, DRIVER_OK, the multiqueue command and the filled
/// receive rings. `count` is how many pairs to stand up (one without MQ),
/// and `vectors`, when present, gives the MSI-X entry for each queue in
/// order (4.1.5.1.2); the config-change entry follows the last queue.
pub fn complete(t: Box<dyn Transport>, n: &Negotiated, name: String, count: usize, vectors: Option<&[u32]>) -> Option<Box<dyn super::Device>> {
    let tr: &dyn Transport = t.as_ref();
    let l = tr.layout();
    let count = count.max(1);
    let mut pairs = Vec::with_capacity(count);
    for p in 0..count {
        let (rxv, txv) = (
            vectors.and_then(|v| v.get(2 * p).copied()),
            vectors.and_then(|v| v.get(2 * p + 1).copied()),
        );
        pairs.push(Pair::new(tr, p as u32, rxv, txv)?);
    }
    let ctrl = (n.ctrl_vq && n.mq && count > 1)
        .then(|| CtrlQ::new(tr, (2 * count) as u32))
        .flatten();
    let mut mac = [0u8; 6];
    if n.mac {
        let (a, b) = (tr.cfg_read(0), tr.cfg_read(4));
        let (a, b) = (a.to_le_bytes(), b.to_le_bytes());
        mac = [a[0], a[1], a[2], a[3], b[0], b[1]];
    }
    for pair in &mut pairs {
        for id in 0..pair.rx.size {
            pair.rx.set_desc(id, BUF, DESC_WRITE);
            pair.rx.offer(id);
        }
    }
    // The device goes live at DRIVER_OK; the queues were enabled while it
    // was not (4.1.4.3). There is no separate device-wide ready register.
    tr.write_w(
        &l.status,
        ACKNOWLEDGE | DRIVER | if n.version_1 { FEATURES_OK } else { 0 } | DRIVER_OK,
    );
    for pair in &pairs {
        pair.rx.publish(tr);
    }
    let mut dev = VirtioNet {
        t,
        name,
        mac,
        status: n.status,
        hdr: if l.legacy { 10 } else { 12 },
        pairs,
        ctrl,
        rx_turn: 0,
    };
    if dev.pairs.len() > 1 {
        dev.enable_multiqueue();
    }
    Some(Box::new(dev))
}

impl VirtioNet {
    /// 5.1.6.5.5: tell the device how many pairs to steer over; until it
    /// accepts, all traffic stays on pair 0. A refusal (or a 100 ms
    /// timeout) shrinks back to one pair and is reported once.
    fn enable_multiqueue(&mut self) {
        let pairs = self.pairs.len() as u32;
        let deadline = crate::timer::now() + crate::timer::us_to_ticks(MQ_WAIT_US);
        let (ok, status) = 'wait: {
            let t = self.t.as_ref();
            let Some(ctrl) = self.ctrl.as_mut() else {
                break 'wait (false, u32::MAX);
            };
            let Some(id) = ctrl.free.pop() else {
                break 'wait (false, u32::MAX);
            };
            let buf = ctrl.q.buf(id);
            dma::write32(buf, MQ_VQ_PAIRS_SET << 8); // class 0, command 5
            dma::write32(buf + 4, pairs); // the u16 payload, little-endian
            ctrl.q.set_desc(id, 6, 0);
            ctrl.q.offer(id);
            ctrl.q.publish(t);
            loop {
                if let Some((id, _)) = ctrl.q.take() {
                    let status = dma::read32(ctrl.q.buf(id)) & 0xFF;
                    ctrl.free.push(id);
                    break (status == 0, status);
                }
                if crate::timer::now() >= deadline {
                    ctrl.free.push(id);
                    break (false, u32::MAX);
                }
            }
        };
        if !ok {
            // The status byte is logged; keep the binding used in builds where the
            // println! macro is a no-op (the host's non-test configuration).
            let _ = status;
            crate::println!("net: virtio-net multiqueue command refused (status {status}), using one pair");
            self.pairs.truncate(1);
            self.ctrl = None;
        }
    }
}

/// The virt board: one MMIO window per slot, the single-pair driver of
/// before, byte for byte.
pub fn probe() {
    let mut count = 0;
    for slot in 0..SLOTS {
        let m = unsafe { Mmio::new(BASE + slot * STRIDE) };
        let (magic, version, id) = (m.read(0), m.read(VERSION), m.read(DEVICE_ID));
        if magic != MAGIC || !(1..=2).contains(&version) || id != 1 {
            continue;
        }
        let legacy = version == 1;
        let t = Box::new(MmioTransport { m, legacy });
        match start(t, format!("eth{count}")) {
            Some(dev) => {
                super::register(dev);
                count += 1;
            }
            None => crate::println!("net: virtio-net at slot {slot} did not start"),
        }
    }
}

/// Bring up one MMIO window the way the old driver did: negotiate, one
/// queue pair, no MSI-X.
pub fn start(t: Box<dyn Transport>, name: String) -> Option<Box<dyn super::Device>> {
    let n = negotiate(t.as_ref())?;
    complete(t, &n, name, 1, None)
}
