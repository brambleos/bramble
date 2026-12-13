use super::{BLOCK, BUSY_US, CMD_US, DATA_US, Fault, Host, INIT_HZ, MAX_BLOCKS, R1_ERRORS, Resp, pause, service, wait};
use crate::mmio::Mmio;
#[cfg(not(feature = "wyse"))]
use crate::irq;
use crate::{cache, cpu, dma, println, timer};

#[cfg(feature = "pi4")]
const BASE: usize = crate::board::PERIPHERAL_BASE + 0x34_0000;
#[cfg(feature = "pi5")]
const BASE: usize = 0x10_00FF_F000;
#[cfg(feature = "pi5")]
const CFG: usize = BASE + 0x400;
#[cfg(feature = "pi5")]
const CFG_PIN_SEL: usize = 0x44;
#[cfg(feature = "pi4")]
const CLOCK_EMMC2: u32 = 12;
#[cfg(feature = "pi5")]
const BASE_HZ: u32 = 200_000_000;
#[cfg(feature = "pi4")]
const FALLBACK_HZ: u32 = 200_000_000;
#[cfg(feature = "pi4")]
const DMA_LIMIT: usize = 0x4000_0000;
#[cfg(any(feature = "pi5", feature = "virt", feature = "wyse"))]
const DMA_LIMIT: usize = 0x1_0000_0000;
// The Wyse 5070's eMMC sits behind PCI at 8086:31cc. `wyse_base` keeps the
// BAR0 window the front end enabled; the interrupt is the module's to wire,
// because the probe that decides whether a line is real needs the card's RCA,
// which only exists once the card is up.
#[cfg(feature = "wyse")]
static WYSE_BASE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
#[cfg(feature = "virt")]
const VIRT_BAR: usize = crate::board::PCIE_MMIO as usize + 0x0100_0000;
#[cfg(feature = "virt")]
const VIRT_HZ: u32 = 50_000_000;
#[cfg(feature = "virt")]
static VIRT_BASE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

#[cfg(all(not(feature = "virt"), not(feature = "wyse")))]
fn base() -> usize {
    BASE
}

#[cfg(feature = "virt")]
fn base() -> usize {
    VIRT_BASE.load(core::sync::atomic::Ordering::Relaxed)
}

#[cfg(feature = "wyse")]
fn base() -> usize {
    WYSE_BASE.load(core::sync::atomic::Ordering::Relaxed)
}

const BLKSIZECNT: usize = 0x04;
const ARG1: usize = 0x08;
const CMDTM: usize = 0x0C;
const RESP0: usize = 0x10;
const RESP3: usize = 0x1C;
const DATA: usize = 0x20;
const STATUS: usize = 0x24;
const CONTROL0: usize = 0x28;
const CONTROL1: usize = 0x2C;
const INTERRUPT: usize = 0x30;
const IRPT_MASK: usize = 0x34;
const IRPT_EN: usize = 0x38;
const CONTROL2: usize = 0x3C;
const CAPS: usize = 0x40;
const ADMA_ADDR: usize = 0x58;
const ADMA_ADDR_HI: usize = 0x5C;
const VERSION: usize = 0xFC;

const CAP_ADMA2: u32 = 1 << 19;
// 8-bit Support for Embedded Device and 64-bit System Address Support for V3
// (HC 4.20 §2.2.26). The 8-bit half serves the embedded buses only.
#[cfg(any(feature = "wyse", feature = "virt"))]
const CAP_8BIT: u32 = 1 << 18;
const CAP_64BIT: u32 = 1 << 28;
const DMA_SELECT: u32 = 3 << 3;
const DMA_ADMA2_32: u32 = 2 << 3;
// DMA Select 11b: ADMA2 with the 64-bit system address, 96-bit descriptors
// (HC 4.20 §2.2.11, §1.13.2).
const DMA_ADMA2_64: u32 = 3 << 3;
const HOST_V4: u32 = 3 << 28;
// Extended Data Transfer Width in Host Control 1: the 8-bit bus for an
// embedded device (HC 4.20 §2.2.11).
#[cfg(any(feature = "wyse", feature = "virt"))]
const EXT_WIDTH8: u32 = 1 << 6;

const DESC_VALID: u32 = 1 << 0;
const DESC_END: u32 = 1 << 1;
const DESC_TRAN: u32 = 2 << 4;
const DESC_SIZE: usize = 8;
const DESC_SIZE64: usize = 16;
const DESCS: usize = 64;
const PAGE: usize = 4096;
const BOUNCE: usize = MAX_BLOCKS * BLOCK;
const STRIKES: u32 = 3;

const CMD_INHIBIT: u32 = 1 << 0;
const DAT_INHIBIT: u32 = 1 << 1;
const CAN_WRITE: u32 = 1 << 10;
const CAN_READ: u32 = 1 << 11;

