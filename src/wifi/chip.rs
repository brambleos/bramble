use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::sdio::Host;
use crate::{power, println, timer};

pub const ENUM_BASE: u32 = 0x1800_0000;
pub const CHIP_43430: u16 = 0xA9A6;
pub const CHIP_4345: u16 = 0x4345;

const F1: u8 = 1;
const F2: u8 = 2;
const F1_BLOCK: usize = 64;
const F2_BLOCK: usize = 512;
const F2_BLOCK_43430: usize = 64;
static F2_SIZE: AtomicUsize = AtomicUsize::new(F2_BLOCK);

pub fn f2_block() -> usize {
    F2_SIZE.load(Ordering::Relaxed)
}
#[cfg(feature = "pi5")]
const HS_TEST: usize = 8192;
const WINDOW: u32 = 0x8000;
const ACCESS_32: u32 = 0x8000;

const WATERMARK: u32 = 0x10008;
const DEVCTL: u32 = 0x10009;
const SBADDR: u32 = 0x1000A;
const FRAMECTRL: u32 = 0x1000D;
const CLKCSR: u32 = 0x1000E;
const PULLUP: u32 = 0x1000F;
const RFRAMEBCLO: u32 = 0x1001B;
const RFRAMEBCHI: u32 = 0x1001C;
const MESBUSY: u32 = 0x1001D;
const WAKEUPCTRL: u32 = 0x1001E;
const SLEEPCSR: u32 = 0x1001F;
const CCCR_ABORT: u32 = 0x06;
const CCCR_CARDCAP: u32 = 0xF0;
const CCCR_CARDCTRL: u32 = 0xF1;

const FORCE_ALP: u8 = 0x01;
const FORCE_HT: u8 = 0x02;
const ALP_REQ: u8 = 0x08;
const HT_REQ: u8 = 0x10;
const HW_CLKREQ_OFF: u8 = 0x20;
const ALP_AVAIL: u8 = 0x40;
const HT_AVAIL: u8 = 0x80;

const CORE_CC: u16 = 0x800;
const CORE_MEM: u16 = 0x80E;
const CORE_80211: u16 = 0x812;
const CORE_PMU: u16 = 0x827;
const CORE_SDIO: u16 = 0x829;
const CORE_CM3: u16 = 0x82A;
const CORE_CR4: u16 = 0x83E;
const IOCTL: u32 = 0x408;
const RESET_CTL: u32 = 0x800;
const IOCTL_CLK: u32 = 1;
const IOCTL_FGC: u32 = 2;
const CPUHALT: u32 = 0x20;
const PHYCLOCKEN: u32 = 0x04;
const PHYRESET: u32 = 0x08;

pub const SD_INTSTATUS: u32 = 0x20;
const SD_HOSTINTMASK: u32 = 0x24;
pub const SD_TOSBMAILBOX: u32 = 0x40;
const SD_TOSBMAILBOXDATA: u32 = 0x48;
pub const SD_TOHOSTMAILBOXDATA: u32 = 0x4C;
const HOSTINTMASK: u32 = 0xF0 | 1 << 29;
pub const SMB_NAK: u32 = 1;
const PROTOCOL_VERSION: u32 = 4 << 16;

#[derive(Clone, Copy)]
struct Core {
    id: u16,
    rev: u8,
    base: u32,
    wrap: u32,
}

pub struct Bus {
    pub sd: Host,
    window: u32,
    cores: Vec<Core>,
    pub chip: u16,
    pub rev: u8,
    pub ram_base: u32,
    pub ram_size: u32,
    pub sdio: u32,
    pmu: u32,
}

pub type Result<T> = core::result::Result<T, String>;

fn io<T>(r: core::result::Result<T, crate::sdio::Error>) -> Result<T> {
    r.map_err(|e| format!("{e}"))
}

