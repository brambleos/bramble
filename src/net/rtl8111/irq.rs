//! Interrupt handling: ISR decode, write-1-to-clear acknowledgement, and the
//! mask-in-IRQ / unmask-after-drain mitigation pattern.
//!
//! Pattern (the task's "interrupt mitigation on"): when the line fires, the
//! handler reads the ISR, acknowledges every set bit by writing 1s back
//! (8168B Table 6 note), records them, and masks the device (IMR = 0). The
//! poll path then drains the rings; once nothing is left it restores the mask.
//! While masked the device cannot re-fire, so a burst of packets costs one
//! interrupt and one drain instead of one interrupt per packet. A TimerInt
//! (TCTR/TimerInt, 8168B Table 13) gives a bounded wake when the line stays
//! quiet: with the timer bit in the IMR the driver gets a periodic interrupt
//! whose period is `period` in 8 ns units.

use super::regs as r;
use super::Regs;

/// One entry per ISR bit the driver can care about, in bit order.
pub const EVENT_NAMES: [&str; 11] = [
    "rx-ok",
    "rx-err",
    "tx-ok",
    "tx-err",
    "rx-desc",
    "link",
    "fifo-of",
    "tx-desc",
    "sw-int",
    "fifo-emp",
    "timer",
];

/// The bit positions those names refer to, in the same order.
pub const EVENT_BITS: [u16; 11] = [
    r::INT_RX_OK,
    r::INT_RX_ERR,
    r::INT_TX_OK,
    r::INT_TX_ERR,
    r::INT_RX_DESC,
    r::INT_LINK,
    r::INT_FIFO_OF,
    r::INT_TX_DESC,
    r::INT_SW,
    r::INT_FIFO_EMP,
    r::INT_TIMER,
];

/// True for each event whose ISR bit is set.
pub fn events(isr: u16) -> [bool; 11] {
    let mut out = [false; 11];
    for (i, bit) in EVENT_BITS.iter().enumerate() {
        out[i] = isr & bit != 0;
    }
    out
}

/// The interrupt state of one device instance.
pub struct Irq {
    /// The mask programmed in the IMR right now.
    imr: u16,
    /// The mask that was in force when we masked, for the unmask.
    saved: u16,
    masked: bool,
    /// ISR bits seen while masked, kept for logging and for the wiring layer.
    pending: u16,
    /// Interrupts in a row that left nothing to do and came right after the last one.
    idle: u16,
    /// Fault bits that kept coming back for nothing and are not listened to any more.
    dropped: u16,
    /// The mask was closed since the last turn of the driver.
    fresh: bool,
    /// When the mask was last opened.
    opened: u64,
    /// How often the mask was kept back, for the report.
    pub held: u32,
}

/// So many interrupts in a row for nothing are a condition the card keeps reporting,
/// not traffic.
const STORM: u16 = 1000;
/// The time from one opening of the mask to the next while that lasts. It is also how
/// close together two interrupts are to be taken for parts of the same storm.
const HOLD_US: u64 = 1_000;
fn hold() -> u64 {
    crate::timer::us_to_ticks(HOLD_US)
}

/// What may be dropped then. Frames, sends and the link are always listened to: the
/// counters of the other three are read without an interrupt as well.
const DROPPABLE: u16 = r::INT_RX_ERR | r::INT_TX_ERR | r::INT_FIFO_OF;

impl Irq {
    pub const fn new(imr: u16) -> Self {
        Self { imr, saved: 0, masked: false, pending: 0, idle: 0, dropped: 0, fresh: false, opened: 0, held: 0 }
    }

    /// The mask currently programmed.
    pub fn mask(&self) -> u16 {
        self.imr
    }

    /// True while the device is masked (between a line and its drain).
    pub fn is_masked(&self) -> bool {
        self.masked
    }

    /// ISR bits collected while masked.
    pub fn pending(&self) -> u16 {
        self.pending
    }

    /// The IRQ entry point: acknowledge `isr` (write 1 to clear, 8168B Table
    /// 6) and mask the device. Safe to call while already masked; the bits
    /// are just added to the pending set.
    pub fn enter(&mut self, regs: &mut dyn Regs, isr: u16) {
        regs.write16(r::ISR, isr);
        self.pending |= isr & self.imr;
        if !self.masked {
            self.saved = self.imr;
            self.imr = 0;
            regs.write16(r::IMR, 0);
            self.masked = true;
            self.fresh = true;
        }
    }

    /// The poll entry point: the caller has drained the rings. `drained`
    /// true means no more completed descriptors, so the mask is restored and
    /// the device may fire again. While not fully drained the device stays
    /// masked and the caller is expected to re-poll (or rely on the timer
    /// mitigation to wake it). `useful` says that the turn found something to do.
    ///
    /// A card that interrupts again the moment it is listened to, and has nothing to
    /// say, would keep core 0 awake for good. After `STORM` of those the fault bits
    /// behind it are dropped; when it is not a fault bit, the mask opens once in
    /// `HOLD_US` and no more. The first pause or the first frame ends that.
    pub fn exit(&mut self, regs: &mut dyn Regs, drained: bool, useful: bool, now: u64) {
        if !self.masked || !drained {
            return;
        }
        let late = now.saturating_sub(self.opened) > hold();
        if core::mem::take(&mut self.fresh) {
            if late {
                self.idle = 0;
            } else if useful {
                self.idle = if self.idle >= STORM { STORM - 32 } else { 0 };
            } else if self.idle < STORM {
                self.idle += 1;
            }
            if self.idle >= STORM {
                let faults = self.pending & DROPPABLE;
                if faults != 0 {
                    self.idle = 0;
                    self.dropped |= faults;
                    self.saved &= !faults;
                } else {
                    self.held = self.held.wrapping_add(1);
                }
            }
        }
        if self.idle >= STORM && !late {
            return;
        }
        self.imr = self.saved;
        regs.write16(r::IMR, self.saved);
        self.masked = false;
        self.pending = 0;
        self.opened = now;
    }

    /// When a mask that is kept back is due to be opened.
    pub fn opens_at(&self) -> Option<u64> {
        (self.masked && self.idle >= STORM).then(|| self.opened.saturating_add(hold() + 1))
    }

    /// The fault bits no longer listened to.
    pub fn dropped(&self) -> u16 {
        self.dropped
    }

    /// Change the standing mask (e.g. add the timer bit for mitigation) and
    /// program the IMR. A no-op write is skipped when already masked.
    pub fn set_mask(&mut self, regs: &mut dyn Regs, imr: u16) {
        self.saved = imr;
        if !self.masked {
            self.imr = imr;
            regs.write16(r::IMR, imr);
        }
    }
}

/// The TimerInt value for a period of `us` microseconds, at 8 ns per tick
/// (125 MHz PCIe clock, 8168B TCTR note).
pub const fn timer_value(us: u64) -> u32 {
    (us * 1000 / 8) as u32
}

/// Enable the timer mitigation with a period in microseconds (0 disables it).
pub fn set_mitigation(regs: &mut dyn Regs, period_us: u64) {
    regs.write32(r::TIMER_INT, timer_value(period_us));
}
