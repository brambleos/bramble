//! TX and RX descriptor rings, held in DMA memory.
//!
//! Both rings are power-of-two counts and 256-byte aligned, as the RDSAR and
//! TNPDS registers require (8168B Table 13 note). The NIC's internal pointer
//! wraps at the descriptor carrying EOR (the last slot); the driver tracks its
//! own indices and never writes the NIC's.
//!
//! TX batching: `transmit` queues frames into the ring without touching any
//! register; `flush` rings the TPPoll doorbell exactly once per batch, so a
//! burst of N frames costs one MMIO write no matter how big it is.
//!
//! RX: every buffer is pre-armed with OWN=1; when the NIC clears OWN the frame
//! has arrived. `receive` copies the frame out, counts errors, and re-arms the
//! same buffer immediately, so the ring never loses a slot.

use super::desc;
use super::regs as r;
use super::Dma;
use super::Regs;

const DWORDS: usize = 4;

/// A 16-byte descriptor slot, decoded from its little-endian dwords.
fn dwords(bytes: &[u8]) -> [u32; DWORDS] {
    let mut w = [0u32; DWORDS];
    for i in 0..DWORDS {
        let b = [bytes[i * 4], bytes[i * 4 + 1], bytes[i * 4 + 2], bytes[i * 4 + 3]];
        w[i] = u32::from_le_bytes(b);
    }
    w
}

fn store(dma: &mut dyn Dma, virt: usize, w: [u32; DWORDS]) {
    let mut b = [0u8; 16];
    for i in 0..DWORDS {
        b[i * 4..i * 4 + 4].copy_from_slice(&w[i].to_le_bytes());
    }
    dma.write(virt, &b);
}

/// Read descriptor slot `i` from the ring's DMA memory.
fn load(dma: &mut dyn Dma, base: usize, i: usize) -> [u32; DWORDS] {
    let mut b = [0u8; 16];
    dma.read(base + i * 16, &mut b);
    dwords(&b)
}

/// The transmit ring: `count` 16-byte descriptors and `count` frame buffers,
/// both single allocations.
pub struct TxRing {
    desc: usize,
    pub phys: u64,
    count: usize,
    next: usize,
    head: usize,
    free: usize,
    buf: usize,
    buf_phys: u64,
    buf_size: usize,
    /// Slots posted since the last doorbell, and the slot the last one went into.
    /// Together they are the batch: `end_batch` stamps EOR on that slot, which is
    /// what tells the chip to emit everything posted and to raise one TX_OK for
    /// the whole run rather than one per frame.
    batch: usize,
    last: usize,
}

impl TxRing {
    /// Allocate the ring and its frame buffers. `count` must be a power of two;
    /// the descriptor block is 256-byte aligned, buffers 16-byte aligned
    /// (frame data only needs 8).
    pub fn new(dma: &mut dyn Dma, count: usize, buf_size: usize) -> Option<Self> {
        if count == 0 || count & (count - 1) != 0 {
            return None;
        }
        let (desc, dphys) = dma.alloc(count * 16, 256);
        let (buf, bphys) = dma.alloc(count * buf_size, 16);
        Some(Self {
            desc,
            phys: dphys as u64,
            count,
            next: 0,
            head: 0,
            free: count,
            buf,
            buf_phys: bphys as u64,
            buf_size,
            batch: 0,
            last: 0,
        })
    }

    /// Number of descriptors.
    pub fn len(&self) -> usize {
        self.count
    }

    /// True when the ring holds no descriptors at all (a built ring never does).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// True when no free slot is left; `transmit` must refuse.
    pub fn full(&self) -> bool {
        self.free == 0
    }

    /// Queue one frame. Copies it into the next buffer, arms the descriptor
    /// with OWN=1 (and EOR on the last slot) and returns true. Returns false
    /// for a frame longer than the buffer or a full ring.
    pub fn transmit(&mut self, dma: &mut dyn Dma, frame: &[u8]) -> bool {
        if self.free == 0 || frame.len() > self.buf_size {
            return false;
        }
        let slot = self.next;
        // The frame goes in the buffer block, and only the 16-byte descriptor
        // goes in the ring. Writing the frame at `desc_virt` - which this line
        // did - puts up to 1.5 KB of packet over the descriptor array: the
        // descriptor for this slot is then stored on top of it, so the slot
        // itself looks right, and the *next three* descriptors have been
        // overwritten with payload and are only repaired when they are
        // themselves transmitted. A four-descriptor TX ring therefore worked and
        // every real ring did not, and what it did when it did not work was hand
        // the chip descriptors whose addresses and lengths were payload bytes.
        dma.write(self.buf_virt(slot), frame);
        store(
            dma,
            self.desc_virt(slot),
            desc::tx_desc(frame.len() as u16, slot == self.count - 1, self.buf_phys(slot)),
        );
        dma.fence();
        self.next = (slot + 1) & (self.count - 1);
        self.free -= 1;
        self.batch += 1;
        self.last = slot;
        true
    }