impl Bus {
    pub fn attach(mut sd: Host) -> Result<Self> {
        let (ocr, rca) = io(sd.init_card())?;
        io(sd.set_block_size(F1, F1_BLOCK))?;
        io(sd.set_block_size(F2, F2_BLOCK))?;
        io(sd.enable(F1, 500_000, "SDIO function 1"))?;
        println!("wifi: card ready, OCR {ocr:#010x}, RCA {rca:#06x}, 4-bit bus at {} MHz", sd.clock() / 1_000_000);
        let mut bus = Bus { sd, window: u32::MAX, cores: Vec::new(), chip: 0, rev: 0, ram_base: 0, ram_size: 0, sdio: 0, pmu: ENUM_BASE };
        bus.prepare()?;
        let id = bus.read32(ENUM_BASE)?;
        bus.chip = id as u16;
        bus.rev = (id >> 16 & 0xF) as u8;
        if id >> 28 & 0xF != 1 {
            return Err(format!("chip id {id:#010x} is not an AXI backplane"));
        }
        let f2 = if bus.chip == CHIP_43430 { F2_BLOCK_43430 } else { F2_BLOCK };
        if f2 != F2_BLOCK {
            io(bus.sd.set_block_size(F2, f2))?;
        }
        F2_SIZE.store(f2, Ordering::Relaxed);
        bus.scan_cores()?;
        bus.sdio = bus.core(CORE_SDIO).ok_or("no SDIO device core")?.base;
        let cc = bus.core(CORE_CC).ok_or("no ChipCommon core")?;
        let caps_ext = bus.read32(cc.base + 0xAC)?;
        bus.pmu = match bus.core(CORE_PMU) {
            Some(p) if cc.rev >= 35 && caps_ext & 0x40 != 0 => p.base,
            _ => cc.base,
        };
        bus.set_passive()?;
        bus.ram_info()?;
        println!(
            "wifi: chip {:x} rev {}, {} cores, RAM {} KiB at {:#x}, F2 blocks of {f2}",
            bus.chip,
            bus.rev,
            bus.cores.len(),
            bus.ram_size >> 10,
            bus.ram_base
        );
        #[cfg(feature = "pi5")]
        bus.try_high_speed();
        #[cfg(feature = "pi5")]
        bus.try_dma();
        bus.attach_tail()?;
        Ok(bus)
    }

    pub fn f1_read8(&mut self, addr: u32) -> Result<u8> {
        io(self.sd.cmd52(false, F1, addr, 0))
    }

    pub fn f1_write8(&mut self, addr: u32, v: u8) -> Result<()> {
        io(self.sd.cmd52(true, F1, addr, v)).map(|_| ())
    }

    fn set_window(&mut self, addr: u32) -> Result<()> {
        let window = addr & !(WINDOW - 1);
        if window != self.window {
            for i in 0..3 {
                self.f1_write8(SBADDR + i, (window >> (8 * (i + 1))) as u8)?;
            }
            self.window = window;
        }
        Ok(())
    }

    pub fn read32(&mut self, addr: u32) -> Result<u32> {
        self.set_window(addr)?;
        let mut b = [0u8; 4];
        io(self.sd.read(F1, (addr & (WINDOW - 1)) | ACCESS_32, true, &mut b))?;
        Ok(u32::from_le_bytes(b))
    }

    pub fn write32(&mut self, addr: u32, v: u32) -> Result<()> {
        self.set_window(addr)?;
        io(self.sd.write(F1, (addr & (WINDOW - 1)) | ACCESS_32, true, &v.to_le_bytes()))
    }

    fn ram_top(&self) -> u32 {
        let save_restore = if self.chip == CHIP_43430 { 64 << 10 } else { 0 };
        self.ram_base + self.ram_size - save_restore
    }