const DWIDTH4: u32 = 1 << 1;
const HIGH_SPEED: u32 = 1 << 2;
const CARD_DETECT: u32 = 3 << 6;
const POWER_ON: u32 = 1 << 8;
const POWER_33V: u32 = 0x0F00;

const CLK_INTLEN: u32 = 1 << 0;
const CLK_STABLE: u32 = 1 << 1;
const CLK_EN: u32 = 1 << 2;
const DATA_TIMEOUT: u32 = 0xE << 16;
const SRST: u32 = 7 << 24;
const SRST_CMD: u32 = 1 << 25;
const SRST_DATA: u32 = 1 << 26;

const UHS_MODE: u32 = 7 << 16;
const UHS_SDR25: u32 = 1 << 16;
const SIGNAL_18V: u32 = 1 << 19;
const TUNING: u32 = 3 << 22;
const PRESET: u32 = 1 << 31;

const CMD_DONE: u32 = 1 << 0;
const DATA_DONE: u32 = 1 << 1;
const ERRORS: u32 = 0xFFFF_8000;
const STATUS_ENABLE: u32 = 0x03FF_0033;
const SIGNAL_DONE: u32 = 0x03FF_0002;
const SIGNAL_CMD: u32 = 1 << 0;

const RESP_136: u32 = 1 << 16;
const RESP_48: u32 = 2 << 16;
const RESP_48_BUSY: u32 = 3 << 16;
const CRC_CHECK: u32 = 1 << 19;
const INDEX_CHECK: u32 = 1 << 20;
const DATA_PRESENT: u32 = 1 << 21;
const ABORT: u32 = 3 << 22;
const TM_DMA: u32 = 1 << 0;
const TM_BLKCNT: u32 = 1 << 1;
const TM_AUTO_CMD12: u32 = 1 << 2;
const TM_READ: u32 = 1 << 4;
const TM_MULTI: u32 = 1 << 5;

const POWER_UP_US: u64 = 10_000;
const RESET_US: u64 = 100_000;

pub struct Sdhci {
    regs: Mmio,
    base_hz: u32,
    v3: bool,
    v18: bool,
    dma: Option<Dma>,
    inflight: Option<Inflight>,
}

#[derive(Clone, Copy)]
struct Inflight {
    at: usize,
    len: usize,
    deadline: u64,
    write: bool,
}

struct Dma {
    table: usize,
    /// 96-bit descriptors with a 64-bit system address, when the controller
    /// has 64-bit System Address Support for V3 (HC 4.20 §2.2.26).
    wide: bool,
    bounce: Option<usize>,
    line: usize,
    pio: bool,
    suspect: Option<Fault>,
    strikes: u32,
    irq: bool,
    unproven: bool,
    used: bool,
}

/// The page-aligned runs of one buffer, as (address, length, last): the shape
/// an ADMA2 descriptor list takes (HC 4.20 §1.13.3).
pub struct Runs {
    at: usize,
    end: usize,
}

impl Runs {
    pub fn new(at: usize, end: usize) -> Runs {
        Runs { at, end }
    }
}

impl Iterator for Runs {
    type Item = (usize, usize, bool);

    fn next(&mut self) -> Option<(usize, usize, bool)> {
        if self.at >= self.end {
            return None;
        }
        let next = (self.at / PAGE + 1).saturating_mul(PAGE).min(self.end);
        let last = next == self.end;
        let run = (self.at, next - self.at, last);
        self.at = next;
        Some(run)
    }
}

/// The attribute word of one ADMA2 descriptor: the 16-bit length above the
/// action bits (HC 4.20 §1.13.2, figure "General Descriptor Table Format").
pub fn desc_attr(len: usize, last: bool) -> u32 {
    (len as u32) << 16 | DESC_TRAN | DESC_VALID | if last { DESC_END } else { 0 }
}

/// One 96-bit ADMA2 descriptor line for 64-bit addressing mode (HC 4.20
/// §1.13.2, §1.13.3.1): the attribute word with its length first, the
/// 64-bit address next, and four reserved bytes last - the same order the
/// 64-byte line of 32-bit mode uses, widened.
pub fn desc64_bytes(at: u64, len: usize, last: bool) -> [u8; 16] {
    let mut line = [0u8; 16];
    line[0..4].copy_from_slice(&desc_attr(len, last).to_le_bytes());
    line[4..12].copy_from_slice(&at.to_le_bytes());
    line
}

#[derive(Clone, Copy)]
struct Path {
    at: usize,
    bounced: bool,
}

pub fn quiet() -> bool {
    let at = base();
    if at == 0 {
        return true;
    }
    let regs = unsafe { Mmio::new(at) };
    let ours = regs.read(IRPT_EN) != 0;
    regs.write(IRPT_EN, 0);
    ours
}

fn fault(i: u32) -> Fault {
    if i & 1 << 16 != 0 {
        Fault::Silent
    } else if i & (7 << 17 | 3 << 21) != 0 {
        Fault::Crc
    } else if i & 1 << 20 != 0 {
        Fault::Timeout
    } else {
        Fault::Host(i >> 16)
    }
}

