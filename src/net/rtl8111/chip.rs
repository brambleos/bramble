//! Chip identification and the reset / init sequences.
//!
//! Revision identification: the 10-bit XID field of TCR (bits 30:26 + bit 23,
//! read-only). Values per the BSD-licensed OpenBSD rtl81x9reg.h (RL_HWREV_*);
//! the public 2006 datasheet does not print the table.
//!
//! Reset: the datasheet's RST bit (Command register 0x0037) is set by a write of
//! that bit alone and self-clears. OpenBSD's re_reset polls it for up to
//! 1000 x 10 us = 10 ms. Here the wait is a resumable state machine: the caller
//! supplies elapsed time (microseconds) and re-enters `step` on each wake, so
//! nothing ever spins.
//!
//! Init: a fixed-size, allocation-free list of plain BAR0 writes, ordered as
//! the datasheet and OpenBSD re_init require: C+CR first (it is the key that
//! unlocks the C+ mode), the 9346 config-write bracket around the MAC/CFGx
//! writes, the 64-bit ring start addresses, then the engine enables. The PHY
//! auto-negotiation is a separate PHYAR step driven after the list (see the
//! Nic).

use super::regs as r;
use super::Regs;

/// The 8168 revisions a Realtek Gigabit card of this era can be, and the rest.
/// The variant names are the part numbers, not English words, hence the lint
/// exemption.
#[allow(non_camel_case_types)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Rev {
    R8168C,
    R8168CP,
    R8168D,
    R8168DP,
    R8168E,
    R8168E_VL,
    R8168F,
    R8168G,
    R8168EP,
    R8168GU,
    R8168H,
    R8168FP,
    R8411,
    R8411B,
    Other(u32),
}

impl Rev {
    /// Decode the XID field (already masked with TCR_XID by the caller).
    pub const fn from_xid(xid: u32) -> Rev {
        match xid {
            r::XID_8168C => Rev::R8168C,
            r::XID_8168CP => Rev::R8168CP,
            r::XID_8168D => Rev::R8168D,
            r::XID_8168DP => Rev::R8168DP,
            r::XID_8168E => Rev::R8168E,
            r::XID_8168E_VL => Rev::R8168E_VL,
            r::XID_8168F => Rev::R8168F,
            r::XID_8168G => Rev::R8168G,
            r::XID_8168EP => Rev::R8168EP,
            r::XID_8168GU => Rev::R8168GU,
            r::XID_8168H => Rev::R8168H,
            r::XID_8168FP => Rev::R8168FP,
            r::XID_8411 => Rev::R8411,
            r::XID_8411B => Rev::R8411B,
            other => Rev::Other(other),
        }
    }

