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

/// The run-loop wake of an idle virtio device, as a decision over its two
/// observable facts so the host tests can hold each branch.
///
/// Event-driven: a used descriptor is announced by the interrupt, and the
/// `pending` flag it leaves behind is how the run loop knows without reading
/// the ring. So `pending` answers `now` - the interrupt already caused the
/// wake and this only keeps the next pass from sleeping on a frame it owns -
/// and so does a device that is not quiet, because a ring behind a mask the
/// driver still holds has no message coming for it, and sleeping on it would
/// be a stall dressed up as coalescing.
///
/// A quiet device with nothing pending asks for no timer at all (`u64::MAX`):
/// there is no deadline the device meets by polling, so the stack's protocol
/// deadlines own the wake, and an idle link costs one interrupt when
/// something happens rather than a poll per ten milliseconds that finds
/// nothing.
#[allow(dead_code)]
pub fn wake(pending: bool, quiet: bool, now: u64) -> u64 {
    if pending || !quiet {
        now
    } else {
        u64::MAX
    }
}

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
/// Receive ring depth asked of a transport that lets the driver choose (MMIO, where
/// QueueNum is writable). A PCI device sets its own depth and this number is only an
/// upper bound on what we can afford to map; `Queue::new` takes the device's.
///
/// The old value here was a bug wearing a constant: 64 against a device advertising
/// 256 made the driver and the device disagree about the ring from the 64th
/// completion onward, which is what killed a download at exactly one ring's worth of
/// frames. See the comment in `Queue::new`.
pub const RX_SLOTS: u16 = 128;

/// Receive buffers actually posted per queue, capped by the ring depth. Fewer than
/// the ring's slots is legal - an unfilled slot is just a frame the device chooses
/// not to have - and it is what keeps three queue pairs and the block device inside
/// one DMA pool: 128 buffers is 196 KiB a pair where the ring's own 256 slots would
/// want 393 KiB.
pub const RX_POST: u16 = 128;
const TX_SLOTS: u16 = 32;
const CTRL_SLOTS: u16 = 16;
const BUF: usize = 1536;
const CTRL_BUF: usize = 32;
const DESC_WRITE: u16 = 2;
const AVAIL_NO_INTERRUPT: u16 = 1;