#[cfg(feature = "pi4")]
fn board_clock(caps_hz: u32) -> u32 {
    crate::mailbox::clock_rate(CLOCK_EMMC2).unwrap_or(if caps_hz > 0 { caps_hz } else { FALLBACK_HZ })
}

#[cfg(feature = "pi5")]
fn board_clock(_caps_hz: u32) -> u32 {
    BASE_HZ
}

#[cfg(feature = "virt")]
fn board_clock(caps_hz: u32) -> u32 {
    if caps_hz > 0 { caps_hz } else { VIRT_HZ }
}

/// The clock feeding the controller: Base Clock Unit Frequency, Capabilities
/// bits 15:8 in MHz (HC 4.20 §2.2.26). The Wyse block has no firmware to ask.
#[cfg(feature = "wyse")]
fn board_clock(caps_hz: u32) -> u32 {
    caps_hz
}

#[cfg(feature = "wyse")]
fn reachable() -> bool {
    WYSE_BASE.load(core::sync::atomic::Ordering::Relaxed) != 0
}

/// The PCI state the controller keeps: the BAR0 window the front end enabled.
/// Everything interrupt-shaped lives in the module, because a line that is
/// only half wired is worse than none, and proving it takes the card.
#[cfg(feature = "wyse")]
pub fn wyse_base(at: usize) {
    WYSE_BASE.store(at, core::sync::atomic::Ordering::Relaxed);
}

#[cfg(feature = "virt")]
fn reachable() -> bool {
    #[allow(unused_imports)]
    use crate::dma::{read32, write32};
    let ecam = crate::board::ECAM_BASE;
    for device in 0..32 {
        let conf = ecam + (device << 15);
        if read32(conf) & 0xFFFF == 0xFFFF || read32(conf + 0x08) >> 16 != 0x0805 {
            continue;
        }
        write32(conf + 0x10, VIRT_BAR as u32);
        write32(conf + 0x04, read32(conf + 0x04) | 0x6);
        VIRT_BASE.store(VIRT_BAR, core::sync::atomic::Ordering::Relaxed);
        return true;
    }
    false
}

#[cfg(feature = "pi4")]
fn reachable() -> bool {
    !crate::exception::probe_faults((BASE + VERSION) as u64, false)
}

#[cfg(feature = "pi5")]
fn reachable() -> bool {
    if crate::exception::probe_faults((BASE + VERSION) as u64, false)
        || crate::exception::probe_faults((CFG + CFG_PIN_SEL) as u64, false)
    {
        return false;
    }
    let cfg = unsafe { Mmio::new(CFG) };
    let sel = cfg.read(CFG_PIN_SEL);
    if sel & 3 != 2 {
        cfg.write(CFG_PIN_SEL, (sel & !3) | 2);
    }
    true
}

impl Sdhci {
    pub fn open() -> Result<Self, Fault> {
        if !reachable() {
            return Err(Fault::Absent);
        }
        let regs = unsafe { Mmio::new(base()) };
        let v3 = (regs.read(VERSION) >> 16) & 0xFF >= 2;
        let caps = regs.read(CAPS);
        let caps_hz = ((caps >> 8) & if v3 { 0xFF } else { 0x3F }) * 1_000_000;
        if cfg!(feature = "wyse") && caps_hz == 0 {
            return Err(Fault::Absent);
        }
        let v18 = regs.read(CONTROL2) & SIGNAL_18V != 0;
        let wide = v3 && caps & CAP_64BIT != 0;
        let dma = if v3 && caps & CAP_ADMA2 != 0 && !super::dma_refused() { Dma::new(wide) } else { None };
        Ok(Sdhci { regs, base_hz: board_clock(caps_hz), v3, v18, dma, inflight: None })
    }

    fn path(&mut self, addr: usize, len: usize, read: bool) -> Option<Path> {
        let d = self.dma.as_mut()?;
        if d.pio || len == 0 || !len.is_multiple_of(BLOCK) || len > BOUNCE {
            return None;
        }
        // 96-bit descriptors carry a 64-bit address, so the 4 GiB wall only
        // stands for 32-bit ones.
        let limit = if d.wide { usize::MAX } else { DMA_LIMIT };
        let aligned = if read { addr.is_multiple_of(d.line) && len.is_multiple_of(d.line) } else { addr.is_multiple_of(4) };
        if aligned && addr.checked_add(len).is_some_and(|end| end <= limit) {
            return Some(Path { at: addr, bounced: false });
        }
        d.bounce.map(|at| Path { at, bounced: true })
    }

