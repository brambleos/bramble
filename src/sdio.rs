use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::mmio::Mmio;
use crate::{println, timer};

const BLKSIZECNT: usize = 0x04;
const ARG1: usize = 0x08;
const CMDTM: usize = 0x0C;
const RESP0: usize = 0x10;
const DATA: usize = 0x20;
const STATUS: usize = 0x24;
const CONTROL0: usize = 0x28;
const CONTROL1: usize = 0x2C;
const INTERRUPT: usize = 0x30;
const IRPT_MASK: usize = 0x34;
const IRPT_EN: usize = 0x38;
const VERSION: usize = 0xFC;

const CMD_INHIBIT: u32 = 1 << 0;
const DAT_INHIBIT: u32 = 1 << 1;
const DWIDTH4: u32 = 1 << 1;
#[cfg(feature = "pi5")]
const HCTL_HS: u32 = 1 << 2;
const POWER_33V: u32 = 0x0F00;
const CLK_INTLEN: u32 = 1 << 0;
const CLK_STABLE: u32 = 1 << 1;
const CLK_EN: u32 = 1 << 2;
const DATA_TIMEOUT: u32 = 0xE << 16;
const SRST_HC: u32 = 1 << 24;
const SRST_CMD_DATA: u32 = 3 << 25;
const CMD_DONE: u32 = 1 << 0;
const DATA_DONE: u32 = 1 << 1;
const WRITE_READY: u32 = 1 << 4;
const READ_READY: u32 = 1 << 5;
#[cfg(feature = "pi5")]
const CARD_INT: u32 = 1 << 8;
const ERRORS: u32 = 0xFFFF_8000;
const STATUS_ENABLE: u32 = 0x07FF_00FF;

const RESP_NONE: u32 = 0;
const RESP_48: u32 = 2 << 16;
const RESP_48_BUSY: u32 = 3 << 16;
const CHECKS: u32 = 3 << 19;
const DATA_PRESENT: u32 = 1 << 21;
const TM_BLKCNT: u32 = 1 << 1;
const TM_READ: u32 = 1 << 4;
const TM_MULTI: u32 = 1 << 5;
const TM_DMA: u32 = 1 << 0;

const CCCR_IOEN: u32 = 0x02;
#[cfg(feature = "pi5")]
const CCCR_IEN: u32 = 0x04;
const CCCR_IORDY: u32 = 0x03;
const CCCR_BUS: u32 = 0x07;
#[cfg(feature = "pi5")]
const CCCR_SPEED: u32 = 0x13;
const OCR_READY: u32 = 1 << 31;
const R5_ERRORS: u8 = 0xCB;
const CMD_TIMEOUT_US: u64 = 100_000;
const INIT_HZ: u32 = 400_000;
const BUS_HZ: u32 = 25_000_000;
#[cfg(feature = "pi5")]
const HS_HZ: u32 = 50_000_000;

static SLOW: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "pi5")]
static FAST: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "pi5")]
static DMA_OFF: AtomicBool = AtomicBool::new(false);
#[cfg(feature = "pi5")]
static DMA_PAUSED: AtomicBool = AtomicBool::new(false);

pub fn slow_down() {
    SLOW.store(true, Ordering::Relaxed);
}

#[cfg(feature = "pi5")]
pub fn tried_fast() -> bool {
    FAST.load(Ordering::Relaxed)
}

#[cfg(feature = "pi5")]
pub fn pause_dma(paused: bool) {
    DMA_PAUSED.store(paused, Ordering::Relaxed);
}

#[cfg(feature = "pi5")]
pub fn slowed() -> bool {
    SLOW.load(Ordering::Relaxed)
}

#[cfg(feature = "pi5")]
pub fn quiet() {
    let regs = unsafe { Mmio::new(board::BASE) };
    regs.write(IRPT_EN, 0);
    regs.write(IRPT_MASK, regs.read(IRPT_MASK) & !CARD_INT);
}

#[derive(Clone, Copy, Debug)]
pub enum Error {
    Absent,
    Timeout(&'static str),
    Command(u8, u32),
    Response(u8, u8),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Absent => f.write_str("the SDIO controller does not answer"),
            Error::Timeout(what) => write!(f, "timed out waiting for {what}"),
            Error::Command(cmd, bits) => write!(f, "CMD{cmd} failed (error bits {bits:#06x})"),
            Error::Response(cmd, flags) => write!(f, "CMD{cmd} rejected by the chip (flags {flags:#04x})"),
        }
    }
}

