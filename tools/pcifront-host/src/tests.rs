//! The checks: each front end picks exactly its function, reads the right BAR,
//! refuses an unassigned one, leaves the command register with memory decode and
//! bus mastering on, I/O off and INTx disabled, and prefers MSI-X over MSI with
//! the caller's message.

use super::pci::{self, Config, Message};

// ---------------------------------------------------------------- fake config

/// One function in the fake bus: its config space bytes and the BARs it holds.
#[derive(Clone)]
pub struct Dev {
    pub bus: u8,
    pub dev: u8,
    pub func: u8,
    pub bytes: [u8; 256],
    /// What each BAR slot answers: the low dword and the upper dword of a
    /// 64-bit BAR.
    pub bars: [[u32; 2]; 8],
    /// The mask the slot answers to a sizing write of all ones.
    pub mask: [u32; 8],
}

impl Dev {
    pub fn new(bus: u8, dev: u8, func: u8, vendor: u16, device: u16, class: u32) -> Dev {
        let mut bytes = [0u8; 256];
        // Class register 0x08 read as a dword has the base class in its top
        // byte and the revision in its low byte, which in little-endian memory
        // puts the base class last: revision, programming interface, subclass,
        // base class (PCI Express 6.0 section 7.5.1.1). `class` is passed as
        // base:subclass:programming interface, so it is written big-endian.
        bytes[0x08] = class as u8; // revision
        bytes[0x09] = (class >> 8) as u8; // programming interface
        bytes[0x0A] = (class >> 16) as u8; // subclass
        bytes[0x0B] = (class >> 24) as u8; // base class
        bytes[0x00..0x02].copy_from_slice(&vendor.to_le_bytes());
        bytes[0x02..0x04].copy_from_slice(&device.to_le_bytes());
        // Command: I/O decode on (bit 0) and memory decode on (bit 1), to prove
        // the front ends switch I/O off. Status: capabilities present (bit 4).
        bytes[0x04..0x06].copy_from_slice(&0x0003u16.to_le_bytes());
        bytes[0x06..0x08].copy_from_slice(&0x0010u16.to_le_bytes());
        // Multifunction: several functions share this slot in the fake bus.
        bytes[0x0E] = 0x80;
        bytes[0x34] = 0x40; // capability list
        Dev { bus, dev, func, bytes, bars: [[0; 2]; 8], mask: [0; 8] }
    }

    /// A 64-bit memory BAR in `slot`. Its upper half is the next slot: that
    /// slot answers the address's upper dword, and the mask's while sized.
    pub fn bar64(&mut self, slot: usize, address: u64, size: u64) {
        let mask = (!(size - 1)) as u64;
        self.bars[slot][0] = (address as u32 & !0xF) | 0b0100;
        self.mask[slot] = mask as u32 & !0b1111 | 0b0100;
        self.bars[slot + 1][0] = (address >> 32) as u32;
        self.mask[slot + 1] = (mask >> 32) as u32;
    }

    /// A 32-bit memory BAR in `slot`.
    pub fn bar32(&mut self, slot: usize, address: u32, size: u64) {
        self.bars[slot][0] = address & !0xF;
        self.mask[slot] = ((!(size - 1)) as u32) & !0b1111;
    }

    /// An I/O BAR in `slot`, which no front end may take.
    pub fn bar_io(&mut self, slot: usize, address: u32) {
        self.bars[slot][0] = address | 1;
        self.mask[slot] = ((!(0x100 - 1)) as u32) & !0b11;
    }

    /// An unassigned 64-bit memory BAR.
    pub fn bar_unassigned(&mut self, slot: usize, size: u64) {
        let mask = (!(size - 1)) as u64;
        self.bars[slot][0] = 0b0100;
        self.mask[slot] = mask as u32 & !0b1111 | 0b0100;
        self.bars[slot + 1][0] = 0;
        self.mask[slot + 1] = (mask >> 32) as u32;
    }

    /// An MSI capability at `off`, 64-bit address, one vector.
    pub fn msi(&mut self, off: u8) {
        self.cap(off, 0x05 | ((1u32) << 23));
    }