    fn describe(&self, at: usize, len: usize) -> bool {
        let Some(d) = self.dma.as_ref() else { return false };
        let size = if d.wide { DESC_SIZE64 } else { DESC_SIZE };
        let mut desc = d.table;
        for (run, run_len, last) in Runs::new(at, at + len).take(DESCS) {
            if d.wide {
                let line = desc64_bytes(run as u64, run_len, last);
                for (i, chunk) in line.chunks(4).enumerate() {
                    dma::write32(desc + i * 4, u32::from_le_bytes(chunk.try_into().unwrap()));
                }
            } else {
                dma::write32(desc + 4, run as u32);
                dma::write32(desc, desc_attr(run_len, last));
            }
            if last {
                dma::publish();
                if d.wide {
                    // The upper half first: the table address is only read when
                    // the command starts, and a half-updated pair cannot be
                    // seen between these two writes.
                    self.w(ADMA_ADDR_HI, (d.table >> 32) as u32);
                    self.w(ADMA_ADDR, d.table as u32);
                } else {
                    self.w(ADMA_ADDR, d.table as u32);
                    self.w(ADMA_ADDR_HI, 0);
                }
                let c0 = self.r(CONTROL0);
                let want = if d.wide { DMA_ADMA2_64 } else { DMA_ADMA2_32 };
                if c0 & DMA_SELECT != want {
                    self.w(CONTROL0, (c0 & !DMA_SELECT) | want);
                }
                return true;
            }
            desc += size;
        }
        false
    }

    fn outcome(&self, blocks: usize) -> Option<Result<(), Fault>> {
        let i = self.r(INTERRUPT);
        if i & ERRORS != 0 {
            self.lines();
            return Some(Err(fault(i)));
        }
        if i & DATA_DONE == 0 {
            return None;
        }
        self.w(INTERRUPT, DATA_DONE | CMD_DONE | 1 << 3);
        let stop = self.r(RESP3);
        if blocks > 1 && stop & R1_ERRORS != 0 {
            return Some(Err(Fault::Card(stop & R1_ERRORS)));
        }
        Some(Ok(()))
    }

    fn settle(&self, blocks: usize, us: u64) -> Result<(), Fault> {
        self.settle_by(blocks, timer::deadline_us(us))
    }

    fn settle_by(&self, blocks: usize, deadline: u64) -> Result<(), Fault> {
        // The Wyse MSI lands on the core that issued the transfer, so any
        // core may park; the GIC line exists for one core only.
        #[cfg(not(feature = "wyse"))]
        let parked = crate::smp::core_id() == 0 && !super::line_lost();
        #[cfg(feature = "wyse")]
        let parked = true;
        let irq = self.dma.as_ref().is_some_and(|d| d.irq) && parked;
        loop {
            if let Some(r) = self.outcome(blocks) {
                return r;
            }
            let now = timer::now();
            if now > deadline {
                self.lines();
                return Err(Fault::Timeout);
            }
            service(now);
            if irq {
                self.nap(deadline.min(super::next_service()));
            } else {
                core::hint::spin_loop();
            }
        }
    }

    fn nap(&self, until: u64) {
        let daif = cpu::irq_save();
        self.w(IRPT_EN, SIGNAL_DONE);
        if self.r(INTERRUPT) & (DATA_DONE | ERRORS) == 0 {
            super::sleep_until(until);
        }
        self.w(IRPT_EN, 0);
        cpu::irq_restore(daif);
    }

    fn read_dma(&mut self, idx: u8, arg: u32, buf: &mut [u8], path: Path) -> Result<u32, Fault> {
        let (blocks, at, len) = (buf.len() / BLOCK, path.at, buf.len());
        cache::clean_invalidate(at, len);
        if !self.describe(at, len) {
            return Err(Fault::Odd("the DMA descriptor table is too small"));
        }
        let r1 = self.start_data(idx, arg, BLOCK, blocks, TM_READ | TM_DMA)?;
        self.settle(blocks, DATA_US)?;
        cache::invalidate(at, len);
        if path.bounced {
            buf.copy_from_slice(unsafe { core::slice::from_raw_parts(at as *const u8, len) });
        }
        Ok(r1)
    }

    fn write_dma(&mut self, idx: u8, arg: u32, buf: &[u8], path: Path) -> Result<u32, Fault> {
        let (blocks, at, len) = (buf.len() / BLOCK, path.at, buf.len());
        if path.bounced {
            unsafe { core::slice::from_raw_parts_mut(at as *mut u8, len) }.copy_from_slice(buf);
        }
        cache::clean(at, len);
        if !self.describe(at, len) {
            return Err(Fault::Odd("the DMA descriptor table is too small"));
        }
        let r1 = self.start_data(idx, arg, BLOCK, blocks, TM_DMA)?;
        self.settle(blocks, BUSY_US)?;
        Ok(r1)
    }

    fn landed(&mut self, fl: Inflight, r: Result<(), Fault>) -> Result<(), Fault> {
        self.w(IRPT_EN, 0);
        self.inflight = None;
        match r {
            Ok(()) if !fl.write => cache::invalidate(fl.at, fl.len),
            Ok(()) => {}
            Err(f) => {
                if let Some(d) = self.dma.as_mut() {
                    d.pio = true;
                    d.suspect = Some(f);
                }
            }
        }
        r
    }