    pub fn console(&mut self) -> Result<(u32, String)> {
        let (base, end) = (self.ram_base, self.ram_base + self.ram_size);
        let inside = |a: u32| (base..end).contains(&a);
        let shared = self.read32(self.ram_top() - 4)?;
        if !inside(shared) {
            let mut seen = Vec::new();
            for top in (end.saturating_sub(0x20000).max(base + 0x2000)..end).step_by(0x2000).rev() {
                let v = self.read32(top - 4)?;
                if inside(v) && v & 3 == 0 && v != 0 {
                    let flags = self.read32(v)?;
                    seen.push(format!("{:#x}->{v:#x} (flags {flags:#x})", top - 4));
                }
            }
            return Err(format!("no shared area at the top ({shared:#x}); pointers lower down: {}", if seen.is_empty() { String::from("none") } else { seen.join(", ") }));
        }
        let flags = self.read32(shared)?;
        let cons = self.read32(shared + 20)?;
        if !inside(cons) {
            return Err(format!("no console (flags {flags:#x}, console {cons:#x})"));
        }
        let buf = self.read32(cons + 8)?;
        let size = self.read32(cons + 12)?.min(8192) & !3;
        let idx = self.read32(cons + 16)?;
        if size == 0 || !inside(buf) || !inside(buf + size - 1) {
            return Err(format!("console buffer {buf:#x} size {size} is not in RAM (flags {flags:#x})"));
        }
        let mut bytes = Vec::with_capacity(size as usize);
        for off in (0..size).step_by(4) {
            bytes.extend_from_slice(&self.read32(buf + off)?.to_le_bytes());
        }
        let at = (idx as usize).min(bytes.len());
        bytes.rotate_left(at);
        let text = bytes.iter().filter(|&&b| b == b'\n' || (0x20..0x7F).contains(&b)).map(|&b| b as char).collect();
        Ok((flags, text))
    }

    pub fn ram_write(&mut self, mut addr: u32, data: &[u8]) -> Result<()> {
        let mut done = 0;
        while done < data.len() {
            self.set_window(addr)?;
            let off = addr & (WINDOW - 1);
            let n = ((WINDOW - off) as usize).min(data.len() - done);
            let chunk = &data[done..done + n];
            let whole = n & !3;
            if whole > 0 {
                io(self.sd.write(F1, off | ACCESS_32, true, &chunk[..whole]))?;
            }
            if whole < n {
                let mut tail = [0u8; 4];
                tail[..n - whole].copy_from_slice(&chunk[whole..]);
                io(self.sd.write(F1, (off + whole as u32) | ACCESS_32, true, &tail))?;
            }
            done += n;
            addr += n as u32;
            power::watchdog_pet(crate::WATCHDOG_SECONDS);
        }
        Ok(())
    }

    #[cfg(feature = "pi5")]
    fn ram_read(&mut self, mut addr: u32, buf: &mut [u8]) -> Result<()> {
        let mut done = 0;
        while done < buf.len() {
            self.set_window(addr)?;
            let off = addr & (WINDOW - 1);
            let n = ((WINDOW - off) as usize).min(buf.len() - done);
            io(self.sd.read(F1, off | ACCESS_32, true, &mut buf[done..done + n]))?;
            done += n;
            addr += n as u32;
        }
        Ok(())
    }

    #[cfg(feature = "pi5")]
    fn try_high_speed(&mut self) {
        if crate::sdio::slowed() {
            println!("wifi: staying at 25 MHz after a restart");
            return;
        }
        let n = HS_TEST.min(self.ram_size as usize & !3);
        if n == 0 {
            println!("wifi: no chip RAM to test 50 MHz with; staying at 25 MHz");
            return;
        }
        let pattern = pattern(n, 0x9E37_79B1);
        let mut back = alloc::vec![0u8; n];
        let base = self.ram_base;
        let result = self.sd.set_high_speed(true).and_then(|_| self.ram_write(base, &pattern)).and_then(|_| self.ram_read(base, &mut back));
        let why = match result {
            Ok(()) if back == pattern => {
                println!("wifi: bus at {} MHz (High Speed); {n} bytes written to the chip and read back intact", self.sd.clock() / 1_000_000);
                return;
            }
            Ok(()) => format!("{} of {n} bytes came back different", diff(&back, &pattern)),
            Err(e) => e,
        };
        self.window = u32::MAX;
        let back_down = self.sd.set_high_speed(false);
        match (back_down, self.read32(ENUM_BASE)) {
            (Ok(()), Ok(id)) if id as u16 == self.chip => println!("wifi: 50 MHz did not work ({why}); staying at 25 MHz"),
            (r, _) => println!("wifi: 50 MHz did not work ({why}), and going back to 25 MHz {}", if r.is_err() { "failed" } else { "left the chip silent" }),
        }
    }

