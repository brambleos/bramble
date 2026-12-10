use alloc::format;
use alloc::string::String;

use super::drm::{Caps, Events, Hw, Ident, Step, TfuRegs, Unit};

pub const HUB_UIFCFG: u32 = 0x004;
pub const HUB_IDENT0: u32 = 0x008;
pub const HUB_IDENT1: u32 = 0x00C;
pub const HUB_IDENT2: u32 = 0x010;
pub const HUB_IDENT3: u32 = 0x014;
pub const INT_STS: u32 = 0x050;
pub const INT_CLR: u32 = 0x058;
pub const INT_MSK_SET: u32 = 0x060;
pub const INT_MSK_CLR: u32 = 0x064;
pub const MMUC_CONTROL: u32 = 0x1000;
pub const MMU_CTL: u32 = 0x1200;
pub const MMU_PT_PA_BASE: u32 = 0x1204;
pub const MMU_VIO_ID: u32 = 0x122C;
pub const MMU_ILLEGAL_ADDR: u32 = 0x1230;
pub const MMU_VIO_ADDR: u32 = 0x1234;
pub const MMU_DEBUG_INFO: u32 = 0x1238;

pub const CORE_IDENT0: u32 = 0x000;
pub const CORE_IDENT1: u32 = 0x004;
pub const CORE_IDENT2: u32 = 0x008;
pub const SLCACTL: u32 = 0x024;
pub const L2TCACTL: u32 = 0x030;
pub const L2TFLSTA: u32 = 0x034;
pub const L2TFLEND: u32 = 0x038;
pub const CT0CA: u32 = 0x110;
pub const CT1CA: u32 = 0x114;
pub const CT0RA: u32 = 0x118;
pub const CT1RA: u32 = 0x11C;
pub const CT0QTS: u32 = 0x15C;
pub const CT0QBA: u32 = 0x160;
pub const CT1QBA: u32 = 0x164;
pub const CT0QEA: u32 = 0x168;
pub const CT1QEA: u32 = 0x16C;
pub const CT0QMA: u32 = 0x170;
pub const CT0QMS: u32 = 0x174;
pub const PTB_BPOA: u32 = 0x308;
pub const PTB_BPOS: u32 = 0x30C;
pub const CSD_STATUS: u32 = 0x900;
pub const ERR_FDBGS: u32 = 0xF10;
pub const ERR_STAT: u32 = 0xF20;

pub const PM_GRAFX: u32 = 0x10C;
pub const PM_GRAFX_2712: u32 = 0x304;
pub const ASB_S_CTRL: u32 = 0x08;
pub const ASB_M_CTRL: u32 = 0x0C;
pub const ASB_BRDG_ID: u32 = 0x20;
pub const SMS_REE_CS: u32 = 0x000;
pub const SMS_TEE_CS: u32 = 0x400;

pub const PASSWORD: u32 = 0x5A00_0000;
pub const PM_KEEP: u32 = 0x00FF_FFFF;
pub const POWUP: u32 = 1 << 0;
pub const POWOK: u32 = 1 << 1;
pub const ISPOW: u32 = 1 << 2;
pub const ISFUNC: u32 = 1 << 5;
pub const V3DRSTN: u32 = 1 << 6;
pub const ISLAND_ON: u32 = POWUP | POWOK | ISPOW | ISFUNC;
pub const ASB_ID: u32 = 0x6272_6467;
pub const REQ_STOP: u32 = 1 << 0;
pub const ACK: u32 = 1 << 1;
pub const SMS_STATE: u32 = 0xF;
pub const SMS_IDLE: u32 = 0x0;
pub const SMS_ISOLATING: u32 = 0xA;
pub const SMS_RESETTING: u32 = 0xB;
pub const SMS_CLEAR_POWER_OFF: u32 = 1 << 29;
pub const SMS_RESET: u32 = 4;