    /// The revision's name, for boot messages.
    pub const fn name(self) -> &'static str {
        match self {
            Rev::R8168C => "8168C",
            Rev::R8168CP => "8168CP",
            Rev::R8168D => "8168D",
            Rev::R8168DP => "8168DP",
            Rev::R8168E => "8168E",
            Rev::R8168E_VL => "8168E-VL",
            Rev::R8168F => "8168F",
            Rev::R8168G => "8168G",
            Rev::R8168EP => "8168EP",
            Rev::R8168GU => "8168GU",
            Rev::R8168H => "8168H",
            Rev::R8168FP => "8168FP",
            Rev::R8411 => "8411",
            Rev::R8411B => "8411B",
            Rev::Other(_) => "unknown",
        }
    }

    /// 8168B/C/CP/E/F build the C+ receive enable into the MACSTAT bit (0x0080);
    /// the later 8168G/H use the plain RX enable bit. OpenBSD re_attach, per
    /// revision: RL_FLAG_MACSTAT is set for C/CP/D/DP/E/E_VL/F and the 8411 group.
    pub const fn cplus_rx_bit(self) -> u16 {
        match self {
            Rev::R8168C
            | Rev::R8168CP
            | Rev::R8168D
            | Rev::R8168DP
            | Rev::R8168E
            | Rev::R8168E_VL
            | Rev::R8168F
            | Rev::R8411 => r::CPLUS_MACSTAT_DIS,
            _ => r::CPLUS_RX,
        }
    }

    /// The 8168G and everything after it keeps the receiver shut behind a gate
    /// that a driver has to open (OpenBSD RL_FLAG_RXDV_GATED).
    pub const fn rx_gated(self) -> bool {
        matches!(self, Rev::R8168G | Rev::R8168EP | Rev::R8168GU | Rev::R8168H | Rev::R8168FP | Rev::R8411B)
    }

    /// 8168E puts its jumbo enable in CFG4 bit 0 instead of bit 1 (OpenBSD
    /// re_set_jumbo). The other revisions use the common bit; the value is only
    /// written when jumbo is actually wanted.
    pub const fn jumbo_bit1(self) -> u8 {
        match self {
            Rev::R8168E | Rev::R8168E_VL => r::CFG4_JUMBO1_8168E,
            _ => r::CFG4_JUMBO1,
        }
    }

    /// 8168E_VL and 8168F set the early-offload RX FIFO threshold (011 = 128 B)
    /// instead of no threshold (OpenBSD re_init: RL_RXCFG_EARLYOFF).
    pub const fn rcr_fifothresh(self) -> u32 {
        match self {
            Rev::R8168E_VL | Rev::R8168F => 3 << 13,
            _ => r::RCR_RXFTH_NONE,
        }
    }
}

/// Result of a resumable wait step.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// Not finished; call again on the next wake.
    Wait,
    /// Finished; carries the 16-bit result (a PHYAR read value, or 0).
    Done(u16),
    /// The bounded wait expired; the operation was not completed.
    TimedOut,
}

/// The software-reset state machine (datasheet: RST self-clears; OpenBSD bounds
/// the wait at 10 ms). Time is supplied by the caller in microseconds.
pub struct Reset {
    started: u64,
    /// True once the RST write has gone out.
    armed: bool,
}

impl Default for Reset {
    fn default() -> Self {
        Self::new()
    }
}

impl Reset {
    pub const fn new() -> Self {
        Self { started: 0, armed: false }
    }

    pub const fn idle(&self) -> bool {
        !self.armed
    }

    /// Write RST (bit 4 of the Command register, with the engines off) and start
    /// the bounded wait. Returns the step state; after this call `idle` is false.
    pub fn start(&mut self, regs: &mut dyn Regs, now: u64) -> Step {
        regs.write8(r::CMD, r::CMD_RST);
        self.started = now;
        self.armed = true;
        self.step(regs, now)
    }

    /// Poll: the RST bit has cleared. Bounded at 10 ms (OpenBSD re_reset).
    pub fn step(&mut self, regs: &mut dyn Regs, now: u64) -> Step {
        if !self.armed {
            return Step::Done(0);
        }
        if regs.read8(r::CMD) & r::CMD_RST == 0 {
            self.armed = false;
            return Step::Done(0);
        }
        if now.saturating_sub(self.started) > RST_TIMEOUT_US {
            self.armed = false;
            return Step::TimedOut;
        }
        Step::Wait
    }
}

/// One bounded PHYAR access (read or write of a 16-bit PHY register). The MAC
/// bridges the internal PHY through PHYAR: a read is started by writing the
/// register address with the flag clear and completes when the flag is set; a
/// write is started with the flag set and completes when it clears (8169 1.21
/// section 6.13). OpenBSD bounds each access at 100 x 25 us = 2.5 ms.
pub struct PhyOp {
    /// Some(value) for a write; a read keeps the flag-clear protocol.
    write: Option<u16>,
    /// When the bounded wait began; None until the first step.
    started: Option<u64>,
}