pub struct Host {
    regs: Mmio,
    base_hz: u32,
    hz: u32,
    v3: bool,
    arasan: bool,
    block: [usize; 8],
    #[cfg(feature = "pi5")]
    dma: Option<(usize, usize)>,
    #[cfg(feature = "pi5")]
    dma_on: bool,
}

fn wait(us: u64, what: &'static str, mut done: impl FnMut() -> bool) -> Result<(), Error> {
    let deadline = timer::deadline_us(us);
    loop {
        if done() {
            return Ok(());
        }
        if timer::now() > deadline {
            return Err(Error::Timeout(what));
        }
        core::hint::spin_loop();
    }
}

impl Host {
    fn new(base: usize, base_hz: u32, arasan: bool) -> Result<Self, Error> {
        if crate::exception::probe_faults(base as u64 + VERSION as u64, false) {
            println!("wifi: reading the SDHCI version register at {:#x} faulted", base + VERSION);
            return Err(Error::Absent);
        }
        let mut host = Host {
            regs: unsafe { Mmio::new(base) },
            base_hz,
            hz: 0,
            v3: false,
            arasan,
            block: [0; 8],
            #[cfg(feature = "pi5")]
            dma: None,
            #[cfg(feature = "pi5")]
            dma_on: false,
        };
        host.reset()?;
        Ok(host)
    }

    fn r(&self, off: usize) -> u32 {
        self.regs.read(off)
    }

    fn w(&self, off: usize, v: u32) {
        self.regs.write(off, v);
        if self.arasan {
            let _ = self.regs.read(STATUS);
            timer::delay_us(if self.hz <= INIT_HZ { 10 } else { 1 });
        }
    }

    fn reset(&mut self) -> Result<(), Error> {
        self.w(CONTROL1, self.r(CONTROL1) | SRST_HC);
        wait(100_000, "the SDIO controller reset", || self.r(CONTROL1) & SRST_HC == 0)?;
        self.v3 = (self.r(VERSION) >> 16) & 0xFF >= 2;
        self.w(CONTROL0, POWER_33V);
        self.w(IRPT_EN, 0);
        self.w(IRPT_MASK, STATUS_ENABLE);
        self.w(INTERRUPT, u32::MAX);
        self.set_clock(INIT_HZ)?;
        timer::delay_ms(2);
        Ok(())
    }

    pub fn version(&self) -> u32 {
        (self.r(VERSION) >> 16) & 0xFF
    }

    pub fn clock(&self) -> u32 {
        self.hz
    }

    pub fn base_clock(&self) -> u32 {
        self.base_hz
    }

    fn set_clock(&mut self, hz: u32) -> Result<(), Error> {
        wait(100_000, "an idle SDIO bus", || self.r(STATUS) & (CMD_INHIBIT | DAT_INHIBIT) == 0)?;
        self.w(CONTROL1, self.r(CONTROL1) & !CLK_EN);
        timer::delay_us(10);
        let mut n = self.base_hz.div_ceil(2 * hz).max(1);
        n = if self.v3 { n.min(0x3FF) } else { n.next_power_of_two().min(0x80) };
        let c1 = DATA_TIMEOUT | (n & 0xFF) << 8 | (n >> 8 & 3) << 6 | CLK_INTLEN;
        self.w(CONTROL1, c1);
        wait(100_000, "a stable SDIO clock", || self.r(CONTROL1) & CLK_STABLE != 0)?;
        self.w(CONTROL1, c1 | CLK_EN);
        self.hz = self.base_hz / (2 * n);
        timer::delay_us(100);
        Ok(())
    }

    fn recover(&mut self) {
        self.w(CONTROL1, self.r(CONTROL1) | SRST_CMD_DATA);
        let _ = wait(10_000, "line reset", || self.r(CONTROL1) & SRST_CMD_DATA == 0);
        self.w(INTERRUPT, u32::MAX);
    }

    fn wait_int(&mut self, bit: u32, cmd: u8, what: &'static str) -> Result<(), Error> {
        let deadline = timer::deadline_us(CMD_TIMEOUT_US);
        loop {
            let i = self.r(INTERRUPT);
            if i & ERRORS != 0 {
                self.recover();
                return Err(Error::Command(cmd, i >> 16));
            }
            if i & bit != 0 {
                self.w(INTERRUPT, bit);
                return Ok(());
            }
            if timer::now() > deadline {
                self.recover();
                return Err(Error::Timeout(what));
            }
            core::hint::spin_loop();
        }
    }

