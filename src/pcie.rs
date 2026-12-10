#![cfg_attr(not(feature = "pi4"), allow(dead_code))]

use core::ptr::{read_volatile, write_volatile};

#[allow(unused_imports)]
use crate::{board, timer};

const CLASS_XHCI: u32 = 0x0C_0330;
const CLASS_BRIDGE: u32 = 0x06_0400;
const COMMAND_MEMORY_MASTER: u16 = 0x0002 | 0x0004;

fn readable(addr: usize) -> bool {
    !crate::exception::probe_faults(addr as u64, false)
}

fn r32(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

fn w32(addr: usize, value: u32) {
    unsafe { write_volatile(addr as *mut u32, value) }
}

#[allow(dead_code)]
fn r8(addr: usize) -> u8 {
    unsafe { read_volatile(addr as *const u8) }
}

#[allow(dead_code)]
fn w8(addr: usize, value: u8) {
    unsafe { write_volatile(addr as *mut u8, value) }
}

fn r16(addr: usize) -> u16 {
    unsafe { read_volatile(addr as *const u16) }
}

fn w16(addr: usize, value: u16) {
    unsafe { write_volatile(addr as *mut u16, value) }
}

#[cfg(any(feature = "pi4", feature = "pi5"))]
mod brcm {
    pub const MISC_CTRL: usize = 0x4008;
    pub const WIN0_LO: usize = 0x400C;
    pub const WIN0_HI: usize = 0x4010;
    pub const RC_BAR1_LO: usize = 0x402C;
    pub const RC_BAR2_LO: usize = 0x4034;
    pub const RC_BAR2_HI: usize = 0x4038;
    pub const RC_BAR3_LO: usize = 0x403C;
    pub const STATUS: usize = 0x4068;
    pub const WIN0_BASE_LIMIT: usize = 0x4070;
    pub const WIN0_BASE_HI: usize = 0x4080;
    pub const WIN0_LIMIT_HI: usize = 0x4084;
    #[cfg(feature = "pi5")]
    pub const UBUS_BAR2_REMAP: usize = 0x40B4;
    #[cfg(feature = "pi5")]
    pub const UBUS_BAR2_REMAP_HI: usize = 0x40B8;
    pub const EXT_CFG_DATA: usize = 0x8000;
    pub const EXT_CFG_INDEX: usize = 0x9000;
    pub const STATUS_LINK_UP: u32 = (1 << 4) | (1 << 5);
    pub const STATUS_RC_MODE: u32 = 1 << 7;

    #[cfg(feature = "pi5")]
    pub fn window(rc: usize, win: usize) -> (u64, u64, u64) {
        let base_limit = super::r32(rc + WIN0_BASE_LIMIT + win * 4);
        let base_hi = super::r32(rc + WIN0_BASE_HI + win * 8) & 0xFF;
        let limit_hi = super::r32(rc + WIN0_LIMIT_HI + win * 8) & 0xFF;
        let base_mb = (base_hi as u64) << 12 | ((base_limit >> 4) & 0xFFF) as u64;
        let limit_mb = (limit_hi as u64) << 12 | (base_limit >> 20) as u64;
        let bus = (super::r32(rc + WIN0_HI + win * 8) as u64) << 32 | super::r32(rc + WIN0_LO + win * 8) as u64;
        (base_mb << 20, (limit_mb + 1) << 20, bus)
    }
}

#[cfg(feature = "pi4")]
pub fn start_vl805() -> Result<usize, &'static str> {
    use brcm::*;
    const RGR1_SW_INIT_1: usize = 0x9210;
    const HARD_DEBUG: usize = 0x4204;
    const INTR2_CPU: usize = 0x4300;
    const ID_VAL3: usize = 0x043C;
    const VENDOR_REG1: usize = 0x0188;
    const CAP: usize = 0x00AC;
    const INIT_GENERIC: u32 = 1 << 1;
    const PERST: u32 = 1 << 0;
    const SERDES_IDDQ: u32 = 1 << 27;
    const CLKREQ_DEBUG: u32 = 1 << 1;
    const DMA_LOG2: u32 = 32;

    let rc = board::PCIE_BASE;
    if [RGR1_SW_INIT_1, STATUS, MISC_CTRL, HARD_DEBUG].iter().any(|&r| !readable(rc + r)) {
        return Err("PCIe controller registers do not answer");
    }
    let update = |reg: usize, mask: u32, value: u32| {
        w32(rc + reg, (r32(rc + reg) & !mask) | (value & mask));
        r32(rc + reg);
    };

    update(RGR1_SW_INIT_1, INIT_GENERIC, INIT_GENERIC);
    update(RGR1_SW_INIT_1, PERST, PERST);
    timer::delay_us(200);
    update(RGR1_SW_INIT_1, INIT_GENERIC, 0);
    update(HARD_DEBUG, SERDES_IDDQ, 0);
    timer::delay_us(200);

    update(MISC_CTRL, (1 << 12) | (1 << 13) | (3 << 20), (1 << 12) | (1 << 13));
    w32(rc + RC_BAR2_LO, DMA_LOG2 - 15);
    w32(rc + RC_BAR2_HI, 0);
    update(MISC_CTRL, 0x1F << 27, (DMA_LOG2 - 15) << 27);
    update(RC_BAR1_LO, 0x1F, 0);
    update(RC_BAR3_LO, 0x1F, 0);
    w32(rc + INTR2_CPU + 0x08, u32::MAX);
    r32(rc + INTR2_CPU + 0x08);
    w32(rc + INTR2_CPU + 0x10, u32::MAX);
    r32(rc + INTR2_CPU + 0x10);
    w32(rc + CAP + 0x0C, (r32(rc + CAP + 0x0C) & !0xF) | 2);
    w16(rc + CAP + 0x30, (r16(rc + CAP + 0x30) & !0xF) | 2);

    update(RGR1_SW_INIT_1, PERST, 0);
    timer::delay_ms(100);
    let deadline = timer::deadline_us(100_000);
    while r32(rc + STATUS) & STATUS_LINK_UP != STATUS_LINK_UP {
        if timer::now() > deadline {
            return Err("PCIe link to the VL805 did not come up");
        }
        timer::delay_ms(5);
    }
    if r32(rc + STATUS) & STATUS_RC_MODE == 0 {
        return Err("PCIe controller is not in root complex mode");
    }

    let (cpu, size, bus) = (board::PCIE_WINDOW_CPU, board::PCIE_WINDOW_SIZE, board::PCIE_WINDOW_BUS);
    let (base_mb, limit_mb) = (cpu >> 20, (cpu + size - 1) >> 20);
    w32(rc + WIN0_LO, bus as u32);
    w32(rc + WIN0_HI, (bus >> 32) as u32);
    update(WIN0_BASE_LIMIT, 0xFFF0, ((base_mb & 0xFFF) as u32) << 4);
    update(WIN0_BASE_LIMIT, 0xFFF0_0000, ((limit_mb & 0xFFF) as u32) << 20);
    update(WIN0_BASE_HI, 0xFF, (base_mb >> 12) as u32);
    update(WIN0_LIMIT_HI, 0xFF, (limit_mb >> 12) as u32);
    update(ID_VAL3, 0xFF_FFFF, CLASS_BRIDGE);
    update(VENDOR_REG1, 0xC, 0);
    update(HARD_DEBUG, CLKREQ_DEBUG, CLKREQ_DEBUG);

    if r32(rc + 0x08) >> 8 != CLASS_BRIDGE || r8(rc + 0x0E) & 0x7F != 1 {
        return Err("PCIe root port is not a bridge");
    }
    w8(rc + 0x0C, 64 / 4);
    w8(rc + 0x19, 1);
    w8(rc + 0x1A, 1);
    w16(rc + 0x20, (bus >> 16) as u16);
    w16(rc + 0x22, (bus >> 16) as u16);
    w8(rc + 0x3E, 0x01);
    w8(rc + CAP + 0x1C, 0x10);
    w16(rc + 0x04, COMMAND_MEMORY_MASTER | 0x0040 | 0x0100);

    let device = 1 << 20;
    let firmware_loaded = crate::mailbox::notify_xhci_reset(device);
    w32(rc + EXT_CFG_INDEX, device);
    let conf = rc + EXT_CFG_DATA;
    if r32(conf + 0x08) >> 8 != CLASS_XHCI || r8(conf + 0x0E) & 0x7F != 0 {
        return Err(if firmware_loaded { "no xHCI controller behind PCIe" } else { "VL805 firmware not loaded" });
    }
    w8(conf + 0x0C, 64 / 4);
    w32(conf + 0x10, bus as u32 | 0x4);
    w32(conf + 0x14, (bus >> 32) as u32);
    w16(conf + 0x04, COMMAND_MEMORY_MASTER | 0x0040 | 0x0100);
    Ok(cpu as usize)
}

