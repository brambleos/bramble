use super::{BUSY_US, CMD_US, DATA_US, Fault, Host, INIT_HZ, R1_ERRORS, Resp, pause, service, wait};
use crate::board::{GPIO_BASE, PERIPHERAL_BASE};
use crate::mailbox::{self, Request};
use crate::mmio::Mmio;
use crate::timer;

const BASE: usize = PERIPHERAL_BASE + 0x20_2000;

const CMD: usize = 0x00;
const ARG: usize = 0x04;
const TOUT: usize = 0x08;
const CDIV: usize = 0x0C;
const RSP0: usize = 0x10;
const HSTS: usize = 0x20;
const VDD: usize = 0x30;
const EDM: usize = 0x34;
const HCFG: usize = 0x38;
const HBCT: usize = 0x3C;
const DATA: usize = 0x40;
const HBLC: usize = 0x50;

const NEW: u32 = 0x8000;
const FAIL: u32 = 0x4000;
const BUSYWAIT: u32 = 0x800;
const NO_RESPONSE: u32 = 0x400;
const LONG: u32 = 0x200;
const WRITE: u32 = 0x80;
const READ: u32 = 0x40;

const BUSY_DONE: u32 = 0x400;
const REW_TIMEOUT: u32 = 0x80;
const CMD_TIMEOUT: u32 = 0x40;
const CRC16: u32 = 0x20;
const CRC7: u32 = 0x10;
const ERRORS: u32 = 0xF8;
const CLEAR: u32 = 0x7F8;

const BUSY_EN: u32 = 1 << 10;
const SLOW_CARD: u32 = 1 << 3;
const WIDE_EXT: u32 = 1 << 2;
const WIDE_INT: u32 = 1 << 1;

const FORCE_DATA: u32 = 1 << 19;
const FSM: u32 = 0xF;
const IDENT_MODE: u32 = 0x0;
const DATA_MODE: u32 = 0x1;
const READ_WAIT: u32 = 0x4;
const WRITE_START: u32 = 0xA;
const READ_LEVEL: u32 = 14;
const WRITE_LEVEL: u32 = 9;
const LEVEL_MASK: u32 = 0x1F;
const LEVEL: u32 = 4;
const FIFO_WORDS: usize = 16;

const CDIV_MAX: u32 = 0x7FF;
const CLOCK_CORE: u32 = 4;
const FALLBACK_CORE_HZ: u32 = 400_000_000;
const TAG_SET_SDHOST_CLOCK: u32 = 0x0003_8042;
const POWER_US: u64 = 20_000;

pub struct Sdhost {
    regs: Mmio,
    core: u32,
    hcfg: u32,
}

fn fifo(edm: u32) -> usize {
    ((edm >> 4) & 0x1F) as usize
}

fn data_fault(h: u32) -> Fault {
    if h & (CRC7 | CRC16) != 0 {
        Fault::Crc
    } else if h & (REW_TIMEOUT | CMD_TIMEOUT) != 0 {
        Fault::Timeout
    } else {
        Fault::Host(h & ERRORS)
    }
}

fn firmware_clock(hz: u32) -> Option<u32> {
    let mut request = Request::new();
    let at = request.tag(TAG_SET_SDHOST_CLOCK, &[hz, 0, 0], 3);
    request.send().ok()?;
    let actual = request.value(at, 1)?.max(request.value(at, 2)?);
    (actual > 0 && actual <= hz + hz / 16).then_some(actual)
}

impl Sdhost {
    pub fn open() -> Result<Self, Fault> {
        if crate::exception::probe_faults((BASE + EDM) as u64, false) {
            return Err(Fault::Absent);
        }
        let gpio = unsafe { Mmio::new(GPIO_BASE) };
        for (reg, pins) in [(0x10, 48..=49), (0x14, 50..=53)] {
            let mut sel = gpio.read(reg);
            for pin in pins {
                let shift = (pin % 10) * 3;
                sel = (sel & !(7 << shift)) | 4 << shift;
            }
            gpio.write(reg, sel);
        }
        let core = mailbox::clock_rate(CLOCK_CORE).unwrap_or(FALLBACK_CORE_HZ);
        Ok(Sdhost { regs: unsafe { Mmio::new(BASE) }, core, hcfg: 0 })
    }

    fn r(&self, off: usize) -> u32 {
        self.regs.read(off)
    }