    fn by_dma<T>(&mut self, op: impl FnOnce(&mut Self) -> Result<T, Fault>) -> Result<T, Fault> {
        let r = op(self);
        if let (Err(f), Some(d)) = (&r, self.dma.as_mut()) {
            d.pio = true;
            d.suspect = Some(*f);
        }
        if let Some(d) = self.dma.as_mut() {
            d.used = r.is_ok();
        }
        r
    }

    fn by_pio(&mut self, ok: bool) {
        let Some(d) = self.dma.as_mut() else { return };
        d.used = false;
        if !ok || !d.pio {
            return;
        }
        d.pio = false;
        if let Some(f) = d.suspect.take() {
            d.strikes += 1;
            if d.strikes >= STRIKES {
                let n = d.strikes;
                self.dma_off(&alloc::format!("DMA failed {n} times, last {f}"));
            }
        }
    }

    fn irq_test(&mut self, rca: u32) -> bool {
        let fired = super::irqs();
        self.w(INTERRUPT, u32::MAX);
        self.w(IRPT_EN, SIGNAL_CMD);
        let sent = self.issue(13, rca);
        let end = timer::deadline_us(10_000);
        while super::irqs() == fired && timer::now() < end {
            core::hint::spin_loop();
        }
        self.w(IRPT_EN, 0);
        let _ = sent.and_then(|_| self.event(CMD_DONE, CMD_US));
        self.w(INTERRUPT, u32::MAX);
        super::irqs() != fired
    }

    fn issue(&self, idx: u8, arg: u32) -> Result<(), Fault> {
        self.idle(CMD_INHIBIT)?;
        self.w(ARG1, arg);
        self.w(CMDTM, (idx as u32) << 24 | RESP_48 | CRC_CHECK | INDEX_CHECK);
        wait(CMD_US, || self.r(INTERRUPT) & (CMD_DONE | ERRORS) != 0)
    }

    fn begin(&mut self, idx: u8, arg: u32, at: usize, len: usize, write: bool) -> Result<bool, Fault> {
        if self.inflight.is_some() {
            return Ok(false);
        }
        let Some(path) = self.path(at, len, !write).filter(|p| !p.bounced) else { return Ok(false) };
        if write {
            cache::clean(path.at, len);
        } else {
            cache::clean_invalidate(path.at, len);
        }
        if !self.describe(path.at, len) {
            return Ok(false);
        }
        if let Err(f) = self.start_data(idx, arg, BLOCK, len / BLOCK, if write { TM_DMA } else { TM_READ | TM_DMA }) {
            if let Some(d) = self.dma.as_mut() {
                d.pio = true;
                d.suspect = Some(f);
            }
            return Err(f);
        }
        self.inflight = Some(Inflight { at, len, deadline: timer::deadline_us(if write { BUSY_US } else { DATA_US }), write });
        if self.dma.as_ref().is_some_and(|d| d.irq) {
            // A level line was masked by its own interrupt, and the status it
            // set was cleared before this transfer started, so the unmask only
            // ever lets a new assert through.
            #[cfg(feature = "wyse")]
            if let Some(gsi) = super::wyse_intx_gsi() {
                super::intx_mask(gsi, false);
            }
            self.w(IRPT_EN, SIGNAL_DONE);
        }
        Ok(true)
    }

    #[cfg(not(feature = "wyse"))]
    fn try_line(&mut self, id: u32, rca: u32) -> bool {
        super::new_line();
        irq::set_sd_line(id);
        irq::enable(irq::Source::Sd);
        if self.irq_test(rca) && !super::line_lost() {
            if let Some(d) = self.dma.as_mut() {
                d.irq = true;
            }
            return true;
        }
        irq::disable(irq::Source::Sd);
        irq::set_sd_line(u32::MAX);
        false
    }

    #[cfg(not(feature = "wyse"))]
    fn find_line(&mut self, rca: u32) -> Option<u32> {
        let mut before = [0u32; irq::LINES / 32];
        let mut during = [0u32; irq::LINES / 32];
        let mut after = [0u32; irq::LINES / 32];
        let daif = cpu::irq_save();
        self.w(IRPT_EN, 0);
        self.w(INTERRUPT, u32::MAX);
        irq::pending(&mut before);
        self.w(IRPT_EN, SIGNAL_CMD);
        let sent = self.issue(13, rca);
        irq::pending(&mut during);
        self.w(IRPT_EN, 0);
        self.w(INTERRUPT, u32::MAX);
        irq::pending(&mut after);
        cpu::irq_restore(daif);
        sent.ok()?;
        let mut found = None;
        for i in 0..before.len() {
            let mut bits = during[i] & !before[i] & !after[i];
            while bits != 0 {
                let id = (i * 32) as u32 + bits.trailing_zeros();
                if found.is_some() {
                    return None;
                }
                found = Some(id);
                bits &= bits - 1;
            }
        }
        found
    }

