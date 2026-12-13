// PCI front end for the High Definition Audio driver: find the controller,
// enable its BAR0, program its interrupt and hand the driver a register window
// and a DMA pool.
//
// Sources: Intel High Definition Audio Specification 1.0a section 3.3 (the
// controller's register block sits in PCI BAR0, a memory BAR; the offsets the
// driver uses are that section's), PCI Express 6.0 section 6.1.1 (command
// register: memory decode bit 1, bus master bit 2, INTx disable bit 10) and
// 6.8.2 (MSI and MSI-X). Class code 0x04/0x03 with any programming interface is
// a multimedia audio controller running the HD Audio interface; the Gemini Lake
// part is 8086:3198.
//
// x86 DMA is coherent and the kernel identity maps memory, so a physical
// address is the virtual one, there is no cache maintenance to do, and the
// allocator is the caller's closure. Nothing here runs per interrupt.

use crate::pci::{self, Config, Function, Message, Mmio};

use crate::hda::{Dma, Regs};

/// Base class 0x04, subclass 0x03: HD Audio (PCI Code and ID Assignment
/// Specification). The programming interface is 0x00 on the Intel part; the
/// match below takes any value, because the class is what identifies it.
pub const CLASS_MULTIMEDIA: u8 = 0x04;
pub const SUBCLASS_AUDIO: u8 = 0x03;

/// The BAR slot holding the controller's register block (HD Audio 1.0a
/// section 3.3).
pub const BAR_SLOT: usize = 0;

/// What the front end could not do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refusal {
    NotFound,
    NoBar,
    NoInterrupt,
}

impl Refusal {
    pub fn text(&self) -> &'static str {
        match self {
            Refusal::NotFound => "no HD Audio controller on PCI",
            Refusal::NoBar => "BAR0 is not an assigned memory window",
            Refusal::NoInterrupt => "no MSI-X and no MSI capability",
        }
    }
}

/// Which interrupt was programmed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Interrupt {
    Msix { entry: usize },
    Msi,
}

