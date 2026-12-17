//! RTL8111 (Realtek 8168/8169 family) Gigabit Ethernet driver core, pure and
//! testable without hardware.
//!
//! The driver never touches hardware directly: every MMIO register access goes
//! through the `Regs` trait and every DMA access through the `Dma` trait, so
//! the whole state machine runs under the host test fake. No polling loops
//! spin: every wait (software reset, PHY auto-negotiation) is a bounded,
//! resumable state machine the caller drives with a timestamp.
//!
//! Sources, all public and non-GPL:
//! - Realtek "RTL8111B/RTL8168B Registers Datasheet" 1.0, Track ID
//!   JATR-1076-21 (2006): BAR0 map (Table 13, pp. 2-3), IMR/ISR (Tables 5-6),
//!   TCR (Table 7), RCR (Table 8), 9346CR (p. 11), PHYAR (p. 14), RMS/C+CR/
//!   RDSAR/MTPS (Tables 18-21), descriptor formats (Tables 52-58, pp. 54-61),
//!   internal PHY register set (section 3, pp. 16-22).
//! - Realtek "RTL8169 datasheet" Rev 1.21 (2002-03-27): the 8139-compatible
//!   map this family keeps; TCR/RCR field layout (6.8-6.9), TPPoll (6.6),
//!   9346 timing (6.10), PHYAR protocol (6.13), C+CR (6.24), RDSAR (6.25).
//! - Realtek "RTL8169SC/RTL8110SC Registers" 1.0 (2004): same family, wake-on-
//!   LAN and PHY notes.
//! - Realtek "RTL8111G(S) datasheet" 1.5 (2012): silicon description.
//! - OpenBSD re(4) v1.224 (2026-04-13) and its BSD-4-Clause rtl81x9reg.h:
//!   XID revision table, per-revision init quirks, 9346 bit-bang, reset and
//!   PHY wait bounds, the C+CR key write.
//!
//! Revisions handled: 8168C through 8168H (plus the 8411 group), identified by
//! the read-only XID field of TCR. The Wyse 5070 card is an 8168E-class part;
//! every revision difference this driver knows is encoded in
//! `chip::Rev`.
//!
//! TODO (documented, not guessed): PCI C+ configuration space at BAR0 offset
//! 0x0100 (8168E and later: 8KB of C+ registers, e.g. the C+ interrupt
//! management block) is used by the BSD drivers only on the newest variants
//! and is not covered by the public register datasheets; the driver uses the
//! classic BAR0 map plus MSI/MSI-X from PCI capability space only.

pub mod chip;
pub mod desc;
pub mod irq;
pub mod regs;
/// The PCI front end: find the function, take its BAR, program its interrupt.
/// wyse only, and only since Stage 5 step 1 put it in the kernel image.
#[cfg(feature = "wyse")]
pub mod pci;
pub mod ring;

use super::mii;
use chip::{PhyOp, Rev, Reset};
use ring::{RxRing, TxRing};

/// The run-loop wake of an idle RTL8111 device, as a decision over its three
/// observable facts so the host tests can hold each branch.
///
/// Event-driven first: `pending` is the flag the interrupt path sets when a
/// frame or a link change arrives, so it answers `now` - the interrupt already
/// caused the wake, and this keeps the next pass from sleeping on work it
/// owns. A not-ready device is in its reset pipeline, which `poll` advances
/// one bounded step per pass; it asks for the next instant because the
/// pipeline's waits (the 10 ms reset, the 2.5 ms PHY access) are short and
/// boot-only, and a tight loop for a few hundred milliseconds at attach is
/// cheaper than the machinery to schedule it.
///
/// A ready device with link down keeps one wake a second: the link can come
/// back with nothing to send, and a per-second check is the cheapest cadence
/// that still notices, a thousand times cheaper than the old per-millisecond
/// one.
///
/// A ready device with link up and nothing pending needs no timer in the
/// end: both things that used to need a rhythm arrive by interrupt, a frame
/// by the RX status bit and a link change by the LinkChg bit in the same
/// status word, on the same line. Until a card run on the 5070 shows that
/// interrupt path holding over a long idle, it keeps the same one-wake-a-
/// second check as a safety net: the MSI path has only been exercised in
/// QEMU, and one lost interrupt on the real chip would otherwise stall the
/// network until something unrelated woke core 0. The cost is one wake a
/// second against the ~180 the rest of the idle path leaves. When that card
/// run passes, only the link-up return goes back to `u64::MAX`; the
/// constant stays for the link-down check.
const LINK_CHECK_US: u64 = 1_000_000;