pub const V3D_TAG: u32 = 0x0044_3356;
pub const WITH_MMU: u32 = 1 << 8;
pub const MMU_SETUP: u32 = 0x060D_0C01;
pub const TLB_CLEAR: u32 = 1 << 2;
pub const TLB_CLEARING: u32 = 1 << 7;
pub const MMUC_ENABLE: u32 = 1 << 0;
pub const MMUC_FLUSH: u32 = 1 << 1;
pub const MMUC_FLUSHING: u32 = 1 << 2;
pub const ILLEGAL_ENABLE: u32 = 1 << 31;
pub const PTE_WRITEABLE: u32 = 1 << 29;
pub const PTE_VALID: u32 = 1 << 28;
pub const PTE_PFN: u32 = 0x00FF_FFFF;
pub const PFN_LIMIT_BITS: u32 = 36;
pub const L2TFLS: u32 = 1 << 0;
pub const L2T_CLEAN: u32 = 2 << 1;
pub const TMUWCF: u32 = 1 << 8;
pub const SLICE_INVALIDATE: u32 = 0x0F0F_0F0F;
pub const QTS_ENABLE: u32 = 1 << 1;
pub const TFU_IOC: u32 = 1 << 0;
pub const TFU_USECOEF: u32 = 1 << 31;
pub const GMP_STOP_REQ: u32 = 1 << 1;

pub const FRDONE: u32 = 1 << 0;
pub const FLDONE: u32 = 1 << 1;
pub const OUTOMEM: u32 = 1 << 2;
pub const CORE_GMPV: u32 = 1 << 5;
pub const TFUC: u32 = 1 << 1;
pub const MMU_CAP: u32 = 1 << 3;
pub const MMU_PTI: u32 = 1 << 4;
pub const MMU_WRV: u32 = 1 << 5;
pub const HUB_GMPV: u32 = 1 << 6;

pub const ASB_POLL_NS: u64 = 100_000;
pub const SLOW_POLL_NS: u64 = 100_000_000;
pub const RESET_HOLD_NS: u64 = 2_000;
pub const POLL_READS: u32 = 1 << 22;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Block {
    Hub,
    Core,
    Pm,
    Asb,
    Sms,
}