    /// Close the batch: set EOR on the last descriptor posted, so the chip knows
    /// this is where the frames it has been handed stop, and say whether anything
    /// is worth a doorbell.
    ///
    /// EOR belongs here and not on every descriptor. `desc::tx_desc` deliberately
    /// posts without it: a descriptor with EOR set is an instruction to emit what
    /// it holds and stop looking, so stamping it on each frame turns a batch back
    /// into one doorbell-less transmit per packet and one TX_OK interrupt apiece,
    /// which is the thing the batch exists to avoid. It belongs on the *last
    /// descriptor of the batch* - and it has to be on it at all, because a
    /// descriptor posted without EOR and without a later batch reaching that slot
    /// leaves the frame sitting in the chip with no reason to ever go out. Earlier
    /// versions of this file set the flag when the slot index happened to be the
    /// last of the ring, which is a wrap, not a batch boundary: 1023 frames in
    /// every 1024 went out only when the ring came around and collected them.
    pub fn end_batch(&mut self, dma: &mut dyn Dma) -> usize {
        let n = self.batch;
        if n == 0 {
            return 0;
        }
        self.batch = 0;
        let mut w = load(dma, self.desc, self.last);
        w[0] |= desc::EOR;
        store(dma, self.desc_virt(self.last), w);
        dma.fence();
        n
    }

    /// The TPPoll doorbell: one write per batch, not per frame (8169 1.21
    /// section 6.6). The caller decides the batch boundary.
    pub fn flush(&self, regs: &mut dyn Regs) {
        regs.write32(r::TP_POLL, 0);
    }

    /// Slots posted and not yet doorbelled.
    pub fn batched(&self) -> usize {
        self.batch
    }

    /// Reclaim completed descriptors (OWN cleared by the NIC). Returns how
    /// many slots were reclaimed.
    pub fn reclaim(&mut self, dma: &mut dyn Dma) -> usize {
        let mut got = 0;
        while self.free < self.count {
            if desc::owned(load(dma, self.desc, self.head)[0]) {
                break;
            }
            self.head = (self.head + 1) & (self.count - 1);
            self.free += 1;
            got += 1;
        }
        got
    }

    /// The virtual address of descriptor slot `i`.
    pub fn desc_virt(&self, i: usize) -> usize {
        self.desc + i * 16
    }

    /// The virtual address of the frame buffer of slot `i`.
    pub fn buf_virt(&self, i: usize) -> usize {
        self.buf + i * self.buf_size
    }

    /// The virtual address of the whole buffer block, for the host test fake.
    pub fn buf_virt_base(&self) -> usize {
        self.buf
    }

    /// The buffer capacity in bytes, for the test fake to size its memory.
    pub fn buf_size(&self) -> usize {
        self.buf_size
    }

    fn buf_phys(&self, i: usize) -> u64 {
        self.buf_phys + (i * self.buf_size) as u64
    }
}

/// How many receive lines the trace in `RxRing::receive` has printed. Bounded so
/// a boot that misbehaves cannot fill the console with it, mirroring the virtio
/// driver's read-back trace (8 lines per boot).
static RX_TRACE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

/// The receive ring: `count` pre-armed 16-byte descriptors and `count` frame
/// buffers. RX buffers must be 8-byte aligned and a multiple of 8 bytes
/// (8168B Table 56 note), so the buffer block is aligned 16 and each slot is
/// the 1600-byte default, which is a multiple of 8.
pub struct RxRing {
    desc: usize,
    pub phys: u64,
    count: usize,
    next: usize,
    buf: usize,
    buf_phys: u64,
    buf_size: usize,
    /// Frames dropped because of a descriptor error bit (CRC, runt, ...).
    pub errors: u64,
}