pub fn next_wake(ready: bool, link_up: bool, pending: bool, now: u64) -> u64 {
    if pending || !ready {
        return now;
    }
    if !link_up {
        return now.saturating_add(crate::timer::us_to_ticks(LINK_CHECK_US));
    }
    // The safety net described above; `u64::MAX` once the card run passes.
    now.saturating_add(crate::timer::us_to_ticks(LINK_CHECK_US))
}

/// MMIO register access over BAR0. Offsets are bytes; the access width must
/// match the register (C+CR is word-only, RDSAR/TNPDS are 64-bit pairs of
/// dwords, the rest byte/word/dword). The host test fake implements this with
/// a byte array.
pub trait Regs {
    fn read8(&self, off: u16) -> u8;
    fn read16(&self, off: u16) -> u16;
    fn read32(&self, off: u16) -> u32;
    fn write8(&mut self, off: u16, v: u8);
    fn write16(&mut self, off: u16, v: u16);
    fn write32(&mut self, off: u16, v: u32);
}

/// DMA memory access. `alloc` returns (virtual, physical) for a block of
/// `bytes` aligned to `align` (a power of two); `read`/`write` move frame
/// bytes; `fence` orders descriptor writes before the NIC consumes them (a
/// PCIe posted-write flush; a no-op under the host fake). All methods take
/// `&mut self`: the kernel's DMA pool and the test fake both keep state.
pub trait Dma {
    fn alloc(&mut self, bytes: usize, align: usize) -> (usize, usize);
    fn read(&mut self, virt: usize, out: &mut [u8]);
    fn write(&mut self, virt: usize, in_: &[u8]);
    /// One aligned dword in one store, for what the chip may be reading meanwhile.
    fn write32(&mut self, virt: usize, v: u32);
    fn fence(&mut self);
}

/// TX ring depth: 128 descriptors, one 1600-byte buffer each (128 KB). A deep
/// TX ring is what lets `flush` batch a whole burst behind one TPPoll write.
pub const TXQ: usize = 128;
/// RX ring depth: 128 descriptors, one 1600-byte buffer each (128 KB).
pub const RXQ: usize = 128;
/// Frame buffer size: 1518 (or 1522 with VLAN) + 4 FCS + 8 padding, 8-aligned.
pub const BUF: usize = 1600;

/// PHY register addresses, Clause 22 (8168B section 3.1: the internal PHY
/// keeps the standard register set at the standard addresses).
pub const PHY_BMCR: u8 = 0x00;
pub const PHY_BMSR: u8 = 0x01;
/// Basic mode control: auto-negotiation enable (bit 12), restart (bit 9).
pub const BMCR_AN_ENABLE: u16 = 1 << 12;
pub const BMCR_AN_RESTART: u16 = 1 << 9;
/// Basic mode status: link (bit 2), auto-negotiation complete (bit 5).
pub const BMSR_LINK: u16 = 1 << 2;
pub const BMSR_AN_COMPLETE: u16 = 1 << 5;

/// The init pipeline. `Ready` means the NIC is accepting traffic; the phases
/// before it are all resumable.
enum Phase {
    /// The bounded software reset; the machine is stored so its armed state
    /// and start time survive across calls.
    Reset(Reset),
    /// The init write list has gone out, engines on; start auto-negotiation.
    Init,
    /// A PHYAR access in flight; `poll` counts the BMSR polls already made.
    Phy { op: Option<PhyOp>, poll: u32 },
    Ready,
}

/// Max BMSR polls before giving up on one auto-negotiation round (2.5 ms per
/// access at the worst, so 20 is a bound of a few hundred ms of wall time
/// across the caller's wakes).
const MAX_AN_POLLS: u32 = 20;

/// One RTL8111 device: its revision, rings, interrupt state and the init
/// pipeline. The driver holds no `&mut` hardware handle: every entry point
/// takes the `Regs`/`Dma` impls, which the kernel wiring and the host test
/// each provide.
pub struct Nic {
    /// Station address, from the EEPROM at probe time (9346 bits 7:0, word 3
    /// of the 16-bit EEPROM map, 8169 1.21 section 6.11 note).
    pub mac: [u8; 6],
    /// The revision decoded from the TCR XID field.
    pub rev: Rev,
    /// The hardware name for boot messages, e.g. "rtl8111".
    pub name: &'static str,
    pub tx: TxRing,
    pub rx: RxRing,
    pub irq: irq::Irq,
    /// A frame was handed out since the last turn.
    fetched: bool,
    /// The last link the driver resolved, or the 100M default before the
    /// first auto-negotiation completes.
    pub link: mii::Link,
    /// Whether the link is up, from the PHY status.
    pub link_up: bool,
    phase: Phase,
    /// The XID raw value, for diagnostics.
    pub xid: u32,
}