/// Offset of `used_event` inside the available ring, which sits after the ring
/// itself (2.7.6): `flags`, `idx`, `ring[size]`, `used_event`. Public and named
/// so a test can check the reservation the layout makes for it against the
/// offset the driver writes at - `6 + 2*n` is the region's *size*, `4 + 2*n` is
/// where the field is, and the two are easy to confuse.
pub const AVAIL_USED_EVENT: usize = 4;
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
    /// How many buffers back this queue, which on a transmit ring is fewer than
    /// `size`: the ring has the depth the device gave it, but a driver that keeps
    /// one frame in flight has no use for a buffer per slot. Ids come from here, so
    /// a buffer index outside it is a write outside the allocation.
    buffers: u16,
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
    /// `map` is how many buffers to actually allocate, which is not the ring depth:
    /// the ring is geometry the device dictates, the buffers are what we can have in
    /// flight, and a queue that transmits one frame at a time has no use for a
    /// buffer per slot. `None` means one per slot, which is what a receive ring
    /// wants, since every slot we leave empty is a frame the device has nowhere to
    /// put while the driver is between passes.
    fn new(
        t: &dyn Transport,
        index: u32,
        want: u16,
        buf: usize,
        map: Option<usize>,
        vector: Option<u32>,
    ) -> Option<Self> {
        let l = t.layout();
        t.write_w(&l.queue_sel, index);
        let max = t.read_w(&l.queue_size) as u16;
        if max == 0 {
            return None;
        }
        // How deep the ring is. There are two answers, and which one applies is a
        // property of the transport, not a preference.
        //
        // On PCI there is no QueueNum to write (4.1.4.3): the device reads the
        // available ring at `idx % QueueSize` with the depth *it* advertises, so the
        // driver has to match that number exactly. Picking a smaller one - which is
        // what this driver did while it asked for 64 against a device offering 256 -
        // makes the two disagree about which entry comes next from the 64th
        // completion onward: the device writes past the ring the driver allocated,
        // the driver re-reads a slot from a minute ago, and what comes back looks
        // like a frame with a plausible length over content nobody wrote. On the
        // transmit side it is the same disagreement seen from the other end, and
        // QEMU says so: `virtio: bogus descriptor`. A download dies at exactly one
        // ring of frames because the 65th ACK goes into a slot the device is not
        // reading.
        //
        // On MMIO the depth is writable, so the request stands - and the pool can
        // make us take a shallower ring, which is safe there precisely because the
        // device is told.
        let map = map.unwrap_or((want as usize).min(max as usize));
        let (n, base, bufs, avail_off, used_off) = if l.queue_num.w != Width::None {
            let mut n = (want as usize).min(max as usize);
            let mut m = map.min(n);
            loop {
                let (_, a, u, total) = ring_layout(n);
                if let (Some(b), Some(f)) = (dma::alloc(total, PAGE), dma::alloc(buf * m, 64)) {
                    break (n, b, f, a, u);
                }
                if n <= 16 {
                    return None;
                }
                n = (n / 2).max(16);
                m = m.min(n);
            }
        } else {
            let n = max as usize;
            let (_, a, u, total) = ring_layout(n);
            match (dma::alloc(total, PAGE), dma::alloc(buf * map.min(n), 64)) {
                (Some(b), Some(f)) => (n, b, f, a, u),
                // The device set the depth and the pool cannot carry it. There is
                // no smaller ring that is still correct, so say so by not coming up.
                _ => return None,
            }
        };
        let size = n as u16;
        let buffers = (map.min(n)) as u16;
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
            buffers,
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
            if let Some(vector) = vector.filter(|_| l.msix_vector.w != Width::None) {
                t.write_w(&l.msix_vector, vector);
                // The device confirms by echoing the value; NO_VECTOR
                // means it refuses the entry (4.1.4.3).
                if t.read_w(&l.msix_vector) == NO_VECTOR {
                    return None;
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
        // One 32-bit write at +12 covers both `flags` and `next`, which share the
        // last word of the entry. There is no field at +16: a split-ring descriptor
        // is 16 bytes, so a write there lands on the *following* descriptor's
        // address and clears the low half of it. That is how a receive ring ends up
        // handing the device a null buffer for every id after the first, with the
        // used entry still reporting the packet's true length over a buffer nobody
        // wrote, and it is invisible from the outside: the ring looks alive.
        dma::write32(d + 12, u32::from(flags));
    }

    fn offer(&mut self, id: u16) {
        write16(self.avail + 4 + 2 * (self.avail_idx % self.size) as usize, id);
        self.avail_idx = self.avail_idx.wrapping_add(1);
    }

    /// One used entry at a time: the caller loops until the ring is
    /// drained, and the entry sits at used_idx % size so the 16-bit
    /// counters wrap the way the device's do (2.7).
    /// The address the device was told to write for this id, read back from the
    /// descriptor. Compared against the address the copy reads, this separates a
    /// device that wrote somewhere else from a driver looking in the wrong place.
    fn desc_addr(&self, id: u16) -> usize {
        unsafe { read_volatile((self.desc + 16 * id as usize) as *const u64) as usize }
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

    /// Lift the queue's interrupt mask and nothing else: one store, no
    /// available-ring write, no notification. The way out of the mask
    /// `RX_MODERATION` puts down, cheap enough to run at the end of every drain
    /// pass whether or not the queue was ever masked.
    fn unmask(&self) {
        write16(self.avail, 0);
        dma::publish();
    }

    /// Hand the ring to the device, and - for a ring whose traffic matters
    /// immediately - ask to be told when it comes back.
    ///
    /// `new` masks the ring, because a queue standing up has nothing to interrupt
    /// over, and the mask then stays until someone clears it: the spec says so in
    /// 2.7.7, and a driver that does not re-arm receives by polling, which on this
    /// kernel is a 1 to 10 ms round trip. `signal` is the driver saying which
    /// rings that applies to: receive queues and the block chains, yes, because
    /// something is waiting at the other end of them; transmit queues no, because
    /// a transmitted frame needs no announcement and the ring is reclaimed on the
    /// next poll anyway. With `used_event` naming the next entry rather than zero,
    /// a burst of frames costs one message instead of one per frame.
    fn publish(&self, t: &dyn Transport, signal: bool, kick: bool) {
        write16(self.avail, if signal { 0 } else { AVAIL_NO_INTERRUPT });
        if signal {
            write16(self.avail + AVAIL_USED_EVENT + 2 * self.size as usize, self.used_idx.wrapping_add(1));
        }
        dma::publish();
        write16(self.avail + 2, self.avail_idx);
        dma::publish();
        // The available-ring index is what the device reads; the notification only
        // says "look again". Mid-pass the index has been published and the device
        // will find the buffer when it wants one, so the doorbell waits for the end
        // of the pass: one exit per burst instead of one per frame, which is what
        // the reference driver does too. It is never withheld for a whole pass - a
        // backend that parks until kicked must not have to wait longer than the
        // drain that gave it the buffer.
        if kick {
            t.notify(self.notify_off, self.index);
        }
    }
}

/// Whether the "transmit found no buffer" line has been printed. One line per boot:
/// a driver that keeps refusing is not telling me anything new after the first time,
/// and a silent refusal is indistinguishable on the console from a dead receive ring.
static TX_REFUSED_PRINTED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// How many receive lines the trace in `receive` has printed. Bounded so a boot
/// that misbehaves cannot fill the console with it.
static RX_TRACE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// Completions the moderation carried without a message of their own: every
/// frame the driver took from a queue it already held masked. Not lost - `quiet`
/// is not true while one sits in the used ring, so the run loop comes back for
/// it - but not announced either, and this count is the only evidence of how much
/// of the receive stream the moderation is carrying. Read per sample window by the
/// front end's instrument line.
pub static MASK_BEHIND: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Whether the receive queues are moderated: masked from the second completion
/// of a drain pass until the end of it, so a burst costs the one message it
/// already has instead of one apiece. Compile-time rather than a tunable because
/// it changes what the driver's own bookkeeping means - `rx_masked`, and an
/// interrupt handler that leaves the mask alone - and a switch thrown under a
/// running driver would be a lie about the state it keeps.
pub const RX_MODERATION: bool = true;

/// What a receive path is limited by, measured at the end of every drain pass and
/// read once per sample window by the front end's instrument line. `passes` counts
/// the passes that took at least one frame, `frames_max` is the most any one of
/// them took, `short` counts the passes that ended with an entry still in the used
/// ring, `pending_max` how many were left, and `posted_min` how few buffers the
/// device had to write into at a pass end. Together they separate the two answers
/// that look identical from the outside: a pass that ends over an empty ring took
/// everything the device had, so the ceiling is upstream; a pass that ends over a
/// full one, with the buffers gone, is the ceiling.
pub static DRAIN_PASSES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static DRAIN_SHORT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static DRAIN_FRAMES_MAX: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static DRAIN_PENDING_MAX: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static DRAIN_POSTED_MIN: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(u64::MAX);

/// One window's read of `DRAIN_*`. The maxima and minima are taken rather than
/// read, so a window reports what happened in it and not the whole boot.
#[derive(Clone, Copy, Debug)]
pub struct Drain {
    pub passes: u64,
    pub short: u64,
    pub frames_max: u64,
    pub pending_max: u64,
    pub posted_min: u64,
}

pub fn drain() -> Drain {
    use core::sync::atomic::Ordering::Relaxed;
    let posted = DRAIN_POSTED_MIN.swap(u64::MAX, Relaxed);
    Drain {
        passes: DRAIN_PASSES.load(Relaxed),
        short: DRAIN_SHORT.load(Relaxed),
        frames_max: DRAIN_FRAMES_MAX.swap(0, Relaxed),
        pending_max: DRAIN_PENDING_MAX.swap(0, Relaxed),
        posted_min: if posted == u64::MAX { 0 } else { posted },
    }
}

/// Frames completed under the mask and found when it came off, since the driver
/// attached.
pub fn masked_behind() -> u64 {
    MASK_BEHIND.load(core::sync::atomic::Ordering::Relaxed)
}

/// What the attach line says about the moderation: `off` for a driver that never
/// masks its receive queues, `on` for one that does, and `on, N behind` once a
/// mask has come off over a ring that still held frames - which is the difference
/// between a driver that coalesces and one that has merely written a register.
pub fn moderation_text() -> String {
    use core::sync::atomic::Ordering::Relaxed;
    if !RX_MODERATION {
        return String::from("moderation off");
    }
    let behind = MASK_BEHIND.load(Relaxed);
    if behind == 0 {
        String::from("moderation on")
    } else {
        alloc::format!("moderation on, {behind} behind mask")
    }
}

/// The receive ring depth the driver asks the device for, published for the host
/// tests: an assertion written against a copy of this number is an assertion that
/// quietly stops meaning anything when the ring is resized.
pub const RX_SLOTS_ASKED: u16 = RX_SLOTS;
/// Receive buffers posted per queue, published for the same reason.
pub const RX_BUFFERS_POSTED: u16 = RX_POST;

/// Byte offsets of the three split-ring regions for a queue of `n` entries, and
/// the total bytes needed, per 2.7: the descriptor table is 16*n (align 16), the
/// available ring is 6 + 2*n plus its `used_event` word (align 2), the used ring
/// is 6 + 8*n plus its `avail_event` word (align 4). Both boundaries are rounded
/// up to a page, which is stricter than the spec asks and puts each region on a
/// page of its own. Pure and public so a test can check any queue size without a
/// device in the way - `used_event` sits at `avail + 4 + 2*n` inside a region
/// `6 + 2*n` wide (2.7.6), so a reservation that stops short of it overlaps
/// whatever follows, and a reservation read as an offset lands two bytes late.
pub fn ring_layout(n: usize) -> (usize, usize, usize, usize) {
    let desc = 0;
    let avail = 16 * n;
    let used = (avail + 6 + 2 * n + 2).next_multiple_of(PAGE);
    (desc, avail, used, (used + 6 + 8 * n + 2).next_multiple_of(PAGE))
}

/// One rx/tx pair: the device steers receive by index (5.1.6.5.5), so a
/// pair is the unit the multiqueue command counts.
struct Pair {
    rx: Queue,
    tx: Queue,
    free: Vec<u16>,
    /// The receive buffer held back from the last completion, for the rotating
    /// re-post in `receive`.
    pending: Option<u16>,
    /// Whether this pair's receive queue is sitting behind the interrupt mask
    /// right now: masked from the second frame of a drain until the end of it.
    /// One store per burst either way, and the reason the pair owns the flag
    /// rather than the device is that the mask is per queue.
    rx_masked: bool,
}

impl Pair {
    fn new(t: &dyn Transport, n: u32, rx_vec: Option<u32>, tx_vec: Option<u32>) -> Option<Self> {
        let rx = Queue::new(t, 2 * n, RX_SLOTS, BUF, Some(RX_POST as usize), rx_vec)?;
        // One buffer per transmit slot: the stack hands us a burst whenever it has
        // one, and a transmit that finds no free buffer is a frame dropped on the
        // floor with the stack none the wiser.
        let tx = Queue::new(t, 2 * n + 1, TX_SLOTS, BUF, Some(TX_SLOTS as usize), tx_vec)?;
        // The ids a transmit may use are the buffers it has, not the slots the ring
        // has. Offering an id with no buffer behind it hands the device a descriptor
        // pointing outside our allocation.
        let free = (0..tx.buffers).rev().collect();
        Some(Pair { rx, tx, free, pending: None, rx_masked: false })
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
        let q = Queue::new(t, index, CTRL_SLOTS, CTRL_BUF, None, None)?;
        let free = (0..q.buffers).rev().collect();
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
    /// Frames taken since the stack last said a pass was over, for the pass
    /// accounting in `note_pass_end`.
    pass_taken: u64,
}

unsafe impl Send for VirtioNet {}

impl VirtioNet {
    /// The end of a drain pass, for the `DRAIN_*` counters: what the pass took,
    /// what the ring still held when it ended, and how many buffers the device had
    /// left to write into. Read off the rings rather than a bookkeeping copy,
    /// because the ring is the only witness that cannot disagree with the device.
    fn note_pass_end(&mut self) {
        use core::sync::atomic::Ordering::Relaxed;
        let taken = core::mem::take(&mut self.pass_taken);
        if taken > 0 {
            DRAIN_PASSES.fetch_add(1, Relaxed);
            DRAIN_FRAMES_MAX.fetch_max(taken, Relaxed);
        }
        let (mut pending, mut posted) = (0u64, u64::MAX);
        for pair in &self.pairs {
            pending += read16(pair.rx.used + 2).wrapping_sub(pair.rx.used_idx) as u64;
            posted = posted.min(read16(pair.rx.avail + 2).wrapping_sub(pair.rx.used_idx) as u64);
        }
        if pending > 0 {
            DRAIN_SHORT.fetch_add(1, Relaxed);
        }
        DRAIN_PENDING_MAX.fetch_max(pending, Relaxed);
        DRAIN_POSTED_MIN.fetch_min(posted, Relaxed);
    }
}

impl super::Device for VirtioNet {
    /// The receive queue's acknowledge addresses, for the handler that has a
    /// `(nic, queue)` cookie and no driver to borrow. Queue numbering is the
    /// device's: even is a receive queue, odd its transmit partner, so only the
    /// even ones are asked about.
    fn signal_addrs(&self, queue: usize) -> Option<(usize, usize, usize)> {
        let pair = self.pairs.get(queue / 2)?;
        let r = &pair.rx;
        Some((r.avail, r.avail + AVAIL_USED_EVENT + 2 * r.size as usize, r.used + 2))
    }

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
            if !TX_REFUSED_PRINTED.swap(true, core::sync::atomic::Ordering::Relaxed) {
                crate::println!(
                    "virtio tx: queue {} has no free buffer, {} of {} outstanding; the stack will \
                     see a send that went nowhere",
                    pair.tx.index,
                    pair.tx.buffers - pair.free.len() as u16,
                    pair.tx.buffers
                );
            }
            return false;
        };
        let buf = pair.tx.buf(id);
        dma::zero(buf, self.hdr);
        unsafe {
            copy_nonoverlapping(frame.as_ptr(), (buf + self.hdr) as *mut u8, frame.len());
        }
        pair.tx.set_desc(id, self.hdr + frame.len(), 0);
        pair.tx.offer(id);
        pair.tx.publish(self.t.as_ref(), false, true);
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
        // Whether this completion had a message of its own: a queue already
        // behind the moderation mask was announced by an earlier frame, so this
        // one is riding along on that message, and the count of them is what the
        // instrument line reports.
        let carried = pair.rx_masked;
        let (id, raw) = pair.rx.take()?;
        // The order is: take the entry, look at the buffer, copy it out, and only
        // then put a buffer back in the ring - and never this one, which is still in
        // use. Re-arming the id being read would put the descriptor in front of a
        // device that can write it before the copy has read it, which shows up as a
        // correct length over content nobody wrote.
        let at = pair.rx.buf(id);
        let mut head = [0u8; 4];
        unsafe { copy_nonoverlapping(at as *const u8, head.as_mut_ptr(), 4) };
        let len = raw.clamp(self.hdr, BUF);
        let mut frame = alloc::vec![0u8; len - self.hdr];
        unsafe {
            copy_nonoverlapping((at + self.hdr) as *const u8, frame.as_mut_ptr(), frame.len());
        }
        let mut after = [0u8; 4];
        unsafe { copy_nonoverlapping(at as *const u8, after.as_mut_ptr(), 4) };
        // Rotate the re-post: give the device the buffer held back from the last
        // completion and keep this one. A device that writes the buffer named by
        // the descriptor cannot tell the difference; a driver that reads back the
        // id the device echoed, rather than the one the device was given, can.
        // One offer per take, counted from the moment the entry is read. The buffer
        // being copied out is never the one offered back (it is still in use), and
        // the buffer offered instead is the one held from the previous completion.
        // The first take of a pass has nothing to offer, because the pass end put
        // that buffer back already - and offering it twice is what this driver did
        // for a while: the available count crept past the buffers we own (the
        // instrument showed 134 on a queue holding 128), the device wrote into a
        // buffer the stack was still reading, and the boot lost its receive path
        // somewhere around the seventh frame with nothing complaining.
        if let Some(held) = pair.pending.take() {
            pair.rx.set_desc(held, BUF, DESC_WRITE);
            pair.rx.offer(held);
        }
        pair.pending = Some(id);
        // Interrupt moderation, part one: every completion the driver takes is
        // published with the receive queue masked, so the frames a burst delivers
        // after this one are announced by the message this pass already has rather
        // than one apiece. The mask comes off where the pass ends, in `poll`, which
        // is also where a frame that arrived under it is noticed. With moderation
        // off the queue is published live, which is what the driver used to do: one
        // message per frame, at any rate.
        pair.rx.publish(self.t.as_ref(), !RX_MODERATION, false);
        pair.rx_masked = RX_MODERATION;
        self.pass_taken += 1;
        if carried {
            MASK_BEHIND.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        // Eight lines' worth of the ring's own view, taken by the first
        // completions of a boot: the id echoed back, where its buffer is, the
        // length the device reported, and the first four bytes before and after
        // the copy, which separates a buffer that was never written from a copy
        // that looked in the wrong place.
        // A bounded read-back trace, and it speaks only when something is wrong: the
        // descriptor's stored address not matching the buffer we copied, a length the
        // ring cannot carry, or content whose ethertype is not an ethertype. Those
        // are the signatures of the two ways a receive ring goes quietly wrong - an
        // id offered twice, and a driver indexing a ring the device sizes differently
        // - and both were invisible in the frame counts, which looked healthy while
        // the buffers were being overwritten.
        let desc_at = pair.rx.desc_addr(id);
        // Read the ethertype only when there is one to read: a runt from a device
        // that mis-counted its length is exactly the case worth reporting, and the
        // check must not itself run off the end of the frame.
        let ethertype = if frame.len() >= 14 {
            u16::from_be_bytes([frame[12], frame[13]])
        } else {
            0
        };
        let odd = desc_at != at
            || raw > BUF
            || frame.len() < 14
            || !(ethertype == 0x0800 || ethertype == 0x86dd || ethertype == 0x0806 || ethertype == 0x8035);
        if odd && RX_TRACE.load(core::sync::atomic::Ordering::Relaxed) < 8 {
            RX_TRACE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            crate::println!(
                "virtio rx: queue {} id {id} buf {at:#x} desc says {desc_at:#x} len {raw} copied {len} \
                 head {head:02x?} after {after:02x?} type {ethertype:#06x}",
                pair.rx.index,
            );
        }
        Some(frame)
    }

    /// The end of a drain pass: reclaim the transmit rings, and lift the receive
    /// mask the moderation put down - but only over a ring the device has emptied.
    ///
    /// The order is the whole point. 2.7.7.2 lets a device decide whether to signal
    /// by reading the available ring's flags *after* it has written its used entry,
    /// so a frame completed under the mask is not signalled and a frame completed
    /// after the unmask is. Lifting the mask and then reading the used ring's own
    /// count settles both: whatever finished before the unmask shows in that count,
    /// whatever finishes after sends its own message. Which is why the read is after
    /// the store and not before it - the other order leaves a frame behind.
    ///
    /// Holding the mask over a ring that still holds an entry is what makes this
    /// moderation rather than a change of who asks: the frame this pass took was
    /// announced, the ones queued behind it were not, and the stack is coming back
    /// for them in any case because `quiet` is not true while an entry sits there.
    /// A message for traffic the pass about to run is already going to drain is the
    /// noise, not the signal.
    fn poll(&mut self, _now: u64) {
        for pair in &mut self.pairs {
            pair.reclaim();
            // The rotate holds one buffer back per queue. Inside a pass that is the
            // point - the id the device echoed is the one being read - but between
            // passes it is a hole in the ring the device can hit, and a device that
            // hits it says so and drops the packet. So the held buffer goes back
            // here, which leaves the queue offering its full depth whenever nothing
            // is being drained.
            let mut returned = false;
            if let Some(held) = pair.pending.take() {
                pair.rx.set_desc(held, BUF, DESC_WRITE);
                pair.rx.offer(held);
                returned = true;
            }
            let was_masked = pair.rx_masked;
            let drained = read16(pair.rx.used + 2) == pair.rx.used_idx;
            if was_masked && drained {
                pair.rx_masked = false;
            }
            if returned {
                pair.rx.publish(self.t.as_ref(), !pair.rx_masked, true);
            } else if was_masked && !pair.rx_masked {
                pair.rx.unmask();
            }
        }
        self.note_pass_end();
    }

    fn quiet(&self, _now: u64) -> bool {
        // A ring the stack has not drained is never quiet, and a ring behind a
        // mask the driver still holds is not quiet either: saying so is what
        // keeps the run loop coming back for the frames whose message the
        // moderation swallowed, which is the difference between coalescing and
        // dropping.
        !self.pairs.iter().any(|p| p.rx_masked) && self.pairs.iter().all(|p| read16(p.rx.used + 2) == p.rx.used_idx)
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
        for id in 0..pair.rx.buffers {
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
        pair.rx.publish(tr, true, true);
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
        pass_taken: 0,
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
            ctrl.q.publish(t, true, true);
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

/// Acknowledge one receive queue from the triple `Device::signal_addrs` gives,
/// with no driver in sight.
///
/// Two facts make this more than a flag write. A queue whose `used_event` the
/// device has already passed signals again the instant the message is sent - not
/// a level interrupt, but the same thing from the receiving end: the core the
/// vector names takes the next message immediately, and the one after that, and
/// the boot dies between the ready line and the login prompt with the vector
/// count in the log and nothing after it. So the event index is armed from the
/// used ring's own count in memory, never from a driver's cached copy: the core
/// answering the message is the vector's core, the core draining the ring is the
/// one running the session, and the handler's copy of a counter another core
/// moved is exactly the stale number that re-arms into a storm.
pub fn arm(addrs: (usize, usize, usize)) {
    let (avail, used_event, used_idx) = addrs;
    // Under moderation the mask belongs to the drain pass, not to the message.
    // Clearing it here would unmask the queue in the gap between the interrupt and
    // the poll that answers it, and the next completion would cost a second message
    // for the same burst - which is the one-per-frame behaviour the moderation is
    // there to stop. The used ring's count is still read, because the pass that
    // lifts the mask arms from it.
    if !RX_MODERATION {
        write16(avail, 0);
    }
    write16(used_event, read16(used_idx).wrapping_add(1));
    dma::publish();
}

/// 4.1.5.1.2: tell the device which of its MSI-X entries carries a configuration
/// change, and report what it answered as `(written, read back)`.
///
/// The register resets to `NO_VECTOR`, and a device left holding that value
/// delivers configuration changes the way it would without MSI-X - on this front
/// end, onto an INTx line the driver has already switched off, so a link change is
/// lost rather than delayed. Reading the register back is the only way to know the
/// device took the entry: a device that will not use it says so by answering
/// `NO_VECTOR` again.
///
/// `None` when the transport has no such register, which is the MMIO window's
/// answer - there the driver has no vectors to name at all.
pub fn set_config_vector(t: &dyn Transport, vector: u32) -> Option<(u32, u32)> {
    let l = t.layout();
    if l.config_msix.w == Width::None {
        return None;
    }
    t.write_w(&l.config_msix, vector);
    Some((vector, t.read_w(&l.config_msix)))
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
