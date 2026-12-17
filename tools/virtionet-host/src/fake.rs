//! A model of a virtio-PCI device: a `Transport` that behaves like the
//! device's register file — the common config as a width-mixed byte array
//! (4.1.4.3), the device config BAR, the ISR, per-queue address snapshots —
//! plus the device side, which processes a queue when it is told to and
//! writes the used ring. The driver is run against this in the tests, so its
//! register traffic and its queue memory can be checked without hardware.
//!
//! The state is shared with the test through an `Arc<Mutex<_>>`, so the test
//! sees exactly what the driver drove, and the transport stays `Send`.

use alloc::vec::Vec;
use std::sync::{Arc, Mutex};

use crate::dma;
use crate::net::virtio::{Layout, Negotiated, Reg, Transport, Width};

// The common-config map (4.1.4.3), matching Layout::pci(): device_feature_select
// (0x000), device_feature (0x004), driver_feature_select (0x008), driver_feature (0x00c).
const DEV_FEATS: usize = 0x004;
const DEV_FEATS_SEL: usize = 0x000;
const DRV_FEATS: usize = 0x00c;
const DRV_FEATS_SEL: usize = 0x008;
const CONFIG_MSIX: usize = 0x010;
const NUM_QUEUES: usize = 0x012;
const STATUS: usize = 0x014;
const QUEUE_SEL: usize = 0x016;
const QUEUE_SIZE: usize = 0x018;
const QUEUE_MSIX: usize = 0x01a;
const QUEUE_ENABLE: usize = 0x01c;
const NOTIFY_OFF: usize = 0x01e;
const QUEUE_DESC: usize = 0x020;
const QUEUE_AVAIL: usize = 0x028;
const QUEUE_USED: usize = 0x030;

const FEATURES_OK: u32 = 8;
/// `NO_VECTOR` (4.1.4.3): what a device answers when it will not take the MSI-X
/// entry it was offered, for a queue or for configuration changes.
const NO_VECTOR: u32 = 0xFFFF;
/// What the device offers in the lower word: MAC, STATUS, CTRL_VQ, MQ.
const OFFERED_LO: u32 = 0x0043_0020;

/// What the driver asks for, by queue kind (they mirror virtio.rs).
const RX_WANT: u16 = 64;
const TX_WANT: u16 = 32;
const CTRL_WANT: u16 = 16;

fn read16(addr: usize) -> u16 {
    unsafe { core::ptr::read_volatile(addr as *const u16) }
}

fn write16(addr: usize, value: u16) {
    unsafe { core::ptr::write_volatile(addr as *mut u16, value) }
}

/// Read one common-config field at its natural width from the byte array.
fn width_read(b: &[u8], r: &Reg) -> u32 {
    match r.w {
        Width::B => b[r.off] as u32,
        Width::H => u16::from_le_bytes([b[r.off], b[r.off + 1]]) as u32,
        _ => u32::from_le_bytes([b[r.off], b[r.off + 1], b[r.off + 2], b[r.off + 3]]),
    }
}

/// Write one common-config field at its natural width, so a byte write never
/// clobbers its neighbours (4.1.3.1).
fn width_write(b: &mut [u8], r: &Reg, v: u32) {
    match r.w {
        Width::B => b[r.off] = v as u8,
        Width::H => b[r.off..r.off + 2].copy_from_slice(&(v as u16).to_le_bytes()),
        _ => b[r.off..r.off + 4].copy_from_slice(&v.to_le_bytes()),
    }
}

/// One queue as the device remembers it: the ring addresses the driver
/// programmed, and the size it settled on, snapshotted when the last address
/// was written.
#[derive(Clone, Copy, Debug)]
pub struct Queue {
    pub desc: usize,
    pub avail: usize,
    pub used: usize,
    pub size: u16,
}

pub struct State {
    pub pairs: usize,
    pub dev_feats_hi: u32,
    pub refuse_features_ok: bool,
    pub no_vector: bool,
    pub queue_max: u32,
    /// False for a PCI device, where the depth is not the driver's to pick.
    pub queue_size_writable: bool,
    pub sel: u32,
    pub drv_sel: u32,
    pub drv_feats_lo: u32,
    pub drv_feats_hi: u32,
    pub status: u32,
    pub isr: u32,
    pub common: [u8; 64],
    pub queues: Vec<Queue>,
    pub processed: Vec<u16>,
    pub cfg: Vec<u8>,
    pub notify: Vec<(u32, u32)>,
    pub tx: Vec<Vec<u8>>,
    pub rx_sent: Vec<Vec<u8>>,
    pub ctrl_commands: Vec<(u32, u32)>,
    pub ctrl_refuse: bool,
    /// The device ignores the control queue entirely, for the bounded-wait
    /// test.
    pub ctrl_inert: bool,
    /// Every common-config write, in order, as (offset, value).
    pub log: Vec<(usize, u32)>,
}