    fn w(&self, off: usize, v: u32) {
        self.regs.write(off, v);
    }

    fn kick(&self) {
        let edm = self.r(EDM);
        if matches!(edm & FSM, READ_WAIT | WRITE_START) {
            self.w(EDM, edm | FORCE_DATA);
        }
    }

    fn issue(&mut self, idx: u8, arg: u32, resp: Resp, data: u32) -> Result<(), Fault> {
        wait(CMD_US, || self.r(CMD) & NEW == 0)?;
        let h = self.r(HSTS);
        if h & (ERRORS | BUSY_DONE) != 0 {
            self.w(HSTS, h);
        }
        let flags = match resp {
            Resp::None => NO_RESPONSE,
            Resp::R1 | Resp::R3 => 0,
            Resp::R1b => BUSYWAIT,
            Resp::R2 => LONG,
        };
        self.w(ARG, arg);
        self.w(CMD, idx as u32 & 0x3F | flags | data | NEW);
        wait(CMD_US, || self.r(CMD) & NEW == 0)?;
        if self.r(CMD) & FAIL == 0 {
            return Ok(());
        }
        let h = self.r(HSTS);
        self.w(HSTS, ERRORS);
        if resp == Resp::R3 && h & ERRORS == CRC7 {
            return Ok(());
        }
        self.kick();
        Err(if h & CMD_TIMEOUT != 0 {
            Fault::Silent
        } else if h & (CRC7 | CRC16) != 0 {
            Fault::Crc
        } else {
            Fault::Host(h & ERRORS)
        })
    }

    fn busy(&mut self) -> Result<(), Fault> {
        let mut h = 0;
        wait(BUSY_US, || {
            h = self.r(HSTS);
            h & (BUSY_DONE | ERRORS) != 0
        })?;
        self.w(HSTS, h & (BUSY_DONE | ERRORS));
        if h & ERRORS != 0 {
            return Err(data_fault(h));
        }
        Ok(())
    }

    fn stop(&mut self) -> Result<(), Fault> {
        self.issue(12, 0, Resp::R1b, 0)?;
        let r1 = self.r(RSP0);
        self.busy()?;
        if r1 & R1_ERRORS != 0 {
            return Err(Fault::Card(r1 & R1_ERRORS));
        }
        Ok(())
    }

    fn settle(&mut self, alt: u32) -> Result<(), Fault> {
        wait(BUSY_US, || {
            let edm = self.r(EDM);
            match edm & FSM {
                IDENT_MODE | DATA_MODE => true,
                s if s == alt => {
                    self.w(EDM, edm | FORCE_DATA);
                    true
                }
                _ => false,
            }
        })
    }

    fn drained(&mut self) -> Result<(), Fault> {
        let mut h = 0;
        wait(BUSY_US, || {
            let edm = self.r(EDM);
            h = self.r(HSTS);
            h & ERRORS != 0 || (fifo(edm) == 0 && matches!(edm & FSM, IDENT_MODE | DATA_MODE | WRITE_START))
        })?;
        if h & ERRORS != 0 {
            return Err(data_fault(h));
        }
        Ok(())
    }

    fn start_data(&mut self, idx: u8, arg: u32, size: usize, blocks: usize, dir: u32) -> Result<u32, Fault> {
        self.w(HBCT, size as u32);
        self.w(HBLC, blocks as u32);
        self.issue(idx, arg, Resp::R1, dir)?;
        let r1 = self.r(RSP0);
        if r1 & R1_ERRORS != 0 {
            self.kick();
            return Err(Fault::Card(r1 & R1_ERRORS));
        }
        Ok(r1)
    }

    fn pull(&mut self, buf: &mut [u8]) -> Result<(), Fault> {
        let span = timer::us_to_ticks(DATA_US);
        let mut words = buf.as_chunks_mut::<4>().0.iter_mut();
        let mut left = words.len();
        let mut deadline = timer::now() + span;
        while left > 0 {
            let n = fifo(self.r(EDM)).min(left);
            let now = timer::now();
            if n > 0 {
                for w in words.by_ref().take(n) {
                    *w = self.r(DATA).to_le_bytes();
                }
                left -= n;
                deadline = now + span;
            } else {
                let h = self.r(HSTS);
                if h & ERRORS != 0 {
                    return Err(data_fault(h));
                }
                if now > deadline {
                    return Err(Fault::Timeout);
                }
            }
            service(now);
        }
        Ok(())
    }