impl Block {
    pub fn in_gpu(self) -> bool {
        matches!(self, Block::Hub | Block::Core | Block::Sms)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Soc {
    Bcm2711,
    Bcm2712,
}

impl Soc {
    pub fn version(self) -> (u32, u32) {
        match self {
            Soc::Bcm2711 => (4, 2),
            Soc::Bcm2712 => (7, 1),
        }
    }

    pub fn tfu(self) -> u32 {
        match self {
            Soc::Bcm2711 => 0x400,
            Soc::Bcm2712 => 0x700,
        }
    }

    pub fn csd(self) -> u32 {
        match self {
            Soc::Bcm2711 => 0x904,
            Soc::Bcm2712 => 0x930,
        }
    }

    pub fn csd_left(self) -> u32 {
        match self {
            Soc::Bcm2711 => 0x930,
            Soc::Bcm2712 => 0x968,
        }
    }

    pub fn csd_done(self) -> u32 {
        match self {
            Soc::Bcm2711 => 1 << 7,
            Soc::Bcm2712 => 1 << 6,
        }
    }

    pub fn core_ints(self) -> u32 {
        match self {
            Soc::Bcm2711 => FRDONE | FLDONE | OUTOMEM | CORE_GMPV | 1 << 7,
            Soc::Bcm2712 => FRDONE | FLDONE | OUTOMEM | 1 << 6,
        }
    }

    pub fn hub_ints(self) -> u32 {
        match self {
            Soc::Bcm2711 => TFUC | MMU_CAP | MMU_PTI | MMU_WRV,
            Soc::Bcm2712 => TFUC | MMU_CAP | MMU_PTI | MMU_WRV | HUB_GMPV,
        }
    }

    pub fn gmp(self) -> (Block, u32) {
        match self {
            Soc::Bcm2711 => (Block::Core, 0x800),
            Soc::Bcm2712 => (Block::Hub, 0x600),
        }
    }

    pub fn reset_reg(self) -> u32 {
        match self {
            Soc::Bcm2711 => PM_GRAFX,
            Soc::Bcm2712 => PM_GRAFX_2712,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refused(pub &'static str, pub u32);

pub trait Bus {
    fn read(&mut self, block: Block, offset: u32) -> u32;
    fn write(&mut self, block: Block, offset: u32, value: u32);
    fn now_ns(&mut self) -> u64;
    fn clock(&mut self, on: bool) -> bool;
    fn barrier(&mut self);
    fn log(&mut self, line: &str);
}

pub struct Gpu<B: Bus> {
    pub bus: B,
    soc: Soc,
    ident: Ident,
    va_bits: u32,
    pa_bits: u32,
    up: bool,
    pub warning: Option<&'static str>,
}

impl<B: Bus> Gpu<B> {
    pub fn start(bus: B, soc: Soc) -> Result<Self, Refused> {
        let mut g = Gpu { bus, soc, ident: Ident::default(), va_bits: 32, pa_bits: 30, up: false, warning: None };
        g.power_on()?;
        if let Err(r) = g.identify() {
            let _ = g.power_off();
            return Err(r);
        }
        Ok(g)
    }

    pub fn va_bits(&self) -> u32 {
        self.va_bits
    }

    pub fn up(&self) -> bool {
        self.up
    }

    pub fn stop(&mut self) {
        self.mask();
        let _ = self.power_off();
    }

    fn get(&mut self, block: Block, offset: u32) -> u32 {
        if block.in_gpu() && !self.up {
            return u32::MAX;
        }
        self.bus.read(block, offset)
    }

    fn put(&mut self, block: Block, offset: u32, value: u32) {
        if block.in_gpu() && !self.up {
            return;
        }
        self.bus.write(block, offset, value);
    }

    fn wait(&mut self, block: Block, offset: u32, done: impl Fn(u32) -> bool, limit: u64) -> Result<u32, u32> {
        let start = self.bus.now_ns();
        let mut v = 0;
        for _ in 0..POLL_READS {
            v = self.get(block, offset);
            if done(v) {
                return Ok(v);
            }
            if self.bus.now_ns().saturating_sub(start) > limit {
                break;
            }
            core::hint::spin_loop();
        }
        Err(v)
    }

    fn delay(&mut self, ns: u64) {
        let start = self.bus.now_ns();
        for _ in 0..POLL_READS {
            if self.bus.now_ns().saturating_sub(start) >= ns {
                return;
            }
            core::hint::spin_loop();
        }
    }

    fn pm_reset(&mut self, release: bool) {
        let reg = self.soc.reset_reg();
        let v = self.bus.read(Block::Pm, reg);
        let v = if release { v | V3DRSTN } else { v & !V3DRSTN };
        self.bus.write(Block::Pm, reg, (v & PM_KEEP) | PASSWORD);
    }

    fn bridge(&mut self, reg: u32, stop: bool) -> Result<(), u32> {
        let v = self.bus.read(Block::Asb, reg);
        let v = if stop { v | REQ_STOP } else { v & !REQ_STOP };
        self.bus.write(Block::Asb, reg, (v & PM_KEEP) | PASSWORD);
        let want = if stop { ACK } else { 0 };
        self.wait(Block::Asb, reg, |v| v & ACK == want, ASB_POLL_NS).map(|_| ())
    }

    fn halt(&mut self) {
        self.up = false;
        self.bus.clock(false);
        self.pm_reset(false);
    }

    fn power_on(&mut self) -> Result<(), Refused> {
        let island = self.bus.read(Block::Pm, PM_GRAFX);
        if island & ISLAND_ON != ISLAND_ON {
            return Err(Refused("the firmware has not powered the GRAFX island", island));
        }
        match self.soc {
            Soc::Bcm2711 => self.power_on_2711(),
            Soc::Bcm2712 => self.power_on_2712(),
        }
    }

    fn power_on_2711(&mut self) -> Result<(), Refused> {
        let id = self.bus.read(Block::Asb, ASB_BRDG_ID);
        if id != ASB_ID {
            return Err(Refused("the V3D bridge did not answer", id));
        }
        if !self.bus.clock(true) {
            self.bus.clock(false);
            return Err(Refused("the firmware did not start the V3D clock", 0));
        }
        self.delay(RESET_HOLD_NS);
        self.bus.clock(false);
        self.pm_reset(true);
        if !self.bus.clock(true) {
            self.halt();
            return Err(Refused("the firmware did not start the V3D clock", 0));
        }
        let reset = self.bus.read(Block::Pm, PM_GRAFX);
        if reset & V3DRSTN == 0 {
            self.halt();
            return Err(Refused("the V3D stayed in reset", reset));
        }
        if let Err(v) = self.bridge(ASB_M_CTRL, false) {
            self.halt();
            return Err(Refused("the V3D bridge master did not open", v));
        }
        if let Err(v) = self.bridge(ASB_S_CTRL, false) {
            let _ = self.bridge(ASB_M_CTRL, true);
            self.halt();
            return Err(Refused("the V3D bridge slave did not open", v));
        }
        let open = self.bus.read(Block::Asb, ASB_M_CTRL) | self.bus.read(Block::Asb, ASB_S_CTRL);
        if open & (REQ_STOP | ACK) != 0 {
            let _ = self.bridge(ASB_S_CTRL, true);
            let _ = self.bridge(ASB_M_CTRL, true);
            self.halt();
            return Err(Refused("the V3D bridge did not open", open));
        }
        self.up = true;
        Ok(())
    }

    fn power_on_2712(&mut self) -> Result<(), Refused> {
        if !self.bus.clock(true) {
            self.bus.clock(false);
            return Err(Refused("the firmware did not start the V3D clock", 0));
        }
        self.delay(RESET_HOLD_NS);
        self.pm_reset(true);
        let reset = self.bus.read(Block::Pm, PM_GRAFX_2712);
        if reset & V3DRSTN == 0 {
            self.halt();
            return Err(Refused("the V3D stayed in reset", reset));
        }
        self.up = true;
        self.put(Block::Sms, SMS_TEE_CS, SMS_CLEAR_POWER_OFF);
        if let Err(v) = self.wait(Block::Sms, SMS_TEE_CS, |v| v & SMS_STATE == SMS_IDLE, SLOW_POLL_NS) {
            self.halt();
            return Err(Refused("the V3D state manager did not power it up", v));
        }
        if !self.sms_reset() {
            self.warning = Some("the V3D state manager was slow to finish a reset");
        }
        Ok(())
    }

    fn sms_reset(&mut self) -> bool {
        self.put(Block::Sms, SMS_REE_CS, SMS_RESET);
        self.wait(Block::Sms, SMS_REE_CS, |v| !matches!(v & SMS_STATE, SMS_ISOLATING | SMS_RESETTING), SLOW_POLL_NS).is_ok()
    }

    fn power_off(&mut self) -> Result<(), &'static str> {
        if !self.up {
            return Ok(());
        }
        if self.soc == Soc::Bcm2711 {
            if self.bridge(ASB_S_CTRL, true).is_err() {
                self.up = self.reopen();
                return Err("the V3D bridge slave did not stop");
            }
            if self.bridge(ASB_M_CTRL, true).is_err() {
                self.up = self.reopen();
                return Err("the V3D bridge master did not stop");
            }
        }
        self.halt();
        Ok(())
    }

    fn reopen(&mut self) -> bool {
        let master = self.bridge(ASB_M_CTRL, false).is_ok();
        let slave = self.bridge(ASB_S_CTRL, false).is_ok();
        let open = self.bus.read(Block::Asb, ASB_M_CTRL) | self.bus.read(Block::Asb, ASB_S_CTRL);
        master && slave && open & (REQ_STOP | ACK) == 0
    }

    fn identify(&mut self) -> Result<(), Refused> {
        let hub1 = self.get(Block::Hub, HUB_IDENT1);
        let (tver, rev) = (hub1 & 0xF, (hub1 >> 4) & 0xF);
        if (tver, rev) != self.soc.version() {
            return Err(Refused("the GPU is not the V3D this board should have", hub1));
        }
        if (hub1 >> 8) & 0xF == 0 {
            return Err(Refused("the V3D reports no cores", hub1));
        }
        let hub2 = self.get(Block::Hub, HUB_IDENT2);
        if hub2 & WITH_MMU == 0 {
            return Err(Refused("the V3D reports no MMU", hub2));
        }
        let core0 = self.get(Block::Core, CORE_IDENT0);
        if core0 >> 24 != tver || core0 & 0x00FF_FFFF != V3D_TAG {
            return Err(Refused("core 0 of the V3D did not answer", core0));
        }
        let core1 = self.get(Block::Core, CORE_IDENT1);
        if core1 & 0xF != rev || (core1 >> 4) & 0xF == 0 || (core1 >> 8) & 0xF == 0 {
            return Err(Refused("core 0 of the V3D reports no QPUs", core1));
        }
        let debug = self.get(Block::Hub, MMU_DEBUG_INFO);
        self.pa_bits = 30 + ((debug >> 8) & 0xF);
        self.va_bits = 30 + ((debug >> 4) & 0xF);
        let hub = [HUB_IDENT0, HUB_IDENT1, HUB_IDENT2, HUB_IDENT3].map(|r| self.get(Block::Hub, r));
        let core2 = self.get(Block::Core, CORE_IDENT2);
        self.ident = Ident { uifcfg: self.get(Block::Hub, HUB_UIFCFG), hub, core: [core0, core1, core2] };
        Ok(())
    }

    fn unmask(&mut self) {
        let (core, hub) = (self.soc.core_ints(), self.soc.hub_ints());
        self.put(Block::Core, INT_CLR, core);
        self.put(Block::Hub, INT_CLR, hub);
        self.put(Block::Core, INT_MSK_SET, !core);
        self.put(Block::Core, INT_MSK_CLR, core);
        self.put(Block::Hub, INT_MSK_SET, !hub);
        self.put(Block::Hub, INT_MSK_CLR, hub);
    }

    fn mask(&mut self) {
        let (core, hub) = (self.soc.core_ints(), self.soc.hub_ints());
        self.put(Block::Core, INT_MSK_SET, u32::MAX);
        self.put(Block::Hub, INT_MSK_SET, u32::MAX);
        self.put(Block::Core, INT_CLR, core);
        self.put(Block::Hub, INT_CLR, hub);
    }

    fn l2t(&mut self, value: u32) -> Result<(), &'static str> {
        if self.soc == Soc::Bcm2711 {
            self.wait(Block::Core, L2TCACTL, |v| v & L2TFLS == 0, SLOW_POLL_NS).map_err(|_| "the L2T cache stayed busy")?;
        }
        self.put(Block::Core, L2TCACTL, value);
        Ok(())
    }

    fn invalidate(&mut self) -> Result<(), &'static str> {
        self.l2t(L2TFLS)?;
        self.put(Block::Core, SLCACTL, SLICE_INVALIDATE);
        Ok(())
    }

    fn clean(&mut self) -> Result<(), &'static str> {
        self.l2t(TMUWCF)?;
        self.wait(Block::Core, L2TCACTL, |v| v & TMUWCF == 0, SLOW_POLL_NS).map_err(|_| "the TMU write combiner did not drain")?;
        self.l2t(L2T_CLEAN | L2TFLS)?;
        self.wait(Block::Core, L2TCACTL, |v| v & L2TFLS == 0, SLOW_POLL_NS).map_err(|_| "the L2T cache did not clean")?;
        Ok(())
    }

    fn tfu(&mut self, r: &TfuRegs) {
        let base = self.soc.tfu();
        let v71 = self.soc == Soc::Bcm2712;
        let ioa = base + if v71 { 0x20 } else { 0x1C };
        self.put(Block::Hub, base + 0x0C, r.iia);
        self.put(Block::Hub, base + 0x14, r.iis);
        self.put(Block::Hub, base + 0x10, r.ica);
        self.put(Block::Hub, base + 0x18, r.iua);
        self.put(Block::Hub, ioa, r.ioa);
        if v71 {
            self.put(Block::Hub, base + 0x1C, r.ioc);
        }
        self.put(Block::Hub, ioa + 4, r.ios);
        self.put(Block::Hub, ioa + 8, r.coef[0]);
        if v71 || r.coef[0] & TFU_USECOEF != 0 {
            for (i, &c) in r.coef.iter().enumerate().skip(1) {
                self.put(Block::Hub, ioa + 8 + 4 * i as u32, c);
            }
        }
        self.bus.barrier();
        self.put(Block::Hub, base + 0x08, r.icfg | TFU_IOC);
    }

    fn master(&self, id: u32) -> &'static str {
        match self.soc {
            Soc::Bcm2711 => match id & 0xFF {
                0x00..=0x1F => "L2T",
                0x20 => "PTB",
                0x40 => "PSE",
                0x60..=0x7F => "TLB",
                0x80..=0x87 => "CLE",
                0xA0 => "TFU",
                0xC0..=0xDF => "MMU",
                0xE0 => "GMP",
                _ => "unknown unit",
            },
            Soc::Bcm2712 => match id & 0x7F {
                0x00..=0x2F => "L2T",
                0x30..=0x37 => "CLE",
                0x38 => "PTB",
                0x39 => "PSE",
                0x3A => "CSD",
                0x40..=0x5F => "TLB",
                0x60..=0x6F => "MMU",
                0x7C | 0x7D => "TFU",
                0x7F => "GMP",
                _ => "unknown unit",
            },
        }
    }

    fn mmu_fault(&mut self, status: u32) -> String {
        let id = self.get(Block::Hub, MMU_VIO_ID);
        let addr = self.get(Block::Hub, MMU_VIO_ADDR) as u64;
        let ctl = self.get(Block::Hub, MMU_CTL);
        self.put(Block::Hub, MMU_CTL, ctl);
        let va = if self.va_bits > 32 { addr << (self.va_bits - 32) } else { addr };
        let kind = if status & MMU_WRV != 0 {
            "a write to a read-only page"
        } else if status & MMU_PTI != 0 {
            "an access to an unmapped page"
        } else {
            "an access past the address cap"
        };
        format!("{kind} at {va:#x} by the {} (AXI ID {id:#x})", self.master(id))
    }
}

impl<B: Bus> Hw for Gpu<B> {
    fn ident(&self) -> Ident {
        self.ident
    }