#[cfg(feature = "pi5")]
pub fn rp1_up() -> bool {
    use brcm::*;
    let rc = board::PCIE_RP1_BASE;
    let (first, last) = (board::RP1_PERIPHERALS as u64, board::RP1_PERIPHERALS as u64 + 0x10_0000);
    readable(rc + STATUS)
        && r32(rc + STATUS) & STATUS_LINK_UP == STATUS_LINK_UP
        && (0..4).any(|win| {
            let (start, end, _) = window(rc, win);
            start <= first && last <= end
        })
        && readable(board::RP1_PERIPHERALS + 0x1_8084)
}

#[cfg(feature = "pi5")]
pub fn rp1_maps(first: u64, last: u64) -> bool {
    use brcm::*;
    let rc = board::PCIE_RP1_BASE;
    rp1_up()
        && (0..4).any(|win| {
            let (start, end, _) = window(rc, win);
            start <= first && last <= end
        })
        && readable(first as usize)
}

#[cfg(feature = "pi5")]
pub fn rp1_dma_offset() -> Result<u64, &'static str> {
    use brcm::*;
    let rc = board::PCIE_RP1_BASE;
    if [STATUS, RC_BAR2_LO, WIN0_BASE_LIMIT].iter().any(|&r| !readable(rc + r)) {
        return Err("PCIe controller registers do not answer");
    }
    if r32(rc + STATUS) & STATUS_LINK_UP != STATUS_LINK_UP {
        return Err("PCIe link to RP1 is down; is pciex4_reset=0 in config.txt?");
    }
    let first = board::XHCI_BASES[0] as u64;
    let last = board::XHCI_BASES[board::XHCI_BASES.len() - 1] as u64 + 0x10_0000;
    if !(0..4).any(|win| {
        let (start, end, _) = window(rc, win);
        start <= first && last <= end
    }) {
        return Err("no PCIe window maps RP1's USB controllers");
    }
    let lo = r32(rc + RC_BAR2_LO);
    if lo & 0x1F == 0 {
        return Err("PCIe inbound window for RP1 DMA is not set up");
    }
    let bus = (r32(rc + RC_BAR2_HI) as u64) << 32 | (lo & !0x1F) as u64;
    let cpu = (r32(rc + UBUS_BAR2_REMAP_HI) as u64) << 32 | (r32(rc + UBUS_BAR2_REMAP) & !0xFFF) as u64;
    Ok(bus.wrapping_sub(cpu))
}

#[cfg(feature = "virt")]
pub fn find_xhci() -> Option<usize> {
    let ecam = board::ECAM_BASE;
    for device in 0..32 {
        let conf = ecam + (device << 15);
        if r32(conf) & 0xFFFF == 0xFFFF || r32(conf + 0x08) >> 8 != CLASS_XHCI {
            continue;
        }
        let bar = r32(conf + 0x10);
        w32(conf + 0x10, board::PCIE_MMIO as u32 | (bar & 0xF));
        if bar & 0x6 == 0x4 {
            w32(conf + 0x14, (board::PCIE_MMIO >> 32) as u32);
        }
        w16(conf + 0x04, r16(conf + 0x04) | COMMAND_MEMORY_MASTER);
        let _ = timer::now();
        return Some(board::PCIE_MMIO as usize);
    }
    None
}
