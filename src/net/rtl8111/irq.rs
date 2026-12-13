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
}

impl Irq {
    pub const fn new(imr: u16) -> Self {
        Self { imr, saved: 0, masked: false, pending: 0 }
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
        }
    }

    /// The poll entry point: the caller has drained the rings. `drained`
    /// true means no more completed descriptors, so the mask is restored and
    /// the device may fire again. While not fully drained the device stays
    /// masked and the caller is expected to re-poll (or rely on the timer
    /// mitigation to wake it).
    pub fn exit(&mut self, regs: &mut dyn Regs, drained: bool) {
        if self.masked && drained {
            self.imr = self.saved;
            regs.write16(r::IMR, self.saved);
            self.masked = false;
            self.pending = 0;
        }
    }

    /// Change the standing mask (e.g. add the timer bit for mitigation) and
    /// program the IMR. A no-op write is skipped when already masked.
    pub fn set_mask(&mut self, regs: &mut dyn Regs, imr: u16) {
        self.imr = imr;
        if !self.masked {
            self.saved = imr;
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