    #[cfg(feature = "pi5")]
    fn try_dma(&mut self) {
        if let Err(why) = self.sd.dma_start() {
            println!("wifi: SDIO DMA is off ({why}); using programmed I/O");
            return;
        }
        let n = HS_TEST.min(self.ram_size as usize & !3);
        let (a, b) = (pattern(n, 0x85EB_CA6B), pattern(n, 0xC2B2_AE35));
        let mut back = alloc::vec![0u8; n];
        let base = self.ram_base;
        let mut check = || -> Result<()> {
            self.sd.set_dma(true);
            self.ram_write(base, &a)?;
            self.sd.set_dma(false);
            self.ram_read(base, &mut back)?;
            if back != a {
                return Err(format!("{} of {n} bytes written by DMA came back different", diff(&back, &a)));
            }
            self.ram_write(base, &b)?;
            self.sd.set_dma(true);
            self.ram_read(base, &mut back)?;
            if back != b {
                return Err(format!("{} of {n} bytes read by DMA came back different", diff(&back, &b)));
            }
            Ok(())
        };
        match if n == 0 { Err(String::from("no chip RAM to test it with")) } else { check() } {
            Ok(()) => {
                self.sd.set_dma(true);
                println!("wifi: SDIO DMA (ADMA2) on; {n} bytes checked each way");
            }
            Err(e) => {
                self.sd.dma_stop();
                self.window = u32::MAX;
                println!("wifi: SDIO DMA did not work ({e}); using programmed I/O");
            }
        }
    }

    pub fn f2_read(&mut self, buf: &mut [u8]) -> Result<()> {
        self.set_window(ENUM_BASE)?;
        io(self.sd.read(F2, (ENUM_BASE & (WINDOW - 1)) | ACCESS_32, false, buf))
    }

    pub fn f2_write(&mut self, buf: &[u8]) -> Result<()> {
        self.set_window(ENUM_BASE)?;
        io(self.sd.write(F2, (ENUM_BASE & (WINDOW - 1)) | ACCESS_32, true, buf))
    }

    pub fn rx_abort(&mut self) {
        let _ = self.sd.cmd52(true, 0, CCCR_ABORT, F2);
        let _ = self.f1_write8(FRAMECTRL, 1);
        for _ in 0..1000 {
            match (self.f1_read8(RFRAMEBCHI), self.f1_read8(RFRAMEBCLO)) {
                (Ok(0), Ok(0)) | (Err(_), _) | (_, Err(_)) => break,
                _ => {}
            }
        }
        let _ = self.write32(self.sdio + SD_TOSBMAILBOX, SMB_NAK);
    }

    fn prepare(&mut self) -> Result<()> {
        let want = HW_CLKREQ_OFF | ALP_REQ;
        self.f1_write8(CLKCSR, want)?;
        let got = self.f1_read8(CLKCSR)?;
        if got & !(ALP_AVAIL | HT_AVAIL) != want {
            return Err(format!("clock register wrote {want:#04x}, read {got:#04x}"));
        }
        self.wait_clock(ALP_AVAIL, 100_000, "the ALP clock")?;
        self.f1_write8(CLKCSR, HW_CLKREQ_OFF | FORCE_ALP)?;
        timer::delay_us(65);
        self.f1_write8(PULLUP, 0)
    }

    fn wait_clock(&mut self, bit: u8, us: u64, what: &str) -> Result<()> {
        let deadline = timer::deadline_us(us);
        loop {
            if self.f1_read8(CLKCSR)? & bit != 0 {
                return Ok(());
            }
            if timer::now() > deadline {
                return Err(format!("timed out waiting for {what}"));
            }
            timer::delay_us(100);
        }
    }