impl Nic {
    /// Build the driver for one detected function. Reads the TCR XID field to
    /// identify the revision, allocates the rings from `dma`, and pre-arms the
    /// RX ring. The engines stay off until `init` runs its pipeline. Returns
    /// None if the DMA allocator refuses.
    pub fn new(regs: &dyn Regs, dma: &mut dyn Dma, mac: [u8; 6], name: &'static str) -> Option<Self> {
        let xid = regs.read32(regs::TCR) & regs::TCR_XID;
        let tx = TxRing::new(dma, TXQ, BUF)?;
        let rx = RxRing::new(dma, RXQ, BUF)?;
        Some(Self {
            mac,
            rev: Rev::from_xid(xid),
            name,
            tx,
            rx,
            irq: irq::Irq::new(chip::DEFAULT_IMR),
            fetched: false,
            link: mii::Link { mbps: 100, full: false },
            link_up: false,
            phase: Phase::Reset(Reset::new()),
            xid,
        })
    }

    /// Run the init pipeline one step: the bounded software reset, the init
    /// write list, the PHY auto-negotiation, then ready. Returns true once the
    /// NIC is accepting traffic. The caller re-enters on each wake; every wait
    /// is bounded (10 ms reset, 2.5 ms per PHY access, 20 BMSR polls).
    pub fn init(&mut self, regs: &mut dyn Regs, dma: &mut dyn Dma, now: u64) -> bool {
        match &mut self.phase {
            Phase::Reset(rst) => {
                if rst.idle() {
                    match rst.start(regs, now) {
                        chip::Step::Done(_) => {}
                        _ => return false,
                    }
                } else {
                    match rst.step(regs, now) {
                        chip::Step::Done(_) => {}
                        chip::Step::Wait => return false,
                        // Reset stuck: the engines are off, report and stop.
                        chip::Step::TimedOut => return false,
                    }
                }
                let list = chip::init_list(self.rev, self.mac, self.tx.phys, self.rx.phys);
                for w in &list.writes[..list.len] {
                    let v = if w.rmw {
                        let cur = match w.width {
                            1 => u32::from(regs.read8(w.off)),
                            2 => u32::from(regs.read16(w.off)),
                            _ => regs.read32(w.off),
                        };
                        cur | w.value
                    } else {
                        w.value
                    };
                    match w.width {
                        1 => regs.write8(w.off, v as u8),
                        2 => regs.write16(w.off, v as u16),
                        _ => regs.write32(w.off, v),
                    }
                }
                if self.rev.rx_gated() {
                    let misc = regs.read32(regs::MISC);
                    regs.write32(regs::MISC, misc & !regs::MISC_RXDV_GATE);
                }
                dma.fence();
                self.phase = Phase::Init;
                false
            }
            Phase::Init => {
                // Engines are on; start the auto-negotiation write.
                self.phase = Phase::Phy {
                    op: Some(PhyOp::write(regs, PHY_BMCR, BMCR_AN_ENABLE | BMCR_AN_RESTART)),
                    poll: 0,
                };
                false
            }
            Phase::Phy { op, poll } => {
                // No access in flight: begin the next BMSR poll read.
                if op.is_none() && *poll < MAX_AN_POLLS {
                    *op = Some(PhyOp::read(regs, PHY_BMSR));
                    return false;
                }
                let Some(mut o) = op.take() else {
                    // Out of polls: the PHY never signalled completion. The
                    // engines are running; take the last status as the link.
                    self.phase = Phase::Ready;
                    return true;
                };
                match o.step(regs, now) {
                    chip::Step::Wait => {
                        *op = Some(o);
                        false
                    }
                    chip::Step::TimedOut => {
                        *op = None;
                        *poll += 1;
                        false
                    }
                    chip::Step::Done(bmsr) => {
                        let p = *poll + 1;
                        *poll = p;
                        *op = None;
                        let done = bmsr & BMSR_AN_COMPLETE != 0 || p >= MAX_AN_POLLS;
                        self.update_link(regs.read8(regs::PHY_STATUS));
                        if done {
                            self.phase = Phase::Ready;
                            true
                        } else {
                            false
                        }
                    }
                }
            }
            Phase::Ready => true,
        }
    }

