use crate::dma;
use crate::framebuffer::Framebuffer;
#[cfg(not(feature = "virt"))]
use crate::mailbox;
use crate::mmu::{Memory, Region};

const _: () = assert!(
    cfg!(feature = "pi3") as u8 + cfg!(feature = "pi4") as u8 + cfg!(feature = "pi5") as u8 + cfg!(feature = "virt") as u8
        == 1,
    "enable exactly one board feature: pi3, pi4, pi5 or virt"
);

#[cfg(feature = "pi3")]
mod consts {
    pub const SOC: &str = "Broadcom BCM2837B0";
    pub const BUILD: &str = "Pi 3";
    pub const PERIPHERAL_BASE: usize = 0x3F00_0000;
    pub const MAILBOX_BASE: usize = PERIPHERAL_BASE + 0xB880;
    pub const UART_BASE: usize = PERIPHERAL_BASE + 0x20_1000;
    pub const GPIO_BASE: usize = PERIPHERAL_BASE + 0x20_0000;
    pub const USB_BASE: usize = PERIPHERAL_BASE + 0x98_0000;
    pub const PM_BASE: usize = PERIPHERAL_BASE + 0x10_0000;
    pub const LOCAL_BASE: usize = 0x4000_0000;
    pub const RAM_START: u64 = 0;
    pub const DEVICE_RANGES: [(u64, u64); 1] = [(0x3F00_0000, 0x4020_0000)];
}

#[cfg(feature = "pi4")]
mod consts {
    pub const SOC: &str = "Broadcom BCM2711";
    pub const BUILD: &str = "Pi 4";
    pub const PERIPHERAL_BASE: usize = 0xFE00_0000;
    pub const MAILBOX_BASE: usize = PERIPHERAL_BASE + 0xB880;
    pub const PM_BASE: usize = PERIPHERAL_BASE + 0x10_0000;
    pub const UART_BASE: usize = PERIPHERAL_BASE + 0x20_1000;
    pub const GPIO_BASE: usize = PERIPHERAL_BASE + 0x20_0000;
    pub const GICD_BASE: usize = 0xFF84_1000;
    pub const GICC_BASE: usize = 0xFF84_2000;
    pub const PCIE_BASE: usize = 0xFD50_0000;
    pub const PCIE_WINDOW_CPU: u64 = 0x6_0000_0000;
    pub const PCIE_WINDOW_BUS: u64 = 0xF800_0000;
    pub const PCIE_WINDOW_SIZE: u64 = 0x400_0000;
    pub const RAM_START: u64 = 0;
    pub const DEVICE_RANGES: [(u64, u64); 2] =
        [(0xFC00_0000, 0x1_0000_0000), (PCIE_WINDOW_CPU, PCIE_WINDOW_CPU + PCIE_WINDOW_SIZE)];
}

#[cfg(feature = "pi5")]
mod consts {
    pub const SOC: &str = "Broadcom BCM2712";
    pub const BUILD: &str = "Pi 5";
    pub const PERIPHERAL_BASE: usize = 0x10_7C00_0000;
    pub const MAILBOX_BASE: usize = PERIPHERAL_BASE + 0x1_3880;
    pub const PM_BASE: usize = PERIPHERAL_BASE + 0x120_0000;
    pub const UART_BASE: usize = PERIPHERAL_BASE + 0x100_1000;
    pub const GICD_BASE: usize = PERIPHERAL_BASE + 0x3FF_9000;
    pub const GICC_BASE: usize = PERIPHERAL_BASE + 0x3FF_A000;
    pub const SOC_STEPPING: usize = 0x10_0150_4004;
    pub const PCIE_RP1_BASE: usize = 0x10_0012_0000;
    pub const XHCI_BASES: [usize; 2] = [0x1F_0020_0000, 0x1F_0030_0000];
    pub const RP1_PERIPHERALS: usize = 0x1F_0000_0000;
    pub const RAM_START: u64 = 0;
    pub const DEVICE_RANGES: [(u64, u64); 2] =
        [(0x10_0000_0000, 0x10_8000_0000), (0x1F_0000_0000, 0x1F_4000_0000)];
}

#[cfg(feature = "virt")]
mod consts {
    pub const SOC: &str = "QEMU virt (Cortex-A72)";
    pub const BUILD: &str = "virt test board";
    pub const UART_BASE: usize = 0x0900_0000;
    pub const GICD_BASE: usize = 0x0800_0000;
    pub const GICC_BASE: usize = 0x0801_0000;
    pub const ECAM_BASE: usize = 0x3F00_0000;
    pub const PCIE_MMIO: u64 = 0x1000_0000;
    pub const RAM_START: u64 = 0x4000_0000;
    pub const RAM_SIZE: u64 = 512 << 20;
    pub const RAM_MAX: u64 = 3 << 30;
    pub const DEVICE_RANGES: [(u64, u64); 1] = [(0, 0x4000_0000)];
}

