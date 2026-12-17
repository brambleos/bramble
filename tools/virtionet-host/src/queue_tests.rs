//! The queue logic against the fake device: the MMIO register traffic
//! (modern and 0.9.5 golden), the PCI per-queue setup with its MSI-X
//! entries, the multiqueue command and its fallbacks, the per-core transmit
//! assignment, and transmit and receive round trips.

use alloc::string::String;
use alloc::vec::Vec;
use std::sync::{Arc, Mutex};

use super::cpu;
use super::dma;
use super::fake;
use super::net::virtio;
use crate::net::Device;

// The MMIO map (4.2.2), mirrored from virtio.rs so the Recording can serve
// the registers the driver addresses.
const DEV_FEATS: usize = 0x010;
const DEV_FEATS_SEL: usize = 0x014;
const DRV_FEATS: usize = 0x020;
const PAGE_SIZE: usize = 0x028;
const QUEUE_SEL: usize = 0x030;
const QUEUE_NUM_MAX: usize = 0x034;
const QUEUE_NUM: usize = 0x038;
const QUEUE_ALIGN: usize = 0x03c;
const QUEUE_PFN: usize = 0x040;
const QUEUE_READY: usize = 0x044;
const QUEUE_NOTIFY: usize = 0x050;
const STATUS: usize = 0x070;
const Q_DESC: usize = 0x080;
const Q_AVAIL: usize = 0x090;
const Q_USED: usize = 0x0a0;

const FEATURES_OK: u32 = 8;

/// Every register write in order, against an MMIO window; the register map
/// with the feature readback and the status readback a real window has.
#[derive(Clone)]
pub struct Recording {
    inner: Arc<Mutex<Rec>>,
}

struct Rec {
    log: Vec<(usize, u32)>,
    regs: [u32; 128],
    offered_lo: u32,
    offered_hi: u32,
    max: u32,
    refuse_features_ok: bool,
    legacy: bool,
}

impl Recording {
    fn new(legacy: bool, offered_lo: u32, offered_hi: u32, max: u32) -> Self {
        let mut regs = [0u32; 128];
        regs[0x100 / 4] = 0x5634_1200; // the mac, low word
        regs[0x104 / 4] = 0x0001_5654; // mac high + link up (bit 16)
        Self {
            inner: Arc::new(Mutex::new(Rec {
                log: Vec::new(),
                regs,
                offered_lo,
                offered_hi,
                max,
                refuse_features_ok: false,
                legacy,
            })),
        }
    }

    fn log(&self) -> Vec<(usize, u32)> {
        self.inner.lock().unwrap().log.clone()
    }
}

impl virtio::Transport for Recording {
    fn read_w(&self, r: &virtio::Reg) -> u32 {
        let rr = self.inner.lock().unwrap();
        match r.off {
            DEV_FEATS => if rr.regs[DEV_FEATS_SEL / 4] == 1 { rr.offered_hi } else { rr.offered_lo },
            QUEUE_NUM_MAX => rr.max,
            STATUS => if rr.refuse_features_ok { rr.regs[STATUS / 4] & !FEATURES_OK } else { rr.regs[STATUS / 4] },
            _ => rr.regs[r.off / 4],
        }
    }

    fn write_w(&self, r: &virtio::Reg, v: u32) {
        let mut rr = self.inner.lock().unwrap();
        rr.log.push((r.off, v));
        if r.off < 512 {
            rr.regs[r.off / 4] = v;
        }
    }

    fn read64(&self, off: usize) -> u64 {
        let rr = self.inner.lock().unwrap();
        ((rr.regs[(off + 4) / 4] as u64) << 32) | rr.regs[off / 4] as u64
    }

    fn write64(&self, off: usize, v: u64) {
        let mut rr = self.inner.lock().unwrap();
        rr.log.push((off, v as u32));
        rr.log.push((off + 4, (v >> 32) as u32));
        if off < 512 {
            rr.regs[off / 4] = v as u32;
        }
        if off + 4 < 512 {
            rr.regs[(off + 4) / 4] = (v >> 32) as u32;
        }
    }

    fn cfg_read(&self, off: usize) -> u32 {
        self.inner.lock().unwrap().regs[(0x100 + off) / 4]
    }

    fn cfg_read16(&self, off: usize) -> u16 {
        self.inner.lock().unwrap().regs[(0x100 + off) / 4] as u16
    }