    fn caps(&self) -> Caps {
        Caps { tfu: true, csd: true, clean: true }
    }

    fn reach(&self) -> u64 {
        1 << self.pa_bits.min(PFN_LIMIT_BITS)
    }

    fn pte(&self, bus: u64) -> u32 {
        PTE_VALID | PTE_WRITEABLE | ((bus >> 12) as u32 & PTE_PFN)
    }

    fn pte_none(&self) -> u32 {
        0
    }

    fn setup(&mut self, table_bus: u64, scratch_bus: u64) -> Result<(), &'static str> {
        if !self.up {
            return Err("the GPU is powered off");
        }
        if !table_bus.is_multiple_of(4096) || !scratch_bus.is_multiple_of(4096) || table_bus.max(scratch_bus) >= self.reach() {
            return Err("its page table lies outside what the GPU can reach");
        }
        self.put(Block::Core, L2TFLSTA, 0);
        self.put(Block::Core, L2TFLEND, u32::MAX);
        let (block, gmp) = self.soc.gmp();
        let cfg = self.get(block, gmp + 4);
        if cfg & GMP_STOP_REQ != 0 {
            self.put(block, gmp + 4, cfg & !GMP_STOP_REQ);
        }
        self.put(Block::Hub, MMU_PT_PA_BASE, (table_bus >> 12) as u32);
        self.put(Block::Hub, MMU_CTL, MMU_SETUP);
        self.put(Block::Hub, MMU_ILLEGAL_ADDR, ILLEGAL_ENABLE | (scratch_bus >> 12) as u32);
        self.put(Block::Hub, MMUC_CONTROL, MMUC_ENABLE);
        self.unmask();
        Ok(())
    }