    fn cmd(&mut self, idx: u8, arg: u32, flags: u32) -> Result<u32, Error> {
        let busy = flags & DATA_PRESENT != 0 || flags & RESP_48_BUSY == RESP_48_BUSY;
        let inhibit = if busy { CMD_INHIBIT | DAT_INHIBIT } else { CMD_INHIBIT };
        wait(CMD_TIMEOUT_US, "the SDIO command line", || self.r(STATUS) & inhibit == 0)?;
        self.w(INTERRUPT, u32::MAX);
        self.w(ARG1, arg);
        self.w(CMDTM, (idx as u32) << 24 | flags);
        self.wait_int(CMD_DONE, idx, "a command response")?;
        let resp = self.r(RESP0);
        if flags & (RESP_48_BUSY | DATA_PRESENT) == RESP_48_BUSY {
            wait(CMD_TIMEOUT_US, "the chip to finish", || self.r(STATUS) & DAT_INHIBIT == 0)?;
        }
        Ok(resp)
    }

    pub fn init_card(&mut self) -> Result<(u32, u32), Error> {
        let mut tries = 0;
        let ocr = loop {
            self.cmd(0, 0, RESP_NONE)?;
            timer::delay_ms(1);
            match self.cmd(5, 0, RESP_48) {
                Ok(ocr) => break ocr,
                Err(e) => {
                    println!(
                        "wifi: CMD5 try {}: {e}; status {:#010x} (CMD line {}, DAT lines {:#x}), control0 {:#010x}, control1 {:#010x}, clock {} Hz from {} Hz, version {:#x}",
                        tries + 1,
                        self.r(STATUS),
                        if self.r(STATUS) & 1 << 24 != 0 { "high" } else { "low" },
                        self.r(STATUS) >> 20 & 0xF,
                        self.r(CONTROL0),
                        self.r(CONTROL1),
                        self.hz,
                        self.base_hz,
                        self.r(VERSION)
                    );
                    tries += 1;
                    if tries >= 3 {
                        return Err(Error::Timeout("the Wi-Fi chip to answer CMD5"));
                    }
                    timer::delay_ms(100);
                }
            }
        };
        let window = match ocr & 0x00FF_8000 {
            0 => 0x0030_0000,
            w => w,
        };
        let deadline = timer::deadline_us(1_000_000);
        while self.cmd(5, window, RESP_48)? & OCR_READY == 0 {
            if timer::now() > deadline {
                return Err(Error::Timeout("the Wi-Fi chip to power up"));
            }
            timer::delay_ms(10);
        }
        let rca = self.cmd(3, 0, RESP_48 | CHECKS)? >> 16;
        self.cmd(7, rca << 16, RESP_48_BUSY | CHECKS)?;
        let bus = self.cmd52(false, 0, CCCR_BUS, 0)?;
        self.cmd52(true, 0, CCCR_BUS, (bus & !3) | 2)?;
        self.w(CONTROL0, self.r(CONTROL0) | DWIDTH4);
        self.set_clock(BUS_HZ)?;
        Ok((ocr, rca))
    }

    #[cfg(feature = "pi5")]
    pub fn set_high_speed(&mut self, on: bool) -> Result<(), alloc::string::String> {
        if !on {
            self.recover();
            self.w(CONTROL0, self.r(CONTROL0) & !HCTL_HS);
            self.set_clock(BUS_HZ).map_err(|e| alloc::format!("{e}"))?;
        }
        let speed = self.cmd52(false, 0, CCCR_SPEED, 0).map_err(|e| alloc::format!("reading the speed register: {e}"))?;
        if on && speed & 1 == 0 {
            return Err(alloc::format!("the chip does not offer High Speed (speed register {speed:#04x})"));
        }
        let want = (speed & !0x0E) | if on { 2 } else { 0 };
        self.cmd52(true, 0, CCCR_SPEED, want).map_err(|e| alloc::format!("setting the speed register: {e}"))?;
        if on {
            FAST.store(true, Ordering::Relaxed);
            self.w(CONTROL0, self.r(CONTROL0) | HCTL_HS);
            self.set_clock(HS_HZ).map_err(|e| alloc::format!("{e}"))?;
        }
        Ok(())
    }

    #[cfg(feature = "pi5")]
    fn probe(&self) -> bool {
        if wait(CMD_TIMEOUT_US, "the SDIO command line", || self.r(STATUS) & CMD_INHIBIT == 0).is_err() {
            return false;
        }
        self.w(ARG1, 0);
        self.w(CMDTM, 52 << 24 | RESP_48 | CHECKS);
        wait(CMD_TIMEOUT_US, "a command response", || self.r(INTERRUPT) & (CMD_DONE | ERRORS) != 0).is_ok() && self.r(INTERRUPT) & ERRORS == 0
    }