impl RxRing {
    /// Allocate the ring and its buffers and arm every descriptor with OWN=1
    /// and EOR on the last slot. The NIC can start writing immediately.
    pub fn new(dma: &mut dyn Dma, count: usize, buf_size: usize) -> Option<Self> {
        if count == 0 || count & (count - 1) != 0 || buf_size & 7 != 0 {
            return None;
        }
        let (desc, dphys) = dma.alloc(count * 16, 256);
        let (buf, bphys) = dma.alloc(count * buf_size, 16);
        let mut ring = Self {
            desc,
            phys: dphys as u64,
            count,
            next: 0,
            buf,
            buf_phys: bphys as u64,
            buf_size,
            errors: 0,
        };
        ring.arm_all(dma);
        Some(ring)
    }

    fn arm_all(&mut self, dma: &mut dyn Dma) {
        for i in 0..self.count {
            self.rearm(dma, i);
        }
        dma.fence();
    }

    /// Re-arm one descriptor: the same buffer, OWN back to 1, EOR preserved.
    fn rearm(&mut self, dma: &mut dyn Dma, i: usize) {
        let eor = i == self.count - 1;
        store(dma, self.desc_virt(i), desc::rx_desc(self.buf_size as u16, eor, self.buf_phys(i)));
    }

    /// Take the next received frame into `out`. Returns the length (CRC
    /// included, as the NIC reports it). Error descriptors are dropped and
    /// counted without being returned. Returns None when no descriptor has
    /// been completed by the NIC.
    pub fn receive(&mut self, dma: &mut dyn Dma, out: &mut [u8]) -> Option<usize> {
        let mut tries = self.count;
        while tries > 0 {
            tries -= 1;
            let slot = self.next;
            let w = load(dma, self.desc, slot);
            if desc::owned(w[0]) {
                return None;
            }
            let info = desc::rx_info(w[0]);
            if !info.last || info.bad() {
                self.errors += 1;
                self.rearm(dma, slot);
                self.next = (slot + 1) & (self.count - 1);
                continue;
            }
            let len = (info.len as usize).min(self.buf_size).min(out.len());
            dma.read(self.buf_virt(slot), &mut out[..len]);
            // Eight lines' worth of the ring's own view, taken by the first good
            // completions of a boot: the status word the NIC echoed, the buffer it
            // was given, the length it reported, and the first four bytes before
            // and after the copy, which separates a buffer that was never written
            // from a copy that looked in the wrong place.
            if RX_TRACE.load(core::sync::atomic::Ordering::Relaxed) < 8 {
                RX_TRACE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                let mut head = [0u8; 4];
                head[..len.min(4)].copy_from_slice(&out[..len.min(4)]);
                let mut after = [0u8; 4];
                let gap = (self.buf_size - len).min(4);
                if gap > 0 {
                    dma.read(self.buf_virt(slot) + len, &mut after[..gap]);
                }
                // Kernel log only: a bring-up trace, not something the screen needs.
                crate::console::log_line(&alloc::format!(
                    "rtl8111 rx: slot {slot} desc {:#010x} buf {:#x} len {len} head {:?} after {:?}",
                    w[0],
                    self.slot_phys(slot),
                    &head[..],
                    &after[..],
                ));
            }
            self.rearm(dma, slot);
            dma.fence();
            self.next = (slot + 1) & (self.count - 1);
            return Some(len);
        }
        None
    }

    /// The virtual address of descriptor slot `i`.
    pub fn desc_virt(&self, i: usize) -> usize {
        self.desc + i * 16
    }

    /// The virtual address of the frame buffer of slot `i`.
    pub fn buf_virt(&self, i: usize) -> usize {
        self.buf + i * self.buf_size
    }

    /// The virtual address of the whole buffer block, for the host test fake.
    pub fn buf_virt_base(&self) -> usize {
        self.buf
    }

    /// The buffer capacity in bytes.
    pub fn buf_size(&self) -> usize {
        self.buf_size
    }

    /// The descriptor count.
    pub fn len(&self) -> usize {
        self.count
    }

    /// True when the ring holds no descriptors at all (a built ring never does).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Peek without consuming: true when the descriptor at the head has been
    /// completed by the NIC (OWN cleared). Used by the poll quiescence check.
    pub fn pending(&self, dma: &mut dyn Dma) -> bool {
        !desc::owned(load(dma, self.desc, self.next)[0])
    }

    /// The physical address of buffer slot `i`, for the test fake's
    /// descriptor injection.
    pub fn slot_phys(&self, i: usize) -> u64 {
        self.buf_phys + (i * self.buf_size) as u64
    }

    fn buf_phys(&self, i: usize) -> u64 {
        self.buf_phys + (i * self.buf_size) as u64
    }
}