pub use consts::*;

const FALLBACK_RAM_SIZE: u64 = 256 << 20;
#[cfg(not(feature = "virt"))]
const EARLY_COLOUR: u32 = 0x0030_3848;
const BLOCK: u64 = 2 << 20;
pub const MAX_REGIONS: usize = 6;

pub struct Info {
    pub revision: u32,
    pub ram_end: u64,
    pub framebuffer: Option<Framebuffer>,
    pub display_error: Option<(&'static str, Framebuffer)>,
    pub display: Option<crate::display::Report>,
}

#[cfg(not(feature = "virt"))]
pub fn probe() -> Info {
    let revision = mailbox::board_revision().unwrap_or(0);
    let ram_end = mailbox::arm_memory()
        .map(|(base, size)| (base as u64 + size as u64) & !(BLOCK - 1))
        .filter(|&end| end > 0)
        .unwrap_or(RAM_START + FALLBACK_RAM_SIZE);
    let (result, display) = Framebuffer::allocate(ram_end);
    let (framebuffer, display_error) = match result {
        Ok(fb) => (Some(fb), None),
        Err(why) => (None, Some(why)),
    };
    crate::v3d::probe(ram_end);
    Info { revision, ram_end, framebuffer, display_error, display: Some(display) }
}

#[cfg(not(feature = "virt"))]
pub fn clear_screen(info: &Info) {
    if let Some(fb) = &info.framebuffer {
        fb.fill(EARLY_COLOUR);
    }
}

#[cfg(feature = "virt")]
pub fn clear_screen(_info: &Info) {}

#[cfg(feature = "virt")]
pub fn probe() -> Info {
    let _ = FALLBACK_RAM_SIZE;
    crate::v3d::probe(RAM_START + RAM_SIZE);
    Info { revision: 0, ram_end: RAM_START + RAM_SIZE, framebuffer: None, display_error: None, display: None }
}

pub fn regions(info: &Info) -> [Region; MAX_REGIONS] {
    let mut regions = [Region::EMPTY; MAX_REGIONS];
    let mut n = 0;
    for &(start, end) in DEVICE_RANGES.iter() {
        regions[n] = Region { start, end, kind: Memory::Device };
        n += 1;
    }
    if let Some(fb) = &info.framebuffer {
        let start = fb.base as u64 & !(BLOCK - 1);
        let end = (fb.base as u64 + fb.size as u64).next_multiple_of(BLOCK);
        regions[n] = Region { start, end, kind: Memory::NonCacheable };
        n += 1;
    }
    let (dma_start, dma_end) = dma::pool_range();
    regions[n] = Region { start: dma_start, end: dma_end, kind: Memory::NonCacheable };
    n += 1;
    if let Some((start, end)) = crate::v3d::memory() {
        regions[n] = Region { start, end, kind: Memory::NonCacheable };
        n += 1;
    }
    regions[n] = Region { start: RAM_START, end: info.ram_end, kind: Memory::Normal };
    regions
}

#[cfg(feature = "virt")]
pub fn uart_irq() -> u32 {
    32 + 1
}

#[cfg(any(feature = "pi4", feature = "pi5"))]
pub fn uart_irq() -> u32 {
    #[cfg(feature = "pi5")]
    if bcm2712_d0() {
        return 32 + 120;
    }
    32 + 121
}

#[cfg(feature = "pi5")]
pub fn bcm2712_d0() -> bool {
    let stepping = unsafe { crate::mmio::Mmio::new(SOC_STEPPING) }.read(0);
    stepping >> 16 == 0x2712 && stepping & 0xff >= 0x30
}

#[cfg(feature = "virt")]
pub fn name(_revision: u32) -> &'static str {
    "QEMU virt test board"
}

#[cfg(not(feature = "virt"))]
pub fn name(revision: u32) -> &'static str {
    if revision & (1 << 23) == 0 {
        return "Raspberry Pi (old-style revision)";
    }
    match (revision >> 4) & 0xff {
        0x04 => "Raspberry Pi 2B",
        0x08 => "Raspberry Pi 3B",
        0x0a => "Raspberry Pi CM3",
        0x0d => "Raspberry Pi 3B+",
        0x0e => "Raspberry Pi 3A+",
        0x10 => "Raspberry Pi CM3+",
        0x11 => "Raspberry Pi 4B",
        0x13 => "Raspberry Pi 400",
        0x14 => "Raspberry Pi CM4",
        0x17 => "Raspberry Pi 5",
        0x18 => "Raspberry Pi CM5",
        0x19 => "Raspberry Pi 500",
        _ => "Raspberry Pi (unknown model)",
    }
}