    fn scan_cores(&mut self) -> Result<()> {
        let mut erom = self.read32(ENUM_BASE + 0xFC)?;
        let end = erom + 0x1000;
        while erom < end {
            let v = self.read32(erom)?;
            erom += 4;
            if v & 0xF == 0xF {
                break;
            }
            if v & 0x1 == 0 || v & 0xF != 0x1 {
                continue;
            }
            let id = (v >> 8 & 0xFFF) as u16;
            let v2 = self.read32(erom)?;
            erom += 4;
            if v2 & 0xF != 0x1 {
                return Err(String::from("bad core descriptor in the chip's EROM"));
            }
            let (nmw, nsw, rev) = (v2 >> 14 & 0x1F, v2 >> 19 & 0x1F, (v2 >> 24) as u8);
            if nmw + nsw == 0 && id != CORE_PMU {
                continue;
            }
            if let Some((base, wrap)) = self.region(&mut erom, end)? {
                self.cores.push(Core { id, rev, base, wrap });
            }
        }
        if self.cores.is_empty() {
            return Err(String::from("no cores found in the chip's EROM"));
        }
        Ok(())
    }

    fn region(&mut self, erom: &mut u32, end: u32) -> Result<Option<(u32, u32)>> {
        let v = self.read32(*erom)?;
        let wraptype = match v & 0xF {
            0x3 => {
                *erom += 4;
                3
            }
            0x5 | 0xD => 2,
            _ => return Ok(None),
        };
        let (mut base, mut wrap) = (0, 0);
        while base == 0 || wrap == 0 {
            if *erom >= end {
                return Ok(None);
            }
            let v = self.read32(*erom)?;
            let kind = if v & 0xF & !0x8 == 0x5 { 0x5 } else { v & 0xF };
            match kind {
                0xF => return Ok(None),
                0x1 => return Ok(Some((base, wrap))),
                _ => {}
            }
            *erom += 4;
            if kind != 0x5 {
                continue;
            }
            if v & 0x8 != 0 {
                *erom += 4;
            }
            let sztype = v >> 4 & 3;
            if sztype == 3 {
                let sz = self.read32(*erom)?;
                *erom += 4;
                if sz & 0x8 != 0 {
                    *erom += 4;
                }
            }
            if sztype > 1 {
                continue;
            }
            let stype = v >> 6 & 3;
            if base == 0 && stype == 0 {
                base = v & 0xFFFF_F000;
            }
            if wrap == 0 && stype == wraptype {
                wrap = v & 0xFFFF_F000;
            }
        }
        Ok(Some((base, wrap)))
    }

    fn core(&self, id: u16) -> Option<Core> {
        self.cores.iter().copied().find(|c| c.id == id)
    }

    fn up(&mut self, c: Core) -> Result<bool> {
        let io = self.read32(c.wrap + IOCTL)?;
        let reset = self.read32(c.wrap + RESET_CTL)?;
        Ok(io & (IOCTL_FGC | IOCTL_CLK) == IOCTL_CLK && reset & 1 == 0)
    }

    fn disable(&mut self, c: Core, prereset: u32, reset: u32) -> Result<()> {
        if self.read32(c.wrap + RESET_CTL)? & 1 == 0 {
            self.write32(c.wrap + IOCTL, prereset | IOCTL_FGC | IOCTL_CLK)?;
            self.read32(c.wrap + IOCTL)?;
            self.write32(c.wrap + RESET_CTL, 1)?;
            timer::delay_us(20);
            let deadline = timer::deadline_us(300);
            while self.read32(c.wrap + RESET_CTL)? != 1 && timer::now() < deadline {}
        }
        self.write32(c.wrap + IOCTL, reset | IOCTL_FGC | IOCTL_CLK)?;
        self.read32(c.wrap + IOCTL).map(|_| ())
    }