    fn r(&self, off: usize) -> u32 {
        self.regs.read(off)
    }

    fn w(&self, off: usize, v: u32) {
        self.regs.write(off, v);
    }

    /// The proof a routed legacy pin needs: a CMD13, and whether the line
    /// moved. The pin is armed for this one command only, so nothing else on
    /// the bus can light it for us.
    #[cfg(feature = "wyse")]
    pub fn probe_intx(&mut self, rca: u32) -> bool {
        self.irq_test(rca)
    }

    #[cfg(not(feature = "wyse"))]
    fn probe_line(&mut self, rca: u32) -> Option<(u32, &'static str)> {
        let tree = crate::dtb::irq_for_reg(base() as u64);
        if let Some(id) = tree {
            if self.try_line(id, rca) {
                return Some((id, "from the device tree"));
            }
            println!("mmc0: line {id} from the device tree did not fire; probing");
        }
        let id = self.find_line(rca).filter(|&id| Some(id) != tree)?;
        self.try_line(id, rca).then_some((id, "by probing"))
    }

    fn lines(&self) {
        for bit in [SRST_CMD, SRST_DATA] {
            self.w(CONTROL1, (self.r(CONTROL1) & !SRST) | bit);
            let _ = wait(RESET_US, || self.r(CONTROL1) & bit == 0);
        }
        self.w(INTERRUPT, u32::MAX);
    }

    fn event(&self, bit: u32, us: u64) -> Result<(), Fault> {
        let mut i = 0;
        let done = wait(us, || {
            i = self.r(INTERRUPT);
            i & (ERRORS | bit) != 0
        });
        if done.is_err() || i & ERRORS != 0 {
            self.lines();
            return Err(if done.is_err() { Fault::Timeout } else { fault(i) });
        }
        self.w(INTERRUPT, bit);
        Ok(())
    }

    fn buffer(&self, bit: u32) -> Result<(), Fault> {
        let deadline = timer::deadline_us(DATA_US);
        loop {
            if self.r(STATUS) & bit != 0 {
                return Ok(());
            }
            let i = self.r(INTERRUPT);
            if i & ERRORS != 0 {
                self.lines();
                return Err(fault(i));
            }
            let now = timer::now();
            if now > deadline {
                self.lines();
                return Err(Fault::Timeout);
            }
            service(now);
        }
    }

    fn idle(&self, inhibit: u32) -> Result<(), Fault> {
        if wait(CMD_US, || self.r(STATUS) & inhibit == 0).is_err() {
            self.lines();
            return Err(Fault::Timeout);
        }
        Ok(())
    }

    fn send(&self, idx: u8, arg: u32, resp: Resp, extra: u32) -> Result<(), Fault> {
        let abort = idx == 12;
        let busy = resp == Resp::R1b || extra & DATA_PRESENT != 0;
        self.idle(if busy && !abort { CMD_INHIBIT | DAT_INHIBIT } else { CMD_INHIBIT })?;
        let flags = match resp {
            Resp::None => 0,
            Resp::R1 => RESP_48 | CRC_CHECK | INDEX_CHECK,
            Resp::R1b => RESP_48_BUSY | CRC_CHECK | INDEX_CHECK,
            Resp::R2 => RESP_136 | CRC_CHECK,
            Resp::R3 => RESP_48,
        };
        self.w(INTERRUPT, u32::MAX);
        self.w(ARG1, arg);
        self.w(CMDTM, (idx as u32) << 24 | flags | extra | if abort { ABORT } else { 0 });
        self.event(CMD_DONE, CMD_US)
    }

    fn start_data(&self, idx: u8, arg: u32, size: usize, blocks: usize, mode: u32) -> Result<u32, Fault> {
        let multi = if blocks > 1 { TM_MULTI | TM_AUTO_CMD12 } else { 0 };
        self.idle(CMD_INHIBIT | DAT_INHIBIT)?;
        self.w(BLKSIZECNT, (blocks as u32) << 16 | size as u32);
        self.send(idx, arg, Resp::R1, DATA_PRESENT | TM_BLKCNT | mode | multi)?;
        let r1 = self.r(RESP0);
        if r1 & R1_ERRORS != 0 {
            self.lines();
            return Err(Fault::Card(r1 & R1_ERRORS));
        }
        Ok(r1)
    }

    fn read_pio(&mut self, idx: u8, arg: u32, size: usize, buf: &mut [u8]) -> Result<u32, Fault> {
        let blocks = buf.len() / size;
        let r1 = self.start_data(idx, arg, size, blocks, TM_READ)?;
        for block in buf.chunks_exact_mut(size) {
            self.buffer(CAN_READ)?;
            for w in block.as_chunks_mut::<4>().0 {
                *w = self.r(DATA).to_le_bytes();
            }
        }
        self.finish(blocks, DATA_US)?;
        Ok(r1)
    }