    /// An MSI-X capability at `off`, `entries` vectors, table in `bar` at 0.
    pub fn msix_in(&mut self, off: u8, entries: u16, bar: u8) {
        self.cap(off, 0x11 | ((entries as u32 - 1) << 16));
        self.set(off as u16 + 4, u32::from(bar));
        self.set(off as u16 + 8, u32::from(bar) | 0x1000);
    }

    fn cap(&mut self, off: u8, dword: u32) {
        // Link the list: the previous capability's next pointer becomes this one.
        let mut next = self.bytes[0x34];
        if next == 0 {
            self.bytes[0x34] = off;
        } else {
            while self.bytes[next as usize + 1] != 0 {
                next = self.bytes[next as usize + 1];
            }
            self.bytes[next as usize + 1] = off;
        }
        self.set(off as u16, dword);
    }

    pub fn set(&mut self, off: u16, value: u32) {
        let at = (off & 0xFFC) as usize;
        self.bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    pub fn command(&self) -> u16 {
        u16::from_le_bytes([self.bytes[4], self.bytes[5]])
    }
}

#[derive(Clone)]
pub struct Bus {
    pub devices: Vec<Dev>,
}

impl Config for Bus {
    fn read32(&self, bus: u8, dev: u8, func: u8, off: u16) -> u32 {
        let at = (off & 0xFFC) as usize;
        for d in &self.devices {
            if d.bus != bus || d.dev != dev || d.func != func {
                continue;
            }
            if at == 0x0C {
                // Header type is read-only in a real function: it answers what
                // the fake was built with, not whatever a caller writes.
                return (d.bytes[0x0E] as u32) << 16 | d.bytes[0x0F] as u32;
            }
            if (0x10..0x30).contains(&at) {
                // A BAR slot answers the dword it holds. The scan writes all
                // ones, which the slot turns into its mask, reads the mask,
                // then writes firmware's address back, which the slot keeps.
                let slot = (at - 0x10) / 4;
                return d.bars[slot][0];
            }
            return u32::from_le_bytes([d.bytes[at], d.bytes[at + 1], d.bytes[at + 2], d.bytes[at + 3]]);
        }
        0xFFFF_FFFF
    }