impl Interrupt {
    pub fn text(&self) -> &'static str {
        match self {
            Interrupt::Msix { .. } => "MSI-X",
            Interrupt::Msi => "MSI",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Found {
    pub bus: u8,
    pub dev: u8,
    pub func: u8,
    pub vendor: u16,
    pub device: u16,
    pub bar: u64,
    pub bar_size: u64,
    pub interrupt: Interrupt,
}

/// Every HD Audio function in the table, in the scan's order.
pub fn functions(devices: &pci::Pci) -> impl Iterator<Item = &Function> {
    devices.iter().filter(|f| f.class == CLASS_MULTIMEDIA && f.subclass == SUBCLASS_AUDIO)
}

/// BAR0, the register block (HD Audio 1.0a section 3.3). `NoBar` when it is
/// absent, I/O or unassigned.
pub fn bar0(f: &Function) -> Result<(u64, u64), Refusal> {
    let Some(bar) = f.bars.get(BAR_SLOT) else { return Err(Refusal::NoBar) };
    if !bar.memory() || !bar.assigned() {
        return Err(Refusal::NoBar);
    }
    Ok((bar.addr, bar.size))
}

/// Memory decode and bus mastering on, I/O off, INTx off (PCI Express 6.0
/// section 6.1.1), through the bracketed calls so a second core bringing up
/// another function cannot lose a bit.
pub fn enable(cfg: &mut dyn Config, f: &Function) -> Result<(u64, u64), Refusal> {
    let (address, size) = bar0(f)?;
    f.enable(cfg, true, false, true);
    f.disable_intx(cfg);
    if f.command(cfg) & pci::COMMAND_IO != 0 {
        let mut guard = pci::Guard::acquire(cfg);
        let command = f.command(guard.config());
        f.set_command(guard.config(), command & !pci::COMMAND_IO);
    }
    Ok((address, size))
}

/// MSI-X if the function has it, else MSI, with the caller's single message.
pub fn program_interrupt(cfg: &mut dyn Config, f: &Function, table: Option<&mut dyn Mmio>, message: Message) -> Option<Interrupt> {
    if let Some(table) = table
        && f.program_msix(cfg, table, 0, message)
    {
        return Some(Interrupt::Msix { entry: 0 });
    }
    if f.program_msi(cfg, message, 1) {
        return Some(Interrupt::Msi);
    }
    None
}

/// The whole front end: find the function, enable it, program its interrupt,
/// and open the driver over the BAR with the caller's page allocator.
pub fn attach(
    devices: &pci::Pci,
    cfg: &mut dyn Config,
    table: Option<&mut dyn Mmio>,
    message: Message,
    alloc_pages: fn(usize) -> Option<u64>,
) -> Result<(Controller, Found), Refusal> {
    let Some(f) = functions(devices).next() else { return Err(Refusal::NotFound) };
    let (bar, bar_size) = enable(cfg, f)?;
    let Some(interrupt) = program_interrupt(cfg, f, table, message) else {
        return Err(Refusal::NoInterrupt);
    };
    let found = Found {
        bus: f.bus,
        dev: f.dev,
        func: f.func,
        vendor: f.vendor,
        device: f.device,
        bar,
        bar_size,
        interrupt,
    };
    let mut controller = Controller { regs: Window(bar as usize), dma: PoolDma { alloc_pages } };
    // The driver's own reset sequence is the caller's next step; touching a
    // register here proves the window answers before anything else runs.
    controller.regs.read32(0);
    Ok((controller, found))
}

/// The controller as the driver takes it: the register window and the DMA pool.
pub struct Controller {
    pub regs: Window,
    pub dma: PoolDma,
}

/// BAR0 as the driver sees it: byte, word and dword volatile accesses at
/// BAR + off (HD Audio 1.0a section 3.3; the registers are byte-wide at the
/// low offsets and dword-wide above them).
pub struct Window(pub usize);

impl Regs for Window {
    fn read8(&mut self, off: u32) -> u8 {
        unsafe { core::ptr::read_volatile((self.0 + off as usize) as *const u8) }
    }

    fn read16(&mut self, off: u32) -> u16 {
        unsafe { core::ptr::read_volatile((self.0 + off as usize) as *const u16) }
    }

    fn read32(&mut self, off: u32) -> u32 {
        unsafe { core::ptr::read_volatile((self.0 + off as usize) as *const u32) }
    }

    fn write8(&mut self, off: u32, v: u8) {
        unsafe { core::ptr::write_volatile((self.0 + off as usize) as *mut u8, v) }
    }

    fn write16(&mut self, off: u32, v: u16) {
        unsafe { core::ptr::write_volatile((self.0 + off as usize) as *mut u16, v) }
    }

    fn write32(&mut self, off: u32, v: u32) {
        unsafe { core::ptr::write_volatile((self.0 + off as usize) as *mut u32, v) }
    }
}

/// DMA over the caller's page allocator, physical equal to virtual, no cache
/// maintenance (x86 DMA is coherent).
pub struct PoolDma {
    pub alloc_pages: fn(usize) -> Option<u64>,
}

impl Dma for PoolDma {
    fn alloc(&mut self, bytes: usize, align: usize) -> Option<(usize, u64)> {
        let pages = bytes.div_ceil(4096).max(1);
        let virt = (self.alloc_pages)(pages)?;
        debug_assert_eq!(virt & 0xFFF, 0, "the pool hands out page-aligned blocks");
        let _ = align;
        Some((virt as usize, virt))
    }

    fn write8(&mut self, virt: usize, off: usize, v: u8) {
        unsafe { core::ptr::write_volatile((virt + off) as *mut u8, v) };
    }

    fn write16(&mut self, virt: usize, off: usize, v: u16) {
        unsafe { core::ptr::write_volatile((virt + off) as *mut u16, v) };
    }

    fn write32(&mut self, virt: usize, off: usize, v: u32) {
        unsafe { core::ptr::write_volatile((virt + off) as *mut u32, v) };
    }

    fn read8(&mut self, virt: usize, off: usize) -> u8 {
        unsafe { core::ptr::read_volatile((virt + off) as *const u8) }
    }

    fn read16(&mut self, virt: usize, off: usize) -> u16 {
        unsafe { core::ptr::read_volatile((virt + off) as *const u16) }
    }

    fn read32(&mut self, virt: usize, off: usize) -> u32 {
        unsafe { core::ptr::read_volatile((virt + off) as *const u32) }
    }
}