    fn write_pio(&mut self, idx: u8, arg: u32, buf: &[u8]) -> Result<u32, Fault> {
        let blocks = buf.len() / BLOCK;
        let r1 = self.start_data(idx, arg, BLOCK, blocks, 0)?;
        for block in buf.as_chunks::<BLOCK>().0 {
            self.buffer(CAN_WRITE)?;
            for w in block.as_chunks::<4>().0 {
                self.w(DATA, u32::from_le_bytes(*w));
            }
        }
        self.finish(blocks, BUSY_US)?;
        Ok(r1)
    }

    fn finish(&self, blocks: usize, us: u64) -> Result<(), Fault> {
        self.event(DATA_DONE, us)?;
        let stop = self.r(RESP3);
        if blocks > 1 && stop & R1_ERRORS != 0 {
            return Err(Fault::Card(stop & R1_ERRORS));
        }
        Ok(())
    }
}

impl Dma {
    fn new(wide: bool) -> Option<Self> {
        let table = dma::alloc(DESCS * if wide { DESC_SIZE64 } else { DESC_SIZE }, 64)?;
        let bounce = alloc::alloc::Layout::from_size_align(BOUNCE, PAGE).ok().and_then(|layout| {
            let p = unsafe { alloc::alloc::alloc(layout) } as usize;
            if p != 0 && p + BOUNCE > DMA_LIMIT {
                unsafe { alloc::alloc::dealloc(p as *mut u8, layout) };
                return None;
            }
            (p != 0).then_some(p)
        });
        let line = cache::dcache_line().max(64);
        Some(Dma { table, wide, bounce, line, pio: false, suspect: None, strikes: 0, irq: false, unproven: true, used: false })
    }
}

impl Host for Sdhci {
    fn reset(&mut self) -> Result<(), Fault> {
        self.w(CONTROL1, self.r(CONTROL1) & !(SRST | CLK_EN));
        self.lines();
        let powered = self.r(CONTROL0) & POWER_ON != 0;
        self.w(CONTROL0, (self.r(CONTROL0) & CARD_DETECT) | POWER_33V);
        self.w(IRPT_EN, 0);
        self.w(IRPT_MASK, STATUS_ENABLE);
        self.w(INTERRUPT, u32::MAX);
        if !powered {
            pause(POWER_UP_US);
        }
        self.clock(INIT_HZ, false)?;
        pause(2000);
        Ok(())
    }

    fn clock(&mut self, hz: u32, high: bool) -> Result<u32, Fault> {
        wait(CMD_US, || self.r(STATUS) & (CMD_INHIBIT | DAT_INHIBIT) == 0)?;
        self.w(CONTROL1, self.r(CONTROL1) & !(SRST | CLK_EN));
        timer::delay_us(10);
        let c0 = self.r(CONTROL0) & !HIGH_SPEED;
        self.w(CONTROL0, if high { c0 | HIGH_SPEED } else { c0 });
        let mut c2 = self.r(CONTROL2) & 0xFFFF_0000 & !(UHS_MODE | SIGNAL_18V | TUNING | PRESET | HOST_V4);
        if self.v18 {
            c2 |= SIGNAL_18V | if high { UHS_SDR25 } else { 0 };
        }
        self.w(CONTROL2, c2);
        let n = match (self.base_hz <= hz, self.v3) {
            (true, _) => 0,
            (false, true) => self.base_hz.div_ceil(2 * hz).min(0x3FF),
            (false, false) => self.base_hz.div_ceil(2 * hz).next_power_of_two().min(0x80),
        };
        let c1 = DATA_TIMEOUT | (n & 0xFF) << 8 | (n >> 8 & 3) << 6 | CLK_INTLEN;
        self.w(CONTROL1, c1);
        wait(RESET_US, || self.r(CONTROL1) & CLK_STABLE != 0)?;
        self.w(CONTROL1, c1 | CLK_EN);
        pause(100);
        Ok(if n == 0 { self.base_hz } else { self.base_hz / (2 * n) })
    }

    fn wide(&mut self, on: bool) {
        let c0 = self.r(CONTROL0) & !DWIDTH4;
        self.w(CONTROL0, if on { c0 | DWIDTH4 } else { c0 });
    }

    /// The 8-bit bus of an embedded device: Extended Data Transfer Width in
    /// Host Control 1, when 8-bit Support for Embedded Device says the
    /// controller has the width (HC 4.20 §2.2.11, §2.2.26). False when it
    /// does not, and the caller stays at four bits.
    #[cfg(any(feature = "wyse", feature = "virt"))]
    fn wide8(&mut self, on: bool) -> bool {
        if self.r(CAPS) & CAP_8BIT == 0 {
            return false;
        }
        let c0 = self.r(CONTROL0) & !EXT_WIDTH8;
        self.w(CONTROL0, if on { c0 | EXT_WIDTH8 } else { c0 });
        true
    }