impl PhyOp {
    /// Begin a read of PHY register `reg`. The caller stores the returned value
    /// in its driver state and resumes with `step`.
    pub fn read(regs: &mut dyn Regs, reg: u8) -> Self {
        regs.write32(r::PHYAR, u32::from(reg) << 16);
        Self { write: None, started: None }
    }

    /// Begin a write of `value` to PHY register `reg`.
    pub fn write(regs: &mut dyn Regs, reg: u8, value: u16) -> Self {
        regs.write32(r::PHYAR, u32::from(reg) << 16 | u32::from(value) | r::PHYAR_BUSY);
        Self { write: Some(value), started: None }
    }

    /// Poll the flag. For a read, Done carries the 16-bit data; for a write it
    /// carries 0 (the register echoes the written value, which is noise).
    pub fn step(&mut self, regs: &mut dyn Regs, now: u64) -> Step {
        let started = self.started.get_or_insert(now);
        let flag = regs.read32(r::PHYAR) & r::PHYAR_BUSY != 0;
        let done = match self.write {
            Some(_) => !flag,
            None => flag,
        };
        if done {
            return match self.write {
                Some(_) => Step::Done(0),
                None => Step::Done(regs.read32(r::PHYAR) as u16),
            };
        }
        if now.saturating_sub(*started) > PHY_TIMEOUT_US {
            return Step::TimedOut;
        }
        Step::Wait
    }
}

/// A single BAR0 write in the init list. `width` is the access width in bytes
/// (1, 2 or 4). With `rmw` set, `value` is ORed into the current register
/// contents instead of replacing them.
pub struct Write {
    pub off: u16,
    pub width: u8,
    pub value: u32,
    pub rmw: bool,
    /// What the write is for, for the boot log and the tests.
    pub why: &'static str,
}

/// The init write list: a fixed array so no allocation is needed on the kernel
/// path. The last `len` entries are live; the rest are zeroed sentinels.
pub struct InitList {
    pub writes: [Write; INIT_SLOTS],
    pub len: usize,
}

const INIT_SLOTS: usize = 24;

/// What a multicast filter that lets everything through looks like.
const MAR_ALL: u32 = 0xFFFF_FFFF;

const NONE: Write = Write { off: 0, width: 0, value: 0, rmw: false, why: "" };