    fn notify(&self, _off: usize, index: u32) {
        self.inner.lock().unwrap().log.push((QUEUE_NOTIFY, index));
    }

    fn isr(&self) -> u32 {
        0 // the virt board's MMIO has no ISR status register
    }

    fn layout(&self) -> virtio::Layout {
        virtio::Layout::mmio(self.inner.lock().unwrap().legacy)
    }
}

/// The modern MMIO path takes MAC and STATUS only (no MSI-X on the window),
/// writes 64-bit ring addresses, enables each queue and kicks the rx ring
/// once the device is live.
#[test]
fn mmio_modern_register_traffic() {
    dma::reset();
    let r = Recording::new(false, 0x0043_0020, 1, 256);
    let t = Box::new(r.clone());
    let n = virtio::negotiate(t.as_ref()).unwrap();
    virtio::complete(t, &n, String::from("eth0"), 1, None).unwrap();
    let log = r.log();
    // The status walk: reset, acknowledge, driver, features_ok, driver_ok.
    let status: Vec<u32> = log.iter().filter(|(o, _)| *o == STATUS).map(|(_, v)| *v).collect();
    assert_eq!(status, vec![0, 1, 3, 11, 15]);
    // MMIO takes MAC | STATUS, never the transport bits the window lacks.
    assert!(log.iter().any(|(o, v)| *o == DRV_FEATS && *v == 0x0001_0020));
    // Both queues are selected and made ready, by 64-bit addresses.
    assert_eq!(log.iter().filter(|(o, _)| *o == QUEUE_SEL).count(), 2);
    assert_eq!(log.iter().filter(|(o, v)| *o == QUEUE_READY && *v == 1).count(), 2);
    assert!(log.iter().any(|(o, _)| *o == Q_DESC));
    assert!(log.iter().any(|(o, _)| *o == Q_AVAIL));
    assert!(log.iter().any(|(o, _)| *o == Q_USED));
    // The legacy-only registers are never touched.
    assert!(!log.iter().any(|(o, _)| *o == QUEUE_PFN));
    // The rx ring is kicked once the device is live.
    assert_eq!(*log.last().unwrap(), (QUEUE_NOTIFY, 0));
}

/// The 0.9.5 MMIO path: PFN instead of addresses, no ready bit, no control
/// or multiqueue features, and DRIVER_OK without FEATURES_OK.
#[test]
fn mmio_legacy_register_traffic() {
    dma::reset();
    let r = Recording::new(true, 0x0001_0020, 0, 256);
    let t = Box::new(r.clone());
    let n = virtio::negotiate(t.as_ref()).unwrap();
    virtio::complete(t, &n, String::from("eth0"), 1, None).unwrap();
    let log = r.log();
    let status: Vec<u32> = log.iter().filter(|(o, _)| *o == STATUS).map(|(_, v)| *v).collect();
    assert_eq!(status, vec![0, 1, 3, 7]);
    // Each queue is pinned by its page frame number, with no ready bit and
    // no 64-bit addresses.
    assert_eq!(log.iter().filter(|(o, _)| *o == QUEUE_SEL).count(), 2);
    assert_eq!(log.iter().filter(|(o, _)| *o == QUEUE_PFN).count(), 2);
    assert_eq!(log.iter().filter(|(o, _)| *o == QUEUE_READY).count(), 0);
    assert!(!log.iter().any(|(o, _)| *o == Q_DESC || *o == Q_AVAIL || *o == Q_USED));
    assert_eq!(*log.last().unwrap(), (QUEUE_NOTIFY, 0));
}