    fn flush_tlb(&mut self) -> Result<(), &'static str> {
        if !self.up {
            return Err("the GPU is powered off");
        }
        self.bus.barrier();
        self.put(Block::Hub, MMUC_CONTROL, MMUC_FLUSH | MMUC_ENABLE);
        self.wait(Block::Hub, MMUC_CONTROL, |v| v & MMUC_FLUSHING == 0, SLOW_POLL_NS).map_err(|_| "the MMU cache did not flush")?;
        let ctl = self.get(Block::Hub, MMU_CTL);
        self.put(Block::Hub, MMU_CTL, ctl | TLB_CLEAR);
        self.wait(Block::Hub, MMU_CTL, |v| v & TLB_CLEARING == 0, SLOW_POLL_NS).map_err(|_| "the TLB did not clear")?;
        Ok(())
    }

    fn start(&mut self, step: &Step) -> Result<bool, &'static str> {
        if !self.up {
            return Err("the GPU is powered off");
        }
        match *step {
            Step::Bin { start, end, qma, qms, qts } => {
                self.put(Block::Core, PTB_BPOS, 0);
                self.invalidate()?;
                if qma != 0 {
                    self.put(Block::Core, CT0QMA, qma);
                    self.put(Block::Core, CT0QMS, qms);
                }
                if qts != 0 {
                    self.put(Block::Core, CT0QTS, qts | QTS_ENABLE);
                }
                self.put(Block::Core, CT0QBA, start);
                self.bus.barrier();
                self.put(Block::Core, CT0QEA, end);
                Ok(false)
            }
            Step::Render { start, end } => {
                self.invalidate()?;
                self.put(Block::Core, CT1QBA, start);
                self.bus.barrier();
                self.put(Block::Core, CT1QEA, end);
                Ok(false)
            }
            Step::Tfu(r) => {
                self.tfu(&r);
                Ok(false)
            }
            Step::Csd(cfg) => {
                if cfg[..3].iter().any(|c| c >> 16 == 0) {
                    return Ok(true);
                }
                self.invalidate()?;
                let queued = self.soc.csd();
                for (i, &c) in cfg.iter().enumerate().skip(1) {
                    self.put(Block::Core, queued + 4 * i as u32, c);
                }
                if self.soc == Soc::Bcm2712 {
                    self.put(Block::Core, queued + 28, 0);
                }
                self.bus.barrier();
                self.put(Block::Core, queued, cfg[0]);
                Ok(false)
            }
            Step::Clean => {
                self.clean()?;
                Ok(true)
            }
        }
    }

    fn progress(&mut self, unit: Unit) -> Option<u64> {
        if !self.up {
            return None;
        }
        let pair = |g: &mut Self, ca: u32, ra: u32| g.get(Block::Core, ca) as u64 | (g.get(Block::Core, ra) as u64) << 32;
        match unit {
            Unit::Bin => Some(pair(self, CT0CA, CT0RA)),
            Unit::Render => Some(pair(self, CT1CA, CT1RA)),
            Unit::Csd => {
                let left = self.soc.csd_left();
                Some(self.get(Block::Core, left) as u64)
            }
            Unit::Tfu | Unit::Clean => None,
        }
    }

    fn events(&mut self) -> Events {
        let mut ev = Events::default();
        if !self.up {
            return ev;
        }
        let core = self.get(Block::Core, INT_STS);
        if core != 0 {
            self.put(Block::Core, INT_CLR, core);
        }
        if core & FLDONE != 0 {
            ev.done.push(Unit::Bin);
        }
        if core & FRDONE != 0 {
            ev.done.push(Unit::Render);
        }
        if core & self.soc.csd_done() != 0 {
            ev.done.push(Unit::Csd);
        }
        ev.out_of_memory = core & OUTOMEM != 0;
        if self.soc == Soc::Bcm2711 && core & CORE_GMPV != 0 {
            let at = self.get(Block::Core, 0x808);
            ev.fault = Some(format!("a GMP violation at {at:#x}"));
        }
        let hub = self.get(Block::Hub, INT_STS);
        if hub != 0 {
            self.put(Block::Hub, INT_CLR, hub);
        }
        if hub & TFUC != 0 {
            ev.done.push(Unit::Tfu);
        }
        if hub & (MMU_WRV | MMU_PTI | MMU_CAP) != 0 {
            ev.fault = Some(self.mmu_fault(hub));
        }
        if self.soc == Soc::Bcm2712 && hub & HUB_GMPV != 0 {
            let at = self.get(Block::Hub, 0x608);
            ev.fault = Some(format!("a GMP violation at {at:#x}"));
        }
        ev
    }

    fn give_memory(&mut self, va: u32, size: u32) {
        self.put(Block::Core, PTB_BPOA, va);
        self.put(Block::Core, PTB_BPOS, size);
    }

    fn refuse_memory(&mut self) {}

    fn reset(&mut self) -> Result<(), &'static str> {
        if self.up {
            let (err, dbg) = (self.get(Block::Core, ERR_STAT), self.get(Block::Core, ERR_FDBGS));
            self.bus.log(&format!("v3d: resetting the GPU, ERR_STAT {err:#x}, FDBGS {dbg:#x}"));
            self.mask();
            if self.soc == Soc::Bcm2712 && !self.sms_reset() {
                self.bus.log("v3d: the V3D state manager was slow to finish a reset");
            }
        }
        self.power_off()?;
        self.power_on().map_err(|r| r.0)?;
        let core0 = self.get(Block::Core, CORE_IDENT0);
        if core0 != self.ident.core[0] {
            let _ = self.power_off();
            return Err("the GPU answered differently after a reset");
        }
        Ok(())
    }

    fn quiesce(&mut self) {
        self.mask();
    }

    fn state(&mut self) -> String {
        if !self.up {
            return String::from("powered off");
        }
        let core = |g: &mut Self, r: u32| g.get(Block::Core, r);
        let (ct0, ra0, ct1, ra1) = (core(self, CT0CA), core(self, CT0RA), core(self, CT1CA), core(self, CT1RA));
        let (csd, err) = (core(self, CSD_STATUS), core(self, ERR_STAT));
        let tfu = self.soc.tfu();
        let tfu = self.get(Block::Hub, tfu);
        format!("CT0CA {ct0:#x}, CT0RA {ra0:#x}, CT1CA {ct1:#x}, CT1RA {ra1:#x}, CSD_STATUS {csd:#x}, TFU_CS {tfu:#x}, ERR_STAT {err:#x}")
    }
}