    fn reset(&mut self, c: Core, prereset: u32, reset: u32, postreset: u32) -> Result<()> {
        self.disable(c, prereset, reset)?;
        for _ in 0..50 {
            if self.read32(c.wrap + RESET_CTL)? & 1 == 0 {
                break;
            }
            self.write32(c.wrap + RESET_CTL, 0)?;
            timer::delay_us(50);
        }
        self.write32(c.wrap + IOCTL, postreset | IOCTL_CLK)?;
        self.read32(c.wrap + IOCTL).map(|_| ())
    }

    fn set_passive(&mut self) -> Result<()> {
        if let Some(cr4) = self.core(CORE_CR4) {
            let halt = self.read32(cr4.wrap + IOCTL)? & CPUHALT;
            self.reset(cr4, halt, CPUHALT, CPUHALT)?;
            for d11 in self.cores.clone().into_iter().filter(|c| c.id == CORE_80211) {
                self.disable(d11, PHYRESET | PHYCLOCKEN, PHYCLOCKEN)?;
            }
            return Ok(());
        }
        let cm3 = self.core(CORE_CM3).ok_or("no ARM core (CM3 or CR4)")?;
        self.disable(cm3, 0, 0)?;
        if let Some(d11) = self.core(CORE_80211) {
            self.reset(d11, PHYRESET | PHYCLOCKEN, PHYCLOCKEN, PHYCLOCKEN)?;
        }
        let mem = self.core(CORE_MEM).ok_or("no SOCRAM core")?;
        self.reset(mem, 0, 0, 0)?;
        if self.chip == CHIP_43430 {
            self.write32(mem.base + 0x10, 3)?;
            self.write32(mem.base + 0x44, 0)?;
        }
        Ok(())
    }

    fn ram_info(&mut self) -> Result<()> {
        if let Some(cr4) = self.core(CORE_CR4) {
            let cap = self.read32(cr4.base + 0x04)?;
            let banks = (cap & 0xF) + (cap >> 4 & 0xF);
            for i in 0..banks {
                self.write32(cr4.base + 0x40, i)?;
                let info = self.read32(cr4.base + 0x44)?;
                let block = if info & 0x200 != 0 { 1024 } else { 8192 };
                self.ram_size += ((info & 0x7F) + 1) * block;
            }
            self.ram_base = match self.chip {
                CHIP_4345 => 0x19_8000,
                _ => return Err(format!("no RAM base known for chip {:x}", self.chip)),
            };
        } else {
            let mem = self.core(CORE_MEM).ok_or("no SOCRAM core")?;
            if !self.up(mem)? {
                self.reset(mem, 0, 0, 0)?;
            }
            let info = self.read32(mem.base)?;
            if mem.rev <= 7 || mem.rev == 12 {
                let (mut nb, size, lss) = (info >> 4 & 0xF, info & 0xF, info >> 20 & 0xF);
                if lss != 0 {
                    nb -= 1;
                }
                self.ram_size = nb * (1 << (size + 14));
                if lss != 0 {
                    self.ram_size += 1 << (lss - 1 + 14);
                }
            } else {
                let nb = if mem.rev >= 23 { info >> 4 & 0x1F } else { info >> 4 & 0xF };
                let mut raw = Vec::new();
                for i in 0..nb {
                    self.write32(mem.base + 0x10, i)?;
                    let bank = self.read32(mem.base + 0x40)?;
                    raw.push(format!("{bank:#x}"));
                    self.ram_size += ((bank & 0x7F) + 1) * 8192;
                }
                println!("wifi: SOCRAM rev {}, core info {info:#x}, banks {}", mem.rev, raw.join(" "));
            }
        }
        if self.ram_size == 0 || self.ram_size > 4 << 20 {
            return Err(format!("implausible chip RAM size {} bytes", self.ram_size));
        }
        Ok(())
    }