/// The PCI layout programs each pair queue with its MSI-X entry; the
/// control queue gets none.
#[test]
fn pci_setup_programs_each_queue() {
    dma::reset();
    let (t, st) = fake::device(2, 2);
    let n = virtio::negotiate(t.as_ref()).unwrap();
    let vectors = [7, 8, 9, 10, 11];
    let dev = virtio::complete(t, &n, String::from("eth0"), 2, Some(&vectors)).unwrap();
    assert_eq!(dev.mac(), [0x52, 0x54, 0x00, 0x12, 0x34, 0x56]);
    let s = st.lock().unwrap();
    // Every ring is the depth the *device* advertises. There is no QueueNum on a
    // PCI transport (4.1.4.3), so a driver cannot pick a smaller one and index
    // modulo what it picked: the device would keep counting modulo its own number
    // and the two would disagree about which entry is next. This driver used to ask
    // for 64 here against a device offering 256, which is why a download died at
    // exactly one ring of frames with QEMU reporting `bogus descriptor`. The request
    // in `RX_SLOTS` bounds what we *post*, not what the ring is.
    for (i, q) in s.queues.iter().enumerate().take(5) {
        assert_eq!(q.size as u32, s.queue_max, "queue {i} is not the device's ring depth");
    }
    let msix: Vec<u32> = s.log.iter().filter(|(off, _)| *off == 0x01a).map(|(_, v)| *v).collect();
    assert_eq!(msix, vec![7, 8, 9, 10]);
    assert_eq!(s.status, 15);
}

/// The multiqueue command goes out on the control queue as class 0,
/// command 5, with the pair count, and the device's status 0 accepts it.
#[test]
fn multiqueue_command_is_offered_and_accepted() {
    dma::reset();
    let (t, st) = fake::device(2, 2);
    let n = virtio::negotiate(t.as_ref()).unwrap();
    let dev = virtio::complete(t, &n, String::from("eth0"), 2, Some(&[0, 1, 2, 3, 4])).unwrap();
    assert_eq!(dev.name(), "eth0");
    let s = st.lock().unwrap();
    // class 0, command 5 in the first word (little-endian), pair count in the next.
    assert_eq!(s.ctrl_commands, vec![(0x0500u32, 2u32)]);
}

/// A device that answers the control command with status 1 keeps the
/// single pair it already has and still works.
#[test]
fn refused_multiqueue_truncates_to_one_pair() {
    dma::reset();
    let (t, st) = fake::device(2, 2);
    let n = virtio::negotiate(t.as_ref()).unwrap();
    st.lock().unwrap().ctrl_refuse = true;
    let mut dev = virtio::complete(t, &n, String::from("eth0"), 2, Some(&[0, 1, 2, 3, 4])).unwrap();
    cpu::set_core(1);
    assert!(dev.transmit(&[1, 2, 3]));
    cpu::set_core(3);
    assert!(dev.transmit(&[4, 5, 6]));
    let s = st.lock().unwrap();
    let last: Vec<u32> = s.notify.iter().map(|(_, i)| *i).collect();
    let tx: Vec<u32> = last.iter().filter(|i| **i % 2 == 1).copied().collect();
    assert!(!tx.is_empty() && tx.iter().all(|i| *i == 1));
}

/// A device that never answers the control queue is waited on for a
/// bounded time and then truncated the same way.
#[test]
fn silent_multiqueue_truncates_after_the_bounded_wait() {
    dma::reset();
    let (t, st) = fake::device(2, 2);
    let n = virtio::negotiate(t.as_ref()).unwrap();
    st.lock().unwrap().ctrl_inert = true;
    let mut dev = virtio::complete(t, &n, String::from("eth0"), 2, Some(&[0, 1, 2, 3, 4])).unwrap();
    cpu::set_core(1);
    assert!(dev.transmit(&[1]));
    let s = st.lock().unwrap();
    let last: Vec<u32> = s.notify.iter().map(|(_, i)| *i).collect();
    let tx: Vec<u32> = last.iter().filter(|i| **i % 2 == 1).copied().collect();
    assert!(!tx.is_empty() && tx.iter().all(|i| *i == 1));
}

/// Core c's transmit goes to pair c % pairs, so the notify index follows
/// the core, not a shared queue.
#[test]
fn tx_pair_follows_the_calling_core() {
    dma::reset();
    let (t, st) = fake::device(2, 2);
    let n = virtio::negotiate(t.as_ref()).unwrap();
    let mut dev = virtio::complete(t, &n, String::from("eth0"), 2, Some(&[0, 1, 2, 3, 4])).unwrap();
    for core in [0usize, 1, 2, 3] {
        cpu::set_core(core);
        assert!(dev.transmit(&[core as u8]));
    }
    let s = st.lock().unwrap();
    let last: Vec<u32> = s.notify.iter().map(|(_, i)| *i).collect();
    // The tail holds the one kick per transmit; the bring-up rx/ctrl kicks precede them.
    assert_eq!(&last[last.len() - 4..], &[1, 3, 1, 3]);
}

