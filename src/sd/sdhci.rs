use super::{BLOCK, BUSY_US, CMD_US, DATA_US, Fault, Host, INIT_HZ, R1_ERRORS, Resp, pause, service, wait};
use crate::mmio::Mmio;
use crate::timer;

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
const VERSION: usize = 0xFC;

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
const STATUS_ENABLE: u32 = 0x01FF_0033;

const RESP_136: u32 = 1 << 16;
const RESP_48: u32 = 2 << 16;
const RESP_48_BUSY: u32 = 3 << 16;
const CRC_CHECK: u32 = 1 << 19;
const INDEX_CHECK: u32 = 1 << 20;
const DATA_PRESENT: u32 = 1 << 21;
const ABORT: u32 = 3 << 22;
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
        let regs = unsafe { Mmio::new(BASE) };
        let v3 = (regs.read(VERSION) >> 16) & 0xFF >= 2;
        let caps_hz = ((regs.read(CAPS) >> 8) & if v3 { 0xFF } else { 0x3F }) * 1_000_000;
        let v18 = regs.read(CONTROL2) & SIGNAL_18V != 0;
        Ok(Sdhci { regs, base_hz: board_clock(caps_hz), v3, v18 })
    }

    fn r(&self, off: usize) -> u32 {
        self.regs.read(off)
    }

    fn w(&self, off: usize, v: u32) {
        self.regs.write(off, v);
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

    fn finish(&self, blocks: usize, us: u64) -> Result<(), Fault> {
        self.event(DATA_DONE, us)?;
        let stop = self.r(RESP3);
        if blocks > 1 && stop & R1_ERRORS != 0 {
            return Err(Fault::Card(stop & R1_ERRORS));
        }
        Ok(())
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
        let mut c2 = self.r(CONTROL2) & 0xFFFF_0000 & !(UHS_MODE | SIGNAL_18V | TUNING | PRESET);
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

    fn write(&mut self, idx: u8, arg: u32, buf: &[u8]) -> Result<u32, Fault> {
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

    fn abort(&mut self) {
        self.lines();
    }

    fn low_voltage(&self) -> bool {
        self.v18
    }
}