    fn push(&mut self, buf: &[u8]) -> Result<(), Fault> {
        let span = timer::us_to_ticks(DATA_US);
        let mut words = buf.as_chunks::<4>().0.iter();
        let mut left = words.len();
        let mut deadline = timer::now() + span;
        while left > 0 {
            let n = (FIFO_WORDS - fifo(self.r(EDM)).min(FIFO_WORDS)).min(left);
            let now = timer::now();
            if n > 0 {
                for w in words.by_ref().take(n) {
                    self.w(DATA, u32::from_le_bytes(*w));
                }
                left -= n;
                deadline = now + span;
            } else {
                let h = self.r(HSTS);
                if h & ERRORS != 0 {
                    return Err(data_fault(h));
                }
                if now > deadline {
                    return Err(Fault::Timeout);
                }
            }
            service(now);
        }
        Ok(())
    }
}

impl Host for Sdhost {
    fn reset(&mut self) -> Result<(), Fault> {
        self.w(VDD, 0);
        self.w(CMD, 0);
        self.w(ARG, 0);
        self.w(TOUT, 0xF0_0000);
        self.w(CDIV, CDIV_MAX);
        self.w(HSTS, CLEAR);
        self.w(HCFG, 0);
        self.w(HBCT, 0);
        self.w(HBLC, 0);
        let edm = self.r(EDM) & !(LEVEL_MASK << READ_LEVEL | LEVEL_MASK << WRITE_LEVEL);
        self.w(EDM, edm | LEVEL << READ_LEVEL | LEVEL << WRITE_LEVEL);
        pause(POWER_US);
        self.w(VDD, 1);
        pause(POWER_US);
        self.hcfg = WIDE_INT | SLOW_CARD | BUSY_EN;
        self.w(HCFG, self.hcfg);
        self.clock(INIT_HZ, false)?;
        pause(2000);
        Ok(())
    }

    fn clock(&mut self, hz: u32, _high: bool) -> Result<u32, Fault> {
        let actual = match firmware_clock(hz) {
            Some(actual) => actual,
            None => {
                let div = (self.core.div_ceil(hz).max(2) - 2).min(CDIV_MAX);
                self.w(CDIV, div);
                self.core / (div + 2)
            }
        };
        self.w(TOUT, actual);
        Ok(actual)
    }

    fn wide(&mut self, on: bool) {
        self.hcfg = if on { self.hcfg | WIDE_EXT } else { self.hcfg & !WIDE_EXT };
        self.w(HCFG, self.hcfg);
    }

    fn cmd(&mut self, idx: u8, arg: u32, resp: Resp) -> Result<[u32; 4], Fault> {
        self.issue(idx, arg, resp, 0)?;
        let out = match resp {
            Resp::None => [0; 4],
            Resp::R2 => [self.r(RSP0), self.r(RSP0 + 4), self.r(RSP0 + 8), self.r(RSP0 + 12)],
            _ => [self.r(RSP0), 0, 0, 0],
        };
        if resp == Resp::R1b {
            self.busy()?;
        }
        Ok(out)
    }

    fn read(&mut self, idx: u8, arg: u32, size: usize, buf: &mut [u8]) -> Result<u32, Fault> {
        let blocks = buf.len() / size;
        let r1 = self.start_data(idx, arg, size, blocks, READ)?;
        self.pull(buf)?;
        if blocks > 1 {
            self.stop()?;
        }
        self.settle(READ_WAIT)?;
        Ok(r1)
    }

    fn write(&mut self, idx: u8, arg: u32, buf: &[u8]) -> Result<u32, Fault> {
        let blocks = buf.len() / super::BLOCK;
        let r1 = self.start_data(idx, arg, super::BLOCK, blocks, WRITE)?;
        self.push(buf)?;
        self.drained()?;
        if blocks > 1 {
            self.stop()?;
        }
        self.settle(WRITE_START)?;
        Ok(r1)
    }

    fn abort(&mut self) {
        if self.r(CMD) & NEW != 0 {
            self.w(CMD, 0);
        }
        let h = self.r(HSTS);
        self.w(HSTS, h & CLEAR);
        for _ in 0..4 * FIFO_WORDS {
            if fifo(self.r(EDM)) == 0 {
                break;
            }
            let _ = self.r(DATA);
        }
        self.kick();
    }
}