    #[cfg(feature = "pi5")]
    fn find_line(&mut self) -> Option<u32> {
        use crate::irq;
        let mut before = [0u32; irq::LINES / 32];
        let mut during = [0u32; irq::LINES / 32];
        let mut after = [0u32; irq::LINES / 32];
        let daif = crate::cpu::irq_save();
        self.w(IRPT_EN, 0);
        self.w(INTERRUPT, u32::MAX);
        irq::pending(&mut before);
        self.w(IRPT_EN, CMD_DONE);
        let sent = self.probe();
        irq::pending(&mut during);
        self.w(IRPT_EN, 0);
        self.w(INTERRUPT, u32::MAX);
        irq::pending(&mut after);
        crate::cpu::irq_restore(daif);
        if !sent {
            return None;
        }
        let mut found = None;
        for i in 0..before.len() {
            let mut bits = during[i] & !before[i] & !after[i];
            while bits != 0 {
                if found.is_some() {
                    return None;
                }
                found = Some((i * 32) as u32 + bits.trailing_zeros());
                bits &= bits - 1;
            }
        }
        found
    }

    #[cfg(feature = "pi5")]
    pub fn interrupts(&mut self, fired: impl Fn() -> u64) -> Option<(u32, &'static str)> {
        let tree = crate::dtb::irq_for_reg(board::BASE as u64);
        if let Some(id) = tree {
            if self.line_works(id, &fired) {
                return self.card_irq_on(id, "from the device tree");
            }
            println!("wifi: line {id} from the device tree did not fire; probing");
        }
        let id = self.find_line().filter(|&id| Some(id) != tree)?;
        if self.line_works(id, &fired) { self.card_irq_on(id, "by probing") } else { None }
    }

    #[cfg(feature = "pi5")]
    fn line_works(&mut self, id: u32, fired: &impl Fn() -> u64) -> bool {
        use crate::irq;
        irq::set_wifi_line(id);
        irq::enable(irq::Source::Wifi);
        let before = fired();
        self.w(INTERRUPT, u32::MAX);
        self.w(IRPT_EN, CMD_DONE);
        let sent = self.cmd52(false, 0, 0, 0).is_ok();
        let end = timer::deadline_us(10_000);
        while fired() == before && timer::now() < end {
            core::hint::spin_loop();
        }
        self.w(IRPT_EN, 0);
        self.w(INTERRUPT, u32::MAX);
        let works = sent && fired() != before;
        if !works {
            irq::disable(irq::Source::Wifi);
            irq::set_wifi_line(u32::MAX);
        }
        works
    }

    #[cfg(feature = "pi5")]
    fn card_irq_on(&mut self, id: u32, how: &'static str) -> Option<(u32, &'static str)> {
        if let Ok(ien) = self.cmd52(false, 0, CCCR_IEN, 0)
            && self.cmd52(true, 0, CCCR_IEN, ien | 0x07).is_ok()
        {
            return Some((id, how));
        }
        crate::irq::disable(crate::irq::Source::Wifi);
        crate::irq::set_wifi_line(u32::MAX);
        None
    }

    #[cfg(feature = "pi5")]
    pub fn card_irq_off(&mut self) {
        quiet();
        if let Ok(ien) = self.cmd52(false, 0, CCCR_IEN, 0) {
            let _ = self.cmd52(true, 0, CCCR_IEN, ien & !0x07);
        }
    }

    #[cfg(feature = "pi5")]
    pub fn arm(&mut self) {
        let daif = crate::cpu::irq_save();
        self.w(IRPT_MASK, self.r(IRPT_MASK) | CARD_INT);
        self.w(IRPT_EN, CARD_INT);
        crate::cpu::irq_restore(daif);
    }

    pub fn cmd52(&mut self, write: bool, func: u8, addr: u32, data: u8) -> Result<u8, Error> {
        let arg = (write as u32) << 31 | (func as u32 & 7) << 28 | (addr & 0x1FFFF) << 9 | data as u32;
        let r = self.cmd(52, arg, RESP_48 | CHECKS)?;
        let flags = (r >> 8) as u8;
        if flags & R5_ERRORS != 0 {
            return Err(Error::Response(52, flags));
        }
        Ok(r as u8)
    }