    /// Resolve the link from what PHY_STATUS says (0x006C: full duplex, link, and
    /// speed bits per OpenBSD RL_GMEDIASTAT_*). The caller has read it already: a
    /// register read waits for the card and costs half a microsecond.
    fn update_link(&mut self, gs: u8) {
        self.link_up = gs & regs::PHY_STATUS_LINK != 0;
        if !self.link_up {
            return;
        }
        let mbps = if gs & regs::PHY_STATUS_1000 != 0 {
            1000
        } else if gs & regs::PHY_STATUS_10 != 0 {
            10
        } else {
            100
        };
        self.link = mii::Link { mbps, full: gs & regs::PHY_STATUS_FDX != 0 };
    }

    /// Queue one frame for transmit. Returns false when the ring is full or
    /// the frame is too large; the caller keeps the frame in that case.
    /// The TPPoll doorbell is not rung here; `flush` does it once per batch.
    pub fn transmit(&mut self, dma: &mut dyn Dma, frame: &[u8]) -> bool {
        self.tx.transmit(dma, frame)
    }

    /// Close the batch and ring the TPPoll doorbell: one register write for
    /// everything queued since the last call. Returns the number of frames that
    /// just became the chip's problem, zero when nothing was waiting, which is the
    /// common case and costs no register write.
    ///
    /// Someone has to call this after posting: the chip looks at its ring when it
    /// is told to, and a descriptor in memory alone is a frame that never leaves.
    pub fn flush(&mut self, regs: &mut dyn Regs) -> usize {
        let n = self.tx.end_batch();
        if n != 0 {
            self.tx.flush(regs);
        }
        n
    }

    /// Take the next received frame into `out`. Returns the length (FCS
    /// included, as the NIC reports it; strip 4 for the payload). Error
    /// descriptors are dropped and counted in `self.rx.errors`.
    pub fn receive(&mut self, dma: &mut dyn Dma, out: &mut [u8]) -> Option<usize> {
        let got = self.rx.receive(dma, out);
        self.fetched |= got.is_some();
        got
    }

    /// The poll entry point: drive the init pipeline if not ready, check the
    /// link, take back what was sent, and release the interrupt mask once every
    /// frame that came in has been fetched. Frames are not consumed here; the
    /// wiring layer takes them with `receive`. Returns true when the NIC is
    /// ready and nothing waits to be fetched.
    pub fn poll(&mut self, regs: &mut dyn Regs, dma: &mut dyn Dma, now: u64) -> bool {
        let ready = match self.phase {
            Phase::Ready => true,
            _ => self.init(regs, dma, now),
        };
        // Link: one register read a turn. A link that comes up has finished its
        // negotiation; asking for another one here would take it down again.
        let was_up = self.link_up;
        if ready {
            self.update_link(regs.read8(regs::PHY_STATUS));
        }
        // A doorbell rung while the chip is still sending can be missed (OpenBSD
        // re_txeof says so of the PCI Express parts). What went out is the moment
        // to ring again for what is still waiting; the last frame rings for nobody.
        let sent = self.tx.reclaim(dma) != 0;
        if sent && self.tx.outstanding() != 0 {
            self.tx.flush(regs);
        }
        // Frames not fetched yet keep the card quiet; sent ones do not, they are
        // dealt with. Held back for those as well, the mask stayed on after every
        // frame sent, and nothing that came in was noticed before the next second.
        let drained = !self.rx.pending(dma);
        let useful = sent || self.link_up != was_up || core::mem::take(&mut self.fetched);
        self.irq.exit(regs, drained, useful, now);
        ready && drained
    }

    /// The IRQ entry point: acknowledge the line and mask the device. The
    /// wiring layer calls this from the interrupt handler with the ISR value
    /// it read; `poll` releases the mask after draining. The mask stays on
    /// until `poll` proves the rings quiescent, so a burst costs one line.
    pub fn irq(&mut self, regs: &mut dyn Regs, isr: u16) {
        self.irq.enter(regs, isr);
    }

    /// The current speed/duplex, for the wiring layer's Link reporting.
    pub fn speed(&self) -> Option<mii::Link> {
        if self.link_up {
            Some(self.link)
        } else {
            None
        }
    }

    /// Reclaim completed TX slots and report how many, for diagnostics and
    /// for the poll drain accounting.
    pub fn reclaim_tx(&mut self, dma: &mut dyn Dma) -> usize {
        self.tx.reclaim(dma)
    }
}