impl State {
    /// The size the driver asks for a queue: the control queue when its
    /// index, otherwise the even (rx) / odd (tx) of its pair.
    /// What depth the driver ended up with. On a transport with no QueueNum - which
    /// is what this model stands in for - the driver cannot choose, so the size is
    /// the one the device advertised; the per-queue constants are what a driver
    /// *asking* for that depth would have settled on, kept for the MMIO case.
    fn want(&self, q: u32) -> u16 {
        if self.queue_size_writable {
            if q == 2 * self.pairs as u32 {
                CTRL_WANT.min(self.queue_max as u16)
            } else if q % 2 == 0 {
                RX_WANT.min(self.queue_max as u16)
            } else {
                TX_WANT.min(self.queue_max as u16)
            }
        } else {
            self.queue_max as u16
        }
    }

    fn ensure(&mut self, q: usize) {
        while self.queues.len() <= q {
            self.queues.push(Queue { desc: 0, avail: 0, used: 0, size: 0 });
            self.processed.push(0);
        }
    }

    /// The queue the common config is currently selected to (0x016).
    fn selected(&self) -> usize {
        width_read(&self.common, &Reg { off: QUEUE_SEL, w: Width::H }) as usize
    }

    /// Snapshot the selected queue once its last address was written: the
    /// size the driver settled on, `min(want, queue_max)`.
    fn snap(&mut self) {
        let q = self.selected();
        self.ensure(q);
        let want = self.want(q as u32) as u32;
        self.queues[q].size = want.min(self.queue_max) as u16;
    }

    fn get(&self, r: &Reg) -> u32 {
        match r.off {
            DEV_FEATS => if self.sel == 1 { self.dev_feats_hi } else { OFFERED_LO },
            DRV_FEATS => if self.drv_sel == 1 { self.drv_feats_hi } else { self.drv_feats_lo },
            // 4.1.5.1.2: both vector registers read back what the driver wrote,
            // and a device that refuses the entry answers `NO_VECTOR` - which is
            // the only way either is observable from the driver side.
            CONFIG_MSIX => if self.no_vector { NO_VECTOR } else { width_read(&self.common, r) },
            NUM_QUEUES => 2 * self.pairs as u32 + 1,
            QUEUE_SIZE => self.queue_max,
            QUEUE_MSIX => if self.no_vector { 0xFFFF } else { width_read(&self.common, r) },
            STATUS => if self.refuse_features_ok { self.status & !FEATURES_OK } else { self.status },
            _ => width_read(&self.common, r),
        }
    }

    fn set(&mut self, r: &Reg, value: u32) {
        match r.off {
            DEV_FEATS_SEL => {
                self.sel = value;
                width_write(&mut self.common, r, value);
            }
            DRV_FEATS_SEL => {
                self.drv_sel = value;
                width_write(&mut self.common, r, value);
            }
            DRV_FEATS => {
                if self.drv_sel == 1 {
                    self.drv_feats_hi = value;
                } else {
                    self.drv_feats_lo = value;
                }
                width_write(&mut self.common, r, value);
            }
            STATUS => {
                self.status = value & 0xFF;
                width_write(&mut self.common, r, self.status);
            }
            _ => width_write(&mut self.common, r, value),
        }
    }
}

/// The transport half: the fake register file.
pub struct Fake {
    pub st: Arc<Mutex<State>>,
}

impl Transport for Fake {
    fn read_w(&self, r: &Reg) -> u32 {
        self.st.lock().unwrap().get(r)
    }

    fn write_w(&self, r: &Reg, v: u32) {
        let mut s = self.st.lock().unwrap();
        s.log.push((r.off, v));
        s.set(r, v);
    }

    fn read64(&self, off: usize) -> u64 {
        let s = self.st.lock().unwrap();
        let q = s.selected();
        if q >= s.queues.len() {
            return 0;
        }
        let qi = s.queues[q];
        match off {
            QUEUE_DESC => qi.desc as u64,
            QUEUE_AVAIL => qi.avail as u64,
            QUEUE_USED => qi.used as u64,
            _ => 0,
        }
    }

    fn write64(&self, off: usize, v: u64) {
        let mut s = self.st.lock().unwrap();
        let q = s.selected();
        s.ensure(q);
        match off {
            QUEUE_DESC => s.queues[q].desc = v as usize,
            QUEUE_AVAIL => s.queues[q].avail = v as usize,
            QUEUE_USED => {
                s.queues[q].used = v as usize;
                s.snap();
            }
            _ => {}
        }
    }

    fn cfg_read(&self, off: usize) -> u32 {
        let s = self.st.lock().unwrap();
        u32::from_le_bytes([s.cfg[off], s.cfg[off + 1], s.cfg[off + 2], s.cfg[off + 3]])
    }

    fn cfg_read16(&self, off: usize) -> u16 {
        let s = self.st.lock().unwrap();
        u16::from_le_bytes([s.cfg[off], s.cfg[off + 1]])
    }