    pub fn set_block_size(&mut self, func: u8, size: usize) -> Result<(), Error> {
        let fbr = (func as u32) << 8;
        self.cmd52(true, 0, fbr + 0x10, size as u8)?;
        self.cmd52(true, 0, fbr + 0x11, (size >> 8) as u8)?;
        self.block[func as usize & 7] = size;
        Ok(())
    }

    pub fn enable(&mut self, func: u8, timeout_us: u64, what: &'static str) -> Result<(), Error> {
        let en = self.cmd52(false, 0, CCCR_IOEN, 0)?;
        self.cmd52(true, 0, CCCR_IOEN, en | 1 << func)?;
        let deadline = timer::deadline_us(timeout_us);
        while self.cmd52(false, 0, CCCR_IORDY, 0)? & 1 << func == 0 {
            if timer::now() > deadline {
                return Err(Error::Timeout(what));
            }
            timer::delay_us(500);
        }
        Ok(())
    }

    pub fn read(&mut self, func: u8, addr: u32, incr: bool, buf: &mut [u8]) -> Result<(), Error> {
        self.cmd53(false, func, addr, incr, buf.as_mut_ptr(), buf.len())
    }

    pub fn write(&mut self, func: u8, addr: u32, incr: bool, buf: &[u8]) -> Result<(), Error> {
        self.cmd53(true, func, addr, incr, buf.as_ptr() as *mut u8, buf.len())
    }

    fn cmd53(&mut self, write: bool, func: u8, addr: u32, incr: bool, ptr: *mut u8, len: usize) -> Result<(), Error> {
        if !len.is_multiple_of(4) {
            return Err(Error::Response(53, 0));
        }
        #[cfg(feature = "pi5")]
        let via = self.dma_for(len);
        #[cfg(not(feature = "pi5"))]
        let via: Option<(usize, usize)> = None;
        if let Some((_, at)) = via {
            if write {
                unsafe { core::ptr::copy_nonoverlapping(ptr, at as *mut u8, len) };
                crate::cache::clean(at, len);
            } else {
                crate::cache::clean_invalidate(at, len);
            }
        }
        let r = self.transfer(write, func, addr, incr, (ptr, len), via);
        #[cfg(feature = "pi5")]
        if let (Err(e), Some(_)) = (&r, via) {
            self.dma_failed(e);
        }
        if let (Ok(()), Some((_, at)), false) = (&r, via, write) {
            crate::cache::invalidate(at, len);
            unsafe { core::ptr::copy_nonoverlapping(at as *const u8, ptr, len) };
        }
        r
    }

    fn transfer(&mut self, write: bool, func: u8, mut addr: u32, incr: bool, (ptr, len): (*mut u8, usize), via: Option<(usize, usize)>) -> Result<(), Error> {
        let block = self.block[func as usize & 7];
        let mut done = 0;
        while done < len {
            let left = len - done;
            let (size, count, blocks) =
                if block > 0 && left >= block { (block, (left / block).min(511), true) } else { (left.min(512), 1, false) };
            let field = if blocks { count } else { size & 0x1FF };
            let arg = (write as u32) << 31
                | (func as u32 & 7) << 28
                | (blocks as u32) << 27
                | (incr as u32) << 26
                | (addr & 0x1FFFF) << 9
                | field as u32;
            let mode = TM_BLKCNT
                | if write { 0 } else { TM_READ }
                | if count > 1 { TM_MULTI } else { 0 }
                | if via.is_some() { TM_DMA } else { 0 };
            #[cfg(feature = "pi5")]
            if let Some((table, at)) = via {
                adma::describe(&self.regs, table, at + done, size * count);
            }
            self.w(BLKSIZECNT, (count as u32) << 16 | size as u32);
            let r = self.cmd(53, arg, RESP_48 | CHECKS | DATA_PRESENT | mode)?;
            if (r >> 8) as u8 & R5_ERRORS != 0 {
                self.recover();
                return Err(Error::Response(53, (r >> 8) as u8));
            }
            if via.is_none() {
                for b in 0..count {
                    let ready = if write { WRITE_READY } else { READ_READY };
                    self.wait_int(ready, 53, "the SDIO data buffer")?;
                    let at = unsafe { ptr.add(done + b * size) };
                    for i in (0..size).step_by(4) {
                        unsafe {
                            if write {
                                self.regs.write(DATA, (at.add(i) as *const u32).read_unaligned());
                            } else {
                                (at.add(i) as *mut u32).write_unaligned(self.regs.read(DATA));
                            }
                        }
                    }
                }
            }
            self.wait_int(DATA_DONE, 53, "the end of an SDIO transfer")?;
            done += size * count;
            if incr {
                addr += (size * count) as u32;
            }
        }
        Ok(())
    }