    fn write32(&mut self, bus: u8, dev: u8, func: u8, off: u16, value: u32) {
        let at = (off & 0xFFC) as usize;
        for d in &mut self.devices {
            if d.bus != bus || d.dev != dev || d.func != func {
                continue;
            }
            if (0x10..0x30).contains(&at) {
                let slot = (at - 0x10) / 4;
                d.bars[slot][0] = if value == 0xFFFF_FFFF { d.mask[slot] } else { value };
                return;
            }
            d.bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
    }
}

/// The MSI-X table, in a static array so `pci::Reg` can point at it.
static mut TABLE: [u32; 32] = [0; 32];

fn window() -> pci::Reg {
    pci::Reg((&raw mut TABLE) as usize)
}

fn entry(n: usize) -> (u64, u32, u32) {
    unsafe {
        let at = (&raw const TABLE) as *const u32;
        let p = at.add(n * 4);
        ((*p as u64) | ((*p.add(1) as u64) << 32), *p.add(2), *p.add(3))
    }
}

/// A stand-in register block, so a front end's BAR can point at real memory:
/// the drivers read and write registers as they open, and a test must not touch
/// an address the host does not own.
#[repr(align(4096))]
struct Regs([u8; 64 * 1024]);

static mut REGS: Regs = Regs([0; 64 * 1024]);

/// The address the fake functions' BARs hold, so a driver can be opened over it.
fn regs_base() -> u64 {
    (&raw mut REGS) as u64
}

/// A second block for the ABAR. BAR5 is the last slot of a type 0 header, so a
/// 64-bit BAR there is sized as a 32-bit window: the fake's ABAR has to be an
/// address a 32-bit BAR can hold, and the host cannot place the first block
/// below 4 GiB.
#[repr(align(4096))]
struct Low([u8; 64 * 1024]);

static mut LOW: Low = Low([0; 64 * 1024]);

fn low_base() -> u32 {
    (&raw mut LOW) as u64 as u32
}

/// A page allocator that hands out one block of test memory, page aligned.
fn alloc_pages(_n: usize) -> Option<u64> {
    #[repr(align(4096))]
    struct Page([u8; 64 * 1024]);
    static mut POOL: Page = Page([0; 64 * 1024]);
    Some((&raw mut POOL) as u64)
}

// ------------------------------------------------------------------ the tests

/// Three functions plus decoys: an AHCI, an HD Audio controller, an RTL8111, a
/// USB controller, a SATA function without the AHCI interface and a Realtek NIC
/// of another model.
fn bus() -> (Bus, pci::Pci) {
    // Several functions share a slot, so every fake device advertises itself as
    // multifunction, as the real chipset's slot 0 does.
    // BAR5 is the last slot of a type 0 header, so a 64-bit BAR there is sized
    // as a 32-bit window; the controller's ABAR is a 32-bit memory BAR anyway.
    let mut ahci = Dev::new(0, 0x17, 0, 0x8086, 0x2822, 0x01_06_01_00);
    ahci.bar32(5, low_base(), 0x2000);
    ahci.msi(0x50);

    // Slot 0x1F holds a func 0 as well, so the scan walks its functions and
    // finds the audio controller at function 3.
    let hda0 = Dev::new(0, 0x1F, 0, 0x8086, 0x3197, 0x06_00_00_00);
    let mut hda = Dev::new(0, 0x1F, 3, 0x8086, 0x3198, 0x04_03_00_00);
    hda.bar64(0, regs_base(), 0x4000);
    hda.msi(0x50);

    let mut nic = Dev::new(0, 0x1C, 0, 0x10EC, 0x8168, 0x02_00_00_00);
    nic.bar_io(0, 0x3000);
    nic.bar64(2, regs_base(), 0x1000);
    nic.msix_in(0x50, 4, 2);

    // Decoys.
    let mut usb = Dev::new(0, 0x14, 0, 0x8086, 0x31A8, 0x0C_03_30_00);
    usb.bar64(0, regs_base(), 0x10000);
    let mut sata_ide = Dev::new(0, 0x17, 1, 0x8086, 0x2820, 0x01_01_80_00);
    sata_ide.bar32(4, regs_base() as u32, 0x1000);
    let mut other_nic = Dev::new(0, 0x1D, 0, 0x10EC, 0x8139, 0x02_00_00_00);
    other_nic.bar32(1, regs_base() as u32, 0x100);

    let devices = vec![ahci, hda0, hda, nic, usb, sata_ide, other_nic];
    let mut cfg = Bus { devices };
    let mut table = pci::Pci::new();
    table.scan(&mut cfg, 0, 0);
    (cfg, table)
}

#[test]
fn ahci_picks_only_the_ahci_function() {
    let (mut cfg, table) = bus();
    let found: Vec<_> = super::ahci_pci::functions(&table).map(|f| (f.dev, f.func, f.device)).collect();
    assert_eq!(found, vec![(0x17, 0, 0x2822)]);

    let (bar, size) = super::ahci_pci::enable(&mut cfg, super::ahci_pci::functions(&table).next().unwrap()).expect("enabled");
    assert_eq!(bar, u64::from(low_base()), "the ABAR is BAR5");
    assert_eq!(size, 0x2000);
    let command = cfg.devices[0].command();
    assert_ne!(command & pci::COMMAND_MEMORY, 0, "memory decode on");
    assert_ne!(command & pci::COMMAND_BUS_MASTER, 0, "bus mastering on");
    assert_eq!(command & pci::COMMAND_IO, 0, "I/O decode off");
    assert_ne!(command & pci::COMMAND_INTX_DISABLE, 0, "INTx disabled");
}

#[test]
fn ahci_refuses_an_unassigned_abar() {
    let mut dev = Dev::new(0, 0x17, 0, 0x8086, 0x2822, 0x01_06_01_00);
    dev.bar_unassigned(5, 0x2000);
    let mut cfg = Bus { devices: vec![dev] };
    let mut table = pci::Pci::new();
    table.scan(&mut cfg, 0, 0);
    let f = super::ahci_pci::functions(&table).next().expect("the function");
    assert_eq!(super::ahci_pci::enable(&mut cfg, f), Err(super::ahci_pci::Refusal::NoBar));
}

#[test]
fn ahci_programs_msi() {
    let (mut cfg, table) = bus();
    let f = super::ahci_pci::functions(&table).next().unwrap();
    super::ahci_pci::enable(&mut cfg, f).expect("enabled");
    let message = Message::to_core(1, 0x41);
    let interrupt = super::ahci_pci::program_interrupt(&mut cfg, f, None, message).expect("an interrupt");
    assert_eq!(interrupt, super::ahci_pci::Interrupt::Msi);
    let msi = f.caps.msi.expect("an MSI capability");
    assert_eq!(cfg.read32(f.bus, f.dev, f.func, msi.offset as u16 + 4), message.address as u32);
    assert_eq!(cfg.read32(f.bus, f.dev, f.func, msi.data()) as u16, message.data as u16);
    let control = (cfg.read32(f.bus, f.dev, f.func, msi.offset as u16) >> 16) as u16;
    assert_ne!(control & pci::MSI_ENABLE, 0, "MSI enabled");
}

#[test]
fn hda_picks_only_the_audio_function_and_bar0() {
    let (mut cfg, table) = bus();
    let found: Vec<_> = super::hda_pci::functions(&table).map(|f| (f.dev, f.func, f.device)).collect();
    assert_eq!(found, vec![(0x1F, 3, 0x3198)]);

    let f = super::hda_pci::functions(&table).next().unwrap();
    let (bar, size) = super::hda_pci::enable(&mut cfg, f).expect("enabled");
    assert_eq!(bar, regs_base(), "BAR0 holds the register block");
    assert_eq!(size, 0x4000);
    let command = cfg.devices[2].command();
    assert_ne!(command & pci::COMMAND_MEMORY, 0);
    assert_ne!(command & pci::COMMAND_BUS_MASTER, 0);
    assert_eq!(command & pci::COMMAND_IO, 0);
    assert_ne!(command & pci::COMMAND_INTX_DISABLE, 0);
}

#[test]
fn hda_refuses_a_64_bit_bar_that_was_never_assigned() {
    // Slot 0x1F holds a func 0 too, so the scan walks to function 3.
    let func0 = Dev::new(0, 0x1F, 0, 0x8086, 0x3197, 0x06_00_00_00);
    let mut dev = Dev::new(0, 0x1F, 3, 0x8086, 0x3198, 0x04_03_00_00);
    dev.bar_unassigned(0, 0x4000);
    let mut cfg = Bus { devices: vec![func0, dev] };
    let mut table = pci::Pci::new();
    table.scan(&mut cfg, 0, 0);
    let f = super::hda_pci::functions(&table).next().expect("the function");
    assert_eq!(super::hda_pci::enable(&mut cfg, f), Err(super::hda_pci::Refusal::NoBar));
}

#[test]
fn hda_programs_msi_when_there_is_no_msix() {
    let (mut cfg, table) = bus();
    let f = super::hda_pci::functions(&table).next().unwrap();
    super::hda_pci::enable(&mut cfg, f).expect("enabled");
    let message = Message::to_core(2, 0x52);
    assert_eq!(super::hda_pci::program_interrupt(&mut cfg, f, None, message), Some(super::hda_pci::Interrupt::Msi));
    let msi = f.caps.msi.expect("an MSI capability");
    assert_eq!(cfg.read32(f.bus, f.dev, f.func, msi.offset as u16 + 4), message.address as u32);
    assert_eq!(cfg.read32(f.bus, f.dev, f.func, msi.data()) as u16, message.data as u16);
}

#[test]
fn rtl8111_picks_only_its_device_and_bar2() {
    let (mut cfg, table) = bus();
    let found: Vec<_> = super::rtl_pci::functions(&table).map(|f| (f.dev, f.func, f.device)).collect();
    assert_eq!(found, vec![(0x1C, 0, 0x8168)], "the 8139 is a different model");

    let f = super::rtl_pci::functions(&table).next().unwrap();
    let (bar, size) = super::rtl_pci::enable(&mut cfg, f).expect("enabled");
    assert_eq!(bar, regs_base(), "BAR2 is the memory window; BAR0 is I/O");
    assert_eq!(size, 0x1000);
    let command = cfg.devices[3].command();
    assert_ne!(command & pci::COMMAND_MEMORY, 0);
    assert_ne!(command & pci::COMMAND_BUS_MASTER, 0);
    assert_eq!(command & pci::COMMAND_IO, 0, "I/O decode off even though BAR0 is I/O");
    assert_ne!(command & pci::COMMAND_INTX_DISABLE, 0);
}

#[test]
fn rtl8111_refuses_bar0() {
    let mut dev = Dev::new(0, 0x1C, 0, 0x10EC, 0x8168, 0x02_00_00_00);
    dev.bar_io(0, 0x3000);
    dev.bar_unassigned(2, 0x1000);
    let mut cfg = Bus { devices: vec![dev] };
    let mut table = pci::Pci::new();
    table.scan(&mut cfg, 0, 0);
    let f = super::rtl_pci::functions(&table).next().expect("the function");
    assert_eq!(super::rtl_pci::enable(&mut cfg, f), Err(super::rtl_pci::Refusal::NoBar));
}

#[test]
fn rtl8111_prefers_msix_over_msi() {
    let (mut cfg, table) = bus();
    let f = super::rtl_pci::functions(&table).next().unwrap();
    super::rtl_pci::enable(&mut cfg, f).expect("enabled");
    let message = Message::to_core(3, 0x63);
    let mut table_window = window();
    let interrupt = super::rtl_pci::program_interrupt(&mut cfg, f, Some(&mut table_window), message).expect("an interrupt");
    assert_eq!(interrupt, super::rtl_pci::Interrupt::Msix { entry: 0 });
    let (address, data, control) = entry(0);
    assert_eq!(address, message.address);
    assert_eq!(data, message.data);
    assert_eq!(control & 1, 0, "the entry is unmasked");
    let msix = f.caps.msix.expect("an MSI-X capability");
    let control = (cfg.read32(f.bus, f.dev, f.func, msix.offset as u16) >> 16) as u16;
    assert_ne!(control & pci::MSIX_ENABLE, 0, "MSI-X enabled");
    assert_eq!(control & pci::MSIX_FUNCTION_MASK, 0, "the function mask is clear");
}

#[test]
fn ahci_prefers_msix_over_msi() {
    let mut ahci = Dev::new(0, 0x17, 0, 0x8086, 0x2822, 0x01_06_01_00);
    ahci.bar32(5, low_base(), 0x2000);
    ahci.msix_in(0x50, 4, 5);
    let mut cfg = Bus { devices: vec![ahci] };
    let mut table = pci::Pci::new();
    table.scan(&mut cfg, 0, 0);
    let f = super::ahci_pci::functions(&table).next().expect("the function");
    super::ahci_pci::enable(&mut cfg, f).expect("enabled");
    let message = Message::to_core(1, 0x41);
    let mut window = window();
    assert_eq!(super::ahci_pci::program_interrupt(&mut cfg, f, Some(&mut window), message), Some(super::ahci_pci::Interrupt::Msix { entry: 0 }));
    assert_eq!(entry(0), (message.address, message.data, 0));
}

#[test]
fn hda_prefers_msix_over_msi() {
    let mut dev = Dev::new(0, 0x1F, 0, 0x8086, 0x3198, 0x04_03_00_00);
    dev.bar64(0, regs_base(), 0x4000);
    dev.msix_in(0x50, 8, 0);
    let mut cfg = Bus { devices: vec![dev] };
    let mut table = pci::Pci::new();
    table.scan(&mut cfg, 0, 0);
    let f = super::hda_pci::functions(&table).next().expect("the function");
    super::hda_pci::enable(&mut cfg, f).expect("enabled");
    let message = Message::to_core(2, 0x52);
    let mut window = window();
    assert_eq!(super::hda_pci::program_interrupt(&mut cfg, f, Some(&mut window), message), Some(super::hda_pci::Interrupt::Msix { entry: 0 }));
    assert_eq!(entry(0), (message.address, message.data, 0));
}

#[test]
fn rtl8111_attach_reports_the_function_it_took() {
    let (mut cfg, table) = bus();
    let mut window = window();
    let (nic, found) = super::rtl_pci::attach(&table, &mut cfg, Some(&mut window), Message::to_core(3, 0x63), [0x52, 0x54, 0x00, 0x12, 0x34, 0x56], "eth0", alloc_pages).expect("attached");
    let _ = nic;
    assert_eq!((found.dev, found.func), (0x1C, 0));
    assert_eq!((found.vendor, found.device), (0x10EC, 0x8168));
    assert_eq!(found.bar, regs_base());
    assert_eq!(found.interrupt, super::rtl_pci::Interrupt::Msix { entry: 0 });
}

/// A function with neither capability cannot be attached: no interrupt, no
/// driver.
#[test]
fn refuses_a_function_with_no_interrupt() {
    let mut dev = Dev::new(0, 0x1C, 0, 0x10EC, 0x8168, 0x02_00_00_00);
    dev.bar64(2, regs_base(), 0x1000);
    let mut cfg = Bus { devices: vec![dev] };
    let mut table = pci::Pci::new();
    table.scan(&mut cfg, 0, 0);
    let f = super::rtl_pci::functions(&table).next().expect("the function");
    super::rtl_pci::enable(&mut cfg, f).expect("enabled");
    assert_eq!(super::rtl_pci::program_interrupt(&mut cfg, f, None, Message::to_core(0, 0x40)), None);
    let mut window = window();
    assert_eq!(super::rtl_pci::attach(&table, &mut cfg, Some(&mut window), Message::to_core(0, 0x40), [0; 6], "eth0", alloc_pages).err(), Some(super::rtl_pci::Refusal::NoInterrupt));
}

/// The DMA the front ends hand the drivers: physical equal to virtual, and the
/// memory moves both ways.
#[test]
fn dma_is_identity_mapped() {
    let mut dma = super::rtl_pci::PoolDma { alloc_pages };
    let (virt, phys) = super::net::rtl8111::Dma::alloc(&mut dma, 4096, 128);
    assert_eq!(virt, phys, "identity mapped on x86");
    assert_eq!(virt & 4095, 0, "page aligned");
    super::net::rtl8111::Dma::write(&mut dma, virt, &[1, 2, 3, 4]);
    let mut out = [0u8; 4];
    super::net::rtl8111::Dma::read(&mut dma, virt, &mut out);
    assert_eq!(out, [1, 2, 3, 4]);
    super::net::rtl8111::Dma::fence(&mut dma);

    let mut hda = super::hda_pci::PoolDma { alloc_pages };
    let (virt, phys) = super::hda::Dma::alloc(&mut hda, 256, 128).expect("a block");
    assert_eq!(virt as u64, phys);
    super::hda::Dma::write32(&mut hda, virt, 8, 0xDEAD_BEEF);
    assert_eq!(super::hda::Dma::read32(&mut hda, virt, 8), 0xDEAD_BEEF);

    let pool = super::ahci_pci::PoolDma { alloc_pages };
    let (virt, phys) = super::ahci::Dma::alloc_pages(&pool, 2).expect("two pages");
    assert_eq!(virt, phys);
    assert_eq!(super::ahci::Dma::map(&pool, virt), Some(virt));
    super::ahci::Dma::wmem(&pool, virt, &[9, 8, 7]);
    let mut out = [0u8; 3];
    super::ahci::Dma::rmem(&pool, virt, &mut out);
    assert_eq!(out, [9, 8, 7]);
}