    fn notify(&self, off: usize, index: u32) {
        let (pairs, inert) = {
            let s = self.st.lock().unwrap();
            (s.pairs, s.ctrl_inert)
        };
        self.st.lock().unwrap().notify.push((off as u32, index));
        // A real device answers the control queue without waiting for the
        // driver; the driver's bounded wait then completes.
        if index == 2 * pairs as u32 && !inert {
            step(&self.st, index);
        }
    }

    fn isr(&self) -> u32 {
        self.st.lock().unwrap().isr
    }

    fn layout(&self) -> Layout {
        Layout::pci()
    }
}

/// The device side: process everything the driver has made available on
/// one queue and write the used ring. For the control queue this is a
/// status byte back at the head of the command buffer.
pub fn step(st: &Arc<Mutex<State>>, queue: u32) {
    let q = {
        let s = st.lock().unwrap();
        if queue >= s.queues.len() as u32 || s.queues[queue as usize].size == 0 {
            return;
        }
        s.queues[queue as usize]
    };
    let size = q.size as usize;
    let idx = read16(q.avail + 2) as usize;
    let first = {
        let s = st.lock().unwrap();
        s.processed[queue as usize] as usize
    };
    let mut done_count = 0;
    let mut s = st.lock().unwrap();
    let mut i = first;
    while i < idx {
        let entry = i % size;
        let id = read16(q.avail + 4 + 2 * entry) as usize;
        let d = q.desc + 16 * id;
        let addr = dma::read64(d) as usize;
        let len = dma::read32(d + 8);
        let done = if queue == 2 * s.pairs as u32 {
            let hdr = dma::read32(addr);
            let payload = dma::read32(addr + 4);
            s.ctrl_commands.push((hdr, payload));
            let ok = !s.ctrl_refuse && (hdr & 0xFF) == 0 && ((hdr >> 8) & 0xFF) == 5;
            dma::write32(addr, u32::from(!ok)); // the status byte
            6
        } else if queue % 2 == 0 {
            let mut frame = [0u8; 12 + 16];
            frame[4..10].copy_from_slice(&[2, 4, 6, 8, 10, 12]);
            frame[10..12].copy_from_slice(&0x0800u16.to_le_bytes());
            frame[12..].copy_from_slice(&[0xA5; 16]);
            dma::copy_in(addr, &frame);
            s.rx_sent.push(frame.to_vec());
            frame.len()
        } else {
            let mut frame = vec![0u8; len as usize];
            dma::copy_out(addr, &mut frame);
            s.tx.push(frame);
            len as usize
        };
        let u = q.used + 4 + 8 * entry;
        dma::write32(u, id as u32);
        dma::write32(u + 4, done as u32);
        i += 1;
        done_count += 1;
    }
    if done_count > 0 {
        write16(q.used + 2, idx as u16);
        s.processed[queue as usize] = idx as u16;
        s.isr |= 1;
    }
}

/// A device with `pairs` queue pairs plus its control queue, offering
/// `max_virtqueue_pairs`. The returned handle is the same state the
/// transport reads and writes, for the assertions.
pub fn device(pairs: usize, max_virtqueue_pairs: u16) -> (Box<dyn Transport>, Arc<Mutex<State>>) {
    let mut cfg = vec![0u8; 64];
    cfg[0..6].copy_from_slice(&[0x52, 0x54, 0x00, 0x12, 0x34, 0x56]);
    cfg[6] = 1; // link up
    let _ = max_virtqueue_pairs;
    let st = Arc::new(Mutex::new(State {
        pairs,
        dev_feats_hi: 1, // VIRTIO_F_VERSION_1
        refuse_features_ok: false,
        no_vector: false,
        queue_max: 256,
        queue_size_writable: false,
        sel: 0,
        drv_sel: 0,
        drv_feats_lo: 0,
        drv_feats_hi: 0,
        status: 0,
        isr: 0,
        common: [0; 64],
        queues: Vec::new(),
        processed: Vec::new(),
        cfg,
        notify: Vec::new(),
        tx: Vec::new(),
        rx_sent: Vec::new(),
        ctrl_commands: Vec::new(),
        ctrl_refuse: false,
        ctrl_inert: false,
        log: Vec::new(),
    }));
    let st2 = Arc::clone(&st);
    (Box::new(Fake { st }), st2)
}

/// Negotiate against a fresh device and bring it up with `count` pairs.
pub fn bring_up(
    pairs: usize,
    count: usize,
    vectors: Option<&[u32]>,
) -> (Option<Box<dyn crate::net::Device>>, Option<Negotiated>, Arc<Mutex<State>>) {
    let (t, st) = device(pairs, 8);
    let n = crate::net::virtio::negotiate(t.as_ref());
    let dev = n
        .as_ref()
        .map(|n| crate::net::virtio::complete(t, n, String::from("eth0"), count, vectors));
    (dev.flatten(), n, st)
}