    #[cfg(feature = "pi5")]
    fn dma_for(&self, len: usize) -> Option<(usize, usize)> {
        self.dma.filter(|_| self.dma_on && (adma::MIN..=adma::BUFFER).contains(&len) && !DMA_PAUSED.load(Ordering::Relaxed))
    }

    #[cfg(feature = "pi5")]
    fn dma_failed(&mut self, e: &Error) {
        if self.dma.take().is_some() {
            DMA_OFF.store(true, Ordering::Relaxed);
            println!("wifi: SDIO DMA failed ({e}); using programmed I/O from now on");
        }
    }

    #[cfg(feature = "pi5")]
    pub fn dma_start(&mut self) -> Result<(), &'static str> {
        if DMA_OFF.load(Ordering::Relaxed) {
            return Err("it failed earlier");
        }
        if SLOW.load(Ordering::Relaxed) {
            return Err("the chip was restarted");
        }
        if !self.v3 || self.r(adma::CAPS) & adma::CAP_ADMA2 == 0 {
            return Err("the controller has no ADMA2");
        }
        FAST.store(true, Ordering::Relaxed);
        self.dma = Some(adma::buffers()?);
        self.dma_on = false;
        Ok(())
    }

    #[cfg(feature = "pi5")]
    pub fn set_dma(&mut self, on: bool) {
        self.dma_on = on;
    }

    #[cfg(feature = "pi5")]
    pub fn dma_stop(&mut self) {
        DMA_OFF.store(true, Ordering::Relaxed);
        self.dma = None;
    }

    #[cfg(feature = "pi5")]
    pub fn dma_state(&self) -> &'static str {
        match (self.dma.is_some() && self.dma_on, DMA_PAUSED.load(Ordering::Relaxed)) {
            (true, false) => "DMA",
            (true, true) => "programmed I/O (DMA paused)",
            (false, _) => "programmed I/O",
        }
    }
}

#[cfg(feature = "pi5")]
mod adma {
    use core::sync::atomic::{AtomicUsize, Ordering};

    use super::{CONTROL0, Mmio};
    use crate::dma;

    pub const CAPS: usize = 0x40;
    pub const CAP_ADMA2: u32 = 1 << 19;
    pub const MIN: usize = 128;
    pub const BUFFER: usize = 64 << 10;
    const ADMA_ADDR: usize = 0x58;
    const ADMA_ADDR_HI: usize = 0x5C;
    const DMA_SELECT: u32 = 3 << 3;
    const ADMA2_32: u32 = 2 << 3;
    const VALID: u32 = 1 << 0;
    const END: u32 = 1 << 1;
    const TRAN: u32 = 2 << 4;
    const DESC: usize = 8;
    const PAGE: usize = 4096;
    const DESCS: usize = BUFFER / PAGE + 1;
    const LIMIT: u64 = 1 << 32;

    static TABLE: AtomicUsize = AtomicUsize::new(0);
    static BOUNCE: AtomicUsize = AtomicUsize::new(0);

    pub fn buffers() -> Result<(usize, usize), &'static str> {
        let mut table = TABLE.load(Ordering::Acquire);
        if table == 0 {
            table = dma::alloc(DESCS * DESC, 64).ok_or("no room in the DMA pool")?;
            TABLE.store(table, Ordering::Release);
        }
        let mut at = BOUNCE.load(Ordering::Acquire);
        if at == 0 {
            let layout = core::alloc::Layout::from_size_align(BUFFER, PAGE).map_err(|_| "no buffer layout")?;
            at = unsafe { alloc::alloc::alloc(layout) } as usize;
            if at == 0 {
                return Err("no memory for its buffer");
            }
            if at as u64 + BUFFER as u64 > LIMIT {
                unsafe { alloc::alloc::dealloc(at as *mut u8, layout) };
                return Err("its buffer landed above 4 GB");
            }
            BOUNCE.store(at, Ordering::Release);
        }
        Ok((table, at))
    }

    pub fn describe(regs: &Mmio, table: usize, at: usize, len: usize) {
        let (mut at, end, mut desc) = (at, at + len, table);
        loop {
            let next = ((at / PAGE + 1) * PAGE).min(end);
            let last = next == end;
            dma::write32(desc + 4, at as u32);
            dma::write32(desc, ((next - at) as u32) << 16 | TRAN | VALID | if last { END } else { 0 });
            if last {
                break;
            }
            at = next;
            desc += DESC;
        }
        dma::publish();
        regs.write(ADMA_ADDR, table as u32);
        regs.write(ADMA_ADDR_HI, 0);
        let c0 = regs.read(CONTROL0);
        if c0 & DMA_SELECT != ADMA2_32 {
            regs.write(CONTROL0, (c0 & !DMA_SELECT) | ADMA2_32);
        }
    }
}