/// A frame the driver transmits reaches the device through the ring memory,
/// byte for byte, behind the 12-byte modern header.
#[test]
fn transmit_round_trip() {
    dma::reset();
    let (t, st) = fake::device(1, 0);
    let n = virtio::negotiate(t.as_ref()).unwrap();
    let mut dev = virtio::complete(t, &n, String::from("eth0"), 1, None).unwrap();
    cpu::set_core(0);
    assert!(dev.transmit(&[1, 2, 3]));
    fake::step(&st, 1); // the device reads the frame off the ring
    let s = st.lock().unwrap();
    assert_eq!(s.tx, vec![Vec::from([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3])]);
}

/// The transmit queue fills to its size, and only the poll makes room.
#[test]
fn transmit_queue_fills_and_wraps() {
    dma::reset();
    let (t, st) = fake::device(1, 0);
    let n = virtio::negotiate(t.as_ref()).unwrap();
    let mut dev = virtio::complete(t, &n, String::from("eth0"), 1, None).unwrap();
    cpu::set_core(0);
    for i in 0..32u8 {
        assert!(dev.transmit(&[i]), "transmit {i} should have found a buffer");
    }
    assert!(!dev.transmit(&[99])); // every transmit buffer is on the ring
    fake::step(&st, 1); // the device consumes what was on the transmit queue
    dev.poll(0);
    assert!(dev.transmit(&[99])); // a buffer came back, so the ring is in use again
    fake::step(&st, 1);
    let s = st.lock().unwrap();
    assert_eq!(s.tx.len(), 33);
    assert_eq!(s.tx[32][12], 99);
}

/// Frames the device writes to the rx ring come out of receive(), with the
/// 12-byte header stripped.
#[test]
fn receive_round_trip() {
    dma::reset();
    let (t, st) = fake::device(1, 0);
    let n = virtio::negotiate(t.as_ref()).unwrap();
    let mut dev = virtio::complete(t, &n, String::from("eth0"), 1, None).unwrap();
    fake::step(&st, 0); // the device writes into the offered buffers
    let frame = dev.receive().unwrap();
    assert_eq!(frame.len(), 16);
    assert_eq!(&frame, &[0xA5; 16]);
    assert!(dev.receive().is_some()); // the rest of the ring is full too
}

/// The receive round robin drains pairs in turn, so a frame the device
/// steered to pair 1's ring is found after pair 0's ring is empty.
#[test]
fn receive_round_robin_covers_every_pair() {
    dma::reset();
    let (t, st) = fake::device(2, 2);
    let n = virtio::negotiate(t.as_ref()).unwrap();
    let mut dev = virtio::complete(t, &n, String::from("eth0"), 2, Some(&[0, 1, 2, 3, 4])).unwrap();
    fake::step(&st, 2); // pair 1's rx only
    // One receive() call drains a single pair (the current rx_turn); it advances on a miss,
    // so a couple of calls cycle the pairs and find the frame on pair 1.
    let mut found = None;
    for _ in 0..2 {
        if let Some(f) = dev.receive() {
            found = Some(f);
            break;
        }
    }
    let frame = found.expect("the round robin should reach pair 1's ring");
    assert_eq!(frame.len(), 16);
}

/// The mac comes from the device config, in both word halves.
#[test]
fn mac_is_read_from_the_device_config() {
    dma::reset();
    let (t, _st) = fake::device(1, 0);
    let n = virtio::negotiate(t.as_ref()).unwrap();
    let dev = virtio::complete(t, &n, String::from("eth0"), 1, None).unwrap();
    assert_eq!(dev.mac(), [0x52, 0x54, 0x00, 0x12, 0x34, 0x56]);
}

/// The poll reclaims finished buffers; quiet reports the rx ring's
/// exhaustion.
#[test]
fn poll_reclaims_and_quiet_tracks_the_rx_ring() {
    dma::reset();
    let (t, st) = fake::device(1, 0);
    let n = virtio::negotiate(t.as_ref()).unwrap();
    let mut dev = virtio::complete(t, &n, String::from("eth0"), 1, None).unwrap();
    assert!(dev.quiet(0)); // nothing the device has produced yet
    fake::step(&st, 0); // it fills the offered rx ring
    assert!(!dev.quiet(0));
    dev.poll(0);
}