    fn attach_tail(&mut self) -> Result<()> {
        if self.core(CORE_SDIO).is_some_and(|c| c.rev >= 12) {
            let v = self.f1_read8(SLEEPCSR)?;
            if v & 1 == 0 {
                self.f1_write8(SLEEPCSR, v | 1)?;
            }
        }
        let ctrl = io(self.sd.cmd52(false, 0, CCCR_CARDCTRL, 0))?;
        io(self.sd.cmd52(true, 0, CCCR_CARDCTRL, ctrl | 2))?;
        let pmucontrol = self.pmu + 0x600;
        let v = self.read32(pmucontrol)?;
        self.write32(pmucontrol, v | 2 << 13)
    }

    pub fn download(&mut self, code: &[u8], nvram: &[u8]) -> Result<()> {
        if code.len() < 4 || code.len() as u32 + nvram.len() as u32 > self.ram_size {
            return Err(format!("firmware ({} bytes) does not fit the chip RAM", code.len()));
        }
        let rstvec = u32::from_le_bytes([code[0], code[1], code[2], code[3]]);
        self.ram_write(self.ram_base, code)?;
        self.ram_write(self.ram_base + self.ram_size - nvram.len() as u32, nvram)?;
        self.write32(self.sdio + SD_INTSTATUS, u32::MAX)?;
        if let Some(cr4) = self.core(CORE_CR4) {
            self.ram_write(0, &rstvec.to_le_bytes())?;
            self.reset(cr4, CPUHALT, 0, 0)
        } else {
            let mem = self.core(CORE_MEM).ok_or("no SOCRAM core")?;
            if !self.up(mem)? {
                return Err(String::from("SOCRAM core is down after reset"));
            }
            let cm3 = self.core(CORE_CM3).ok_or("no CM3 core")?;
            self.reset(cm3, 0, 0, 0)
        }
    }

    fn sr_capable(&mut self) -> Result<bool> {
        let caps = self.read32(self.pmu + 0x604)?;
        if caps & 0xFF < 17 {
            return Ok(false);
        }
        match self.chip {
            CHIP_4345 => {
                let pmu = self.pmu;
                self.write32(pmu + 0x650, 3)?;
                Ok(self.read32(pmu + 0x654)? & 4 != 0)
            }
            CHIP_43430 => Ok(self.read32(ENUM_BASE + 0x508)? != 0),
            _ => Ok(false),
        }
    }

    pub fn start(&mut self) -> Result<u64> {
        let start = timer::now();
        self.f1_write8(CLKCSR, HT_REQ)?;
        self.wait_clock(HT_AVAIL, 1_000_000, "the HT clock after starting the firmware")?;
        let save = self.f1_read8(CLKCSR)?;
        self.f1_write8(CLKCSR, save | FORCE_HT)?;
        self.write32(self.sdio + SD_TOSBMAILBOXDATA, PROTOCOL_VERSION)?;
        io(self.sd.enable(F2, 3_000_000, "the firmware to enable SDIO function 2"))?;
        self.write32(self.sdio + SD_HOSTINTMASK, HOSTINTMASK)?;
        if self.chip == CHIP_4345 {
            self.f1_write8(WATERMARK, 0x60)?;
            let devctl = self.f1_read8(DEVCTL)?;
            self.f1_write8(DEVCTL, devctl | 0x10)?;
            self.f1_write8(MESBUSY, 0x50 | 0x80)?;
        } else {
            self.f1_write8(WATERMARK, 8)?;
        }
        if self.sr_capable()? {
            let wake = self.f1_read8(WAKEUPCTRL)?;
            self.f1_write8(WAKEUPCTRL, wake | 2)?;
            io(self.sd.cmd52(true, 0, CCCR_CARDCAP, 0x06))?;
            self.f1_write8(CLKCSR, FORCE_HT)?;
        } else {
            self.f1_write8(CLKCSR, save)?;
        }
        Ok(timer::ticks_to_us(timer::now() - start) / 1000)
    }
}

#[cfg(feature = "pi5")]
fn pattern(n: usize, mul: u32) -> Vec<u8> {
    (0..n as u32).map(|i| (i.wrapping_mul(mul) >> 24) as u8 ^ i as u8).collect()
}

#[cfg(feature = "pi5")]
fn diff(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).filter(|(x, y)| x != y).count()
}