#[cfg(feature = "pi3")]
mod board {
    use super::{Error, Host};
    use crate::println;
    use crate::board::{GPIO_BASE, PERIPHERAL_BASE};
    use crate::mailbox::Request;
    use crate::mmio::Mmio;
    use crate::timer;

    pub const NAME: &str = "Arasan SDHCI";
    pub const BASE: usize = PERIPHERAL_BASE + 0x30_0000;
    const TAG_SET_GPIO_STATE: u32 = 0x0003_8041;
    const TAG_GET_GPIO_CONFIG: u32 = 0x0003_0043;
    const TAG_SET_GPIO_CONFIG: u32 = 0x0003_8043;
    const WL_ON: u32 = 128 + 1;
    const CLOCK_EMMC: u32 = 1;
    const POWER_SD: u32 = 0;

    fn status(name: &str, tag: u32, values: &[u32], words: usize) -> Option<[u32; 6]> {
        let mut request = Request::new();
        let at = request.tag(tag, values, words);
        let mut sent = request.send();
        let mut code = request.answered(at);
        if sent.is_ok() && code.is_none() {
            let mut again = Request::new();
            let at2 = again.tag(tag, values, words);
            sent = again.send_uncached();
            code = again.answered(at2);
            println!("wifi: {name}: no answer through the cached address; through the uncached one: sent {sent:?}, tag answer {code:?}");
            if code.is_some() {
                request = again;
            }
        }
        let mut out = [0; 6];
        for (i, v) in out.iter_mut().enumerate().take(words) {
            *v = request.value(at, i).unwrap_or(u32::MAX);
        }
        let ok = sent.is_ok() && code.is_some() && out[0] == 0;
        if !ok {
            println!("wifi: {name} {values:?}: sent {sent:?}, tag answer {code:?}, words {:x?}", &out[..words]);
        }
        (sent.is_ok() && code.is_some()).then_some(out)
    }

    fn wl_on(on: bool) -> Result<(), &'static str> {
        let config = status("get config", TAG_GET_GPIO_CONFIG, &[WL_ON], 5).filter(|c| c[0] == 0);
        let state = status("get state", 0x0003_0041, &[WL_ON], 2);
        println!("wifi: WL_ON config {:x?}, state {:x?}", config.map(|c| [c[1], c[2], c[3], c[4]]), state.map(|s| [s[0], s[1]]));
        let polarity = config.map_or(0, |c| c[2]);
        let made = matches!(status("set config", TAG_SET_GPIO_CONFIG, &[WL_ON, 1, polarity, 0, 0, on as u32], 6), Some(r) if r[0] == 0);
        let set = status("set state", TAG_SET_GPIO_STATE, &[WL_ON, on as u32], 2);
        let after = status("get state", 0x0003_0041, &[WL_ON], 2);
        println!("wifi: WL_ON asked {}, now reads {:x?}", on as u32, after.map(|s| [s[0], s[1]]));
        if after.is_some_and(|s| s[0] == 0 && (s[1] != 0) == on) {
            return Ok(());
        }
        match set {
            Some(r) if r[0] == 0 => Ok(()),
            Some(_) if made => Err("the firmware refused to switch WL_ON (expander GPIO 1)"),
            Some(_) => Err("the firmware refused to make WL_ON (expander GPIO 1) an output or switch it"),
            None => Err("the firmware did not answer the WL_ON (expander GPIO 1) switch"),
        }
    }

    pub fn power() -> &'static str {
        if let Err(e) = wl_on(false) {
            println!("wifi: switching off first: {e}");
        }
        timer::delay_ms(20);
        if let Err(e) = wl_on(true) {
            return e;
        }
        timer::delay_ms(150);
        ""
    }

    pub fn open() -> Result<Host, Error> {
        let gpio = unsafe { Mmio::new(GPIO_BASE) };
        let mut sel = gpio.read(0x0C);
        for pin in 34..=39 {
            sel |= 7 << ((pin - 30) * 3);
        }
        gpio.write(0x0C, sel);
        for (pull, pins) in [(0, 1 << 2), (2, 0x1F << 3)] {
            gpio.write(0x94, pull);
            timer::delay_us(5);
            gpio.write(0x9C, pins);
            timer::delay_us(5);
            gpio.write(0x94, 0);
            gpio.write(0x9C, 0);
        }
        let _ = crate::mailbox::power_on(POWER_SD);
        let hz = crate::mailbox::clock_rate(CLOCK_EMMC).unwrap_or(250_000_000);
        Host::new(BASE, hz, true)
    }
}