    fn cmd(&mut self, idx: u8, arg: u32, resp: Resp) -> Result<[u32; 4], Fault> {
        self.send(idx, arg, resp, 0)?;
        let r = [self.r(RESP0), self.r(RESP0 + 4), self.r(RESP0 + 8), self.r(RESP0 + 12)];
        let out = match resp {
            Resp::None => [0; 4],
            Resp::R2 => [r[0] << 8, r[1] << 8 | r[0] >> 24, r[2] << 8 | r[1] >> 24, r[3] << 8 | r[2] >> 24],
            _ => [r[0], 0, 0, 0],
        };
        if resp == Resp::R1b && wait(BUSY_US, || self.r(STATUS) & DAT_INHIBIT == 0).is_err() {
            self.lines();
            return Err(Fault::Timeout);
        }
        Ok(out)
    }

    fn read(&mut self, idx: u8, arg: u32, size: usize, buf: &mut [u8]) -> Result<u32, Fault> {
        if size == BLOCK
            && let Some(path) = self.path(buf.as_ptr() as usize, buf.len(), true)
        {
            return self.by_dma(|h| h.read_dma(idx, arg, buf, path));
        }
        let r = self.read_pio(idx, arg, size, buf);
        if size == BLOCK {
            self.by_pio(r.is_ok());
        }
        r
    }

    fn write(&mut self, idx: u8, arg: u32, buf: &[u8]) -> Result<u32, Fault> {
        if let Some(path) = self.path(buf.as_ptr() as usize, buf.len(), false) {
            return self.by_dma(|h| h.write_dma(idx, arg, buf, path));
        }
        let r = self.write_pio(idx, arg, buf);
        self.by_pio(r.is_ok());
        r
    }

    fn can_queue(&self) -> bool {
        self.dma.is_some()
    }

    fn begin_read(&mut self, idx: u8, arg: u32, at: usize, len: usize) -> Result<bool, Fault> {
        self.begin(idx, arg, at, len, false)
    }

    fn begin_write(&mut self, idx: u8, arg: u32, at: usize, len: usize) -> Result<bool, Fault> {
        if self.dma.as_ref().is_none_or(|d| d.unproven) {
            return Ok(false);
        }
        self.begin(idx, arg, at, len, true)
    }

    fn check_read(&mut self) -> Option<Result<(), Fault>> {
        let Some(fl) = self.inflight else { return Some(Err(Fault::Odd("no transfer is running"))) };
        let r = match self.outcome(fl.len / BLOCK) {
            Some(r) => r,
            None if timer::now() > fl.deadline => {
                self.lines();
                Err(Fault::Timeout)
            }
            None => {
                if self.dma.as_ref().is_some_and(|d| d.irq) {
                    self.w(IRPT_EN, SIGNAL_DONE);
                }
                return None;
            }
        };
        Some(self.landed(fl, r))
    }

    fn finish_read(&mut self) -> Result<(), Fault> {
        let Some(fl) = self.inflight else { return Err(Fault::Odd("no transfer is running")) };
        self.w(IRPT_EN, 0);
        let r = self.settle_by(fl.len / BLOCK, fl.deadline);
        self.landed(fl, r)
    }

    fn dma_name(&self) -> Option<&'static str> {
        self.dma.as_ref().map(|_| "ADMA2")
    }

    fn set_pio(&mut self, on: bool) {
        if let Some(d) = self.dma.as_mut() {
            d.pio = on;
            d.suspect = None;
        }
    }

    fn dma_off(&mut self, why: &str) {
        if self.dma.take().is_some() {
            println!("mmc0: card DMA is off from now on ({why}); using programmed I/O");
        }
    }

    fn wrote_by_dma(&mut self) -> bool {
        self.dma.as_mut().is_some_and(|d| core::mem::take(&mut d.used) && d.unproven)
    }

    fn dma_proven(&mut self) {
        if let Some(d) = self.dma.as_mut() {
            d.unproven = false;
        }
    }

    /// On the GIC host the card's completion line is a GIC line and the probe
    /// has to run once with the card's RCA in hand. On the PCI host the MSI
    /// the front end wired needs no probe: the message names one core and
    /// fires when armed. A function without an MSI capability gets its one
    /// chance here, at the legacy pin, and the probe is what separates a pin
    /// that fires from one that does not.
    fn interrupts(&mut self, rca: u32) -> Option<(u32, &'static str)> {
        self.dma.as_ref()?;
        #[cfg(feature = "wyse")]
        {
            let (id, how) = match super::wyse_msi() {
                Some(id) => (id, "MSI"),
                None => match super::try_intx(self, rca) {
                    Some((gsi, _)) => (gsi, "INTx"),
                    None => return None,
                },
            };
            if let Some(d) = self.dma.as_mut() {
                d.irq = true;
            }
            return Some((id, how));
        }
        #[cfg(not(feature = "wyse"))]
        return self.probe_line(rca);
    }

    fn abort(&mut self) {
        self.lines();
    }

    fn low_voltage(&self) -> bool {
        self.v18
    }

    fn waits_for_busy(&self) -> bool {
        true
    }
}