/// Build the init write list for one revision and one MAC address. The ring
/// start addresses are the physical addresses of the descriptor rings (both
/// 256-byte aligned, 64-bit).
///
/// The order follows OpenBSD re_init: the C+ mode key is set before any other
/// C+ write; the station address can only be written while the 9346 register
/// is in its config-write mode; the ring addresses load high-dword-first; the engines are
/// switched on after the Tx/Rx configuration; the driver-load flag goes in
/// last, read-modify-write so the LED bits survive.
pub fn init_list(rev: Rev, mac: [u8; 6], tnpds: u64, rdsar: u64) -> InitList {
    let cplus: u32 = u32::from(r::CPLUS_TX | r::CPLUS_MRW | r::CPLUS_RXCSUM | rev.cplus_rx_bit());
    let tcr = r::TCR_IFG_STD | r::TCR_MXDMA_2048;
    let rcr = rev.rcr_fifothresh() | r::RCR_MXDMA_UNLIM | r::RCR_ACCEPT_STD;
    let mac_lo =
        u32::from(mac[0]) | u32::from(mac[1]) << 8 | u32::from(mac[2]) << 16 | u32::from(mac[3]) << 24;
    let mac_hi = u32::from(mac[4]) | u32::from(mac[5]) << 8;
    let mut w = [NONE; INIT_SLOTS];
    let mut n = 0;
    w[n] = Write { off: r::CPLUS, width: 2, value: cplus, rmw: false, why: "C+ mode key" };
    n += 1;
    w[n] = Write { off: r::EECMD, width: 1, value: u32::from(r::EEM_WRITECFG), rmw: false, why: "9346 unlock" };
    n += 1;
    // The station address: two dword-only writes (8168B Table 1).
    w[n] = Write { off: r::IDR0, width: 4, value: mac_lo, rmw: false, why: "MAC lo" };
    n += 1;
    w[n] = Write { off: r::IDR4, width: 4, value: mac_hi, rmw: false, why: "MAC hi" };
    n += 1;
    w[n] = Write { off: r::EECMD, width: 1, value: u32::from(r::EEM_OFF), rmw: false, why: "9346 lock" };
    n += 1;
    // Descriptor ring start addresses, high dword first (OpenBSD re_init order).
    w[n] = Write { off: r::RDSAR_HI, width: 4, value: (rdsar >> 32) as u32, rmw: false, why: "RX ring hi" };
    n += 1;
    w[n] = Write { off: r::RDSAR, width: 4, value: (rdsar & 0xFFFF_FFFF) as u32, rmw: false, why: "RX ring lo" };
    n += 1;
    w[n] = Write { off: r::TNPDS + 4, width: 4, value: (tnpds >> 32) as u32, rmw: false, why: "TX ring hi" };
    n += 1;
    w[n] = Write { off: r::TNPDS, width: 4, value: (tnpds & 0xFFFF_FFFF) as u32, rmw: false, why: "TX ring lo" };
    n += 1;
    // Engines: standard inter-frame gap and 2048-byte Tx bursts, max packet
    // sizes, then the receive filter; the engines start after (OpenBSD order).
    w[n] = Write { off: r::TCR, width: 4, value: tcr, rmw: false, why: "Tx config" };
    n += 1;
    w[n] = Write { off: r::MTPS, width: 1, value: u32::from(r::MTPS_1522), rmw: false, why: "max Tx 1536" };
    n += 1;
    w[n] = Write { off: r::RCR, width: 4, value: rcr, rmw: false, why: "Rx filter" };
    n += 1;
    w[n] = Write { off: r::MAR0, width: 4, value: MAR_ALL, rmw: false, why: "all multicast lo" };
    n += 1;
    w[n] = Write { off: r::MAR4, width: 4, value: MAR_ALL, rmw: false, why: "all multicast hi" };
    n += 1;
    w[n] = Write { off: r::CMD, width: 1, value: u32::from(r::CMD_RUN), rmw: false, why: "engines on" };
    n += 1;
    w[n] = Write { off: r::RMS, width: 2, value: 2048, rmw: false, why: "max Rx 2048" };
    n += 1;
    // Interrupts: mask the data and link events, clear the stale status, and
    // leave the mitigation timer off (the irq module arms it).
    w[n] = Write { off: r::TIMER_INT, width: 4, value: 0, rmw: false, why: "timer off" };
    n += 1;
    w[n] = Write { off: r::IMR, width: 2, value: DEFAULT_IMR as u32, rmw: false, why: "interrupt mask" };
    n += 1;
    w[n] = Write { off: r::ISR, width: 2, value: 0xFFFF, rmw: false, why: "clear stale ISR" };
    n += 1;
    // Driver-load flag last, read-modify-write (OpenBSD re_init).
    w[n] = Write { off: r::CFG1, width: 1, value: u32::from(r::CFG1_DRVLOAD), rmw: true, why: "driver load" };
    n += 1;
    InitList { writes: w, len: n }
}

/// The default interrupt mask: data events, link change and the overflow
/// errors. The timer (mitigation) and software-interrupt bits stay clear.
pub const DEFAULT_IMR: u16 = r::INT_RX_OK | r::INT_RX_ERR | r::INT_TX_OK | r::INT_TX_ERR
    | r::INT_LINK | r::INT_FIFO_OF;

/// Bound on the software reset wait, in microseconds (OpenBSD: 1000 x 10 us).
pub const RST_TIMEOUT_US: u64 = 10_000;
/// Bound on one PHYAR access, in microseconds (OpenBSD: 100 x 25 us).
pub const PHY_TIMEOUT_US: u64 = 2_500;