#[cfg(feature = "pi5")]
mod board {
    use super::{Error, Host};
    use crate::mmio::Mmio;
    use crate::timer;

    pub const NAME: &str = "BCM2712 SDIO2 SDHCI";
    pub const BASE: usize = 0x10_0110_0000;
    const CFG: usize = BASE + 0x400;
    const PINCTRL: usize = 0x10_7D50_4100;
    const GIO: usize = 0x10_7D50_8500;
    const WL_ON: u32 = 28;
    const SDIO_PINS: [(u32, [u32; 5], [u32; 5], u32); 6] = [
        (30, [3, 6, 4, 9, 7], [2, 6, 1, 5, 12], 0),
        (31, [3, 7, 4, 9, 8], [2, 7, 1, 5, 13], 2),
        (32, [4, 0, 4, 9, 9], [3, 0, 1, 5, 14], 2),
        (33, [4, 1, 3, 9, 10], [3, 1, 1, 6, 0], 2),
        (34, [4, 2, 4, 9, 11], [3, 2, 1, 6, 1], 2),
        (35, [4, 3, 3, 9, 12], [3, 3, 1, 6, 2], 2),
    ];
    const WL_ON_PIN: ([u32; 5], [u32; 5]) = ([3, 4, 0, 9, 5], [2, 4, 0, 5, 10]);

    fn field(base: usize, reg: u32, shift: u32, width: u32, value: u32) {
        let m = unsafe { Mmio::new(base) };
        let mask = ((1 << width) - 1) << shift;
        let off = reg as usize * 4;
        m.write(off, (m.read(off) & !mask) | (value << shift & mask));
    }

    fn pin(regs: [u32; 5], pull: u32) {
        let [mux, mux_bit, fsel, pull_reg, pull_bit] = regs;
        field(PINCTRL, mux, mux_bit * 4, 4, fsel);
        field(PINCTRL, pull_reg, pull_bit * 2, 2, pull);
    }

    fn reachable() -> bool {
        for a in [PINCTRL, GIO, BASE + 0xFC, CFG] {
            if crate::exception::probe_faults(a as u64, false) {
                crate::println!("wifi: reading the register at {a:#x} faulted");
                return false;
            }
        }
        true
    }

    pub fn power() -> &'static str {
        if !reachable() {
            return "the GPIO or SDIO2 registers do not answer";
        }
        let d0 = crate::board::bcm2712_d0();
        pin(if d0 { WL_ON_PIN.1 } else { WL_ON_PIN.0 }, 0);
        let gio = unsafe { Mmio::new(GIO) };
        gio.write(0x04, gio.read(0x04) & !(1 << WL_ON));
        gio.write(0x08, gio.read(0x08) & !(1 << WL_ON));
        timer::delay_ms(20);
        gio.write(0x04, gio.read(0x04) | 1 << WL_ON);
        timer::delay_ms(150);
        ""
    }

    pub fn open() -> Result<Host, Error> {
        if !reachable() {
            return Err(Error::Absent);
        }
        let d0 = crate::board::bcm2712_d0();
        for (_, c0, d0_regs, pull) in SDIO_PINS {
            pin(if d0 { d0_regs } else { c0 }, pull);
        }
        let cfg = unsafe { Mmio::new(CFG) };
        cfg.write(0x00, (cfg.read(0x00) & !(1 << 30)) | 1 << 31);
        cfg.write(0x44, (cfg.read(0x44) & !3) | 2);
        Host::new(BASE, 200_000_000, false)
    }
}

#[cfg(any(feature = "pi3", feature = "pi5"))]
pub fn open() -> Result<Host, Error> {
    let why = board::power();
    if !why.is_empty() {
        println!("wifi: power: {why}; trying the chip anyway, in case it is already powered");
    }
    let host = board::open()?;
    println!(
        "wifi: {} at {:#x}, SDHCI version {}, base clock {} MHz",
        board::NAME,
        board::BASE,
        host.version() + 1,
        host.base_clock() / 1_000_000
    );
    Ok(host)
}
