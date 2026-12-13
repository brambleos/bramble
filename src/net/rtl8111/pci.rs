// PCI front end for the RTL8111 driver: find the NIC, enable its BAR2, program
// its interrupt and hand the driver a register window and a DMA pool.
//
// Sources: Realtek RTL8168/8111 PCI Express Gigabit Ethernet with the standard
// register set (the driver's own `regs.rs` cites the register offsets);
// PCI Express 6.0 section 6.1.1 (command register: memory decode bit 1, bus
// master bit 2, INTx disable bit 10) and 6.8.2 (MSI and MSI-X). The part is
// 10EC:8168, class 0x02/0x00; its BAR0 is the I/O window and BAR2 the 64-bit
// memory window the driver wants.
//
// x86 DMA is coherent and the kernel identity maps memory, so a physical
// address is the virtual one, no cache maintenance is needed, and `fence` is a
// compiler fence: the descriptor stores must not be reordered past each other
// before the NIC is told to look at them. Nothing here runs per packet.

use crate::pci::{self, Config, Function, Message, Mmio};

use crate::net::rtl8111::{Dma, Regs};

pub const VENDOR_REALTEK: u16 = 0x10EC;
pub const DEVICE_RTL8111: u16 = 0x8168;
pub const CLASS_NETWORK: u8 = 0x02;
pub const SUBCLASS_ETHERNET: u8 = 0x00;

/// The BAR slot holding the memory window: BAR2, because BAR0 is I/O.
pub const BAR_SLOT: usize = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refusal {
    NotFound,
    NoBar,
    NoInterrupt,
}

impl Refusal {
    pub fn text(&self) -> &'static str {
        match self {
            Refusal::NotFound => "no RTL8111 on PCI",
            Refusal::NoBar => "BAR2 is not an assigned memory window",
            Refusal::NoInterrupt => "no MSI-X and no MSI capability",
        }
    }
}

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

/// Every RTL8111 in the table, by vendor and device id, in the scan's order.
pub fn functions(devices: &pci::Pci) -> impl Iterator<Item = &Function> {
    devices.iter().filter(|f| f.vendor == VENDOR_REALTEK && f.device == DEVICE_RTL8111)
}

/// BAR2, the 64-bit memory window. `NoBar` when it is absent, I/O or
/// unassigned, or when the function is not an Ethernet controller at all.
pub fn bar2(f: &Function) -> Result<(u64, u64), Refusal> {
    if f.class != CLASS_NETWORK || f.subclass != SUBCLASS_ETHERNET {
        return Err(Refusal::NotFound);
    }
    let Some(bar) = f.bars.get(BAR_SLOT) else { return Err(Refusal::NoBar) };
    if !bar.memory() || !bar.assigned() {
        return Err(Refusal::NoBar);
    }
    Ok((bar.addr, bar.size))
}

/// Memory decode and bus mastering on, I/O off, INTx off (PCI Express 6.0
/// section 6.1.1), through the bracketed calls.
pub fn enable(cfg: &mut dyn Config, f: &Function) -> Result<(u64, u64), Refusal> {
    let (address, size) = bar2(f)?;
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

/// The whole front end: find the NIC, enable it, program its interrupt and
/// build the driver over the BAR with the caller's page allocator.
pub fn attach(
    devices: &pci::Pci,
    cfg: &mut dyn Config,
    table: Option<&mut dyn Mmio>,
    message: Message,
    mac: [u8; 6],
    name: &'static str,
    alloc_pages: fn(usize) -> Option<u64>,
) -> Result<(crate::net::rtl8111::Nic, Found), Refusal> {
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
    let regs = Window(bar as usize);
    let mut dma = PoolDma { alloc_pages };
    match crate::net::rtl8111::Nic::new(&regs, &mut dma, mac, name) {
        Some(nic) => Ok((nic, found)),
        None => Err(Refusal::NoBar),
    }
}

/// BAR2 as the driver sees it: byte, word and dword volatile accesses at
/// BAR + off. The register window is 16-bit addressed.
pub struct Window(pub usize);

impl Regs for Window {
    fn read8(&self, off: u16) -> u8 {
        unsafe { core::ptr::read_volatile((self.0 + off as usize) as *const u8) }
    }

    fn read16(&self, off: u16) -> u16 {
        unsafe { core::ptr::read_volatile((self.0 + off as usize) as *const u16) }
    }

    fn read32(&self, off: u16) -> u32 {
        unsafe { core::ptr::read_volatile((self.0 + off as usize) as *const u32) }
    }

    fn write8(&mut self, off: u16, v: u8) {
        unsafe { core::ptr::write_volatile((self.0 + off as usize) as *mut u8, v) }
    }

    fn write16(&mut self, off: u16, v: u16) {
        unsafe { core::ptr::write_volatile((self.0 + off as usize) as *mut u16, v) }
    }

    fn write32(&mut self, off: u16, v: u32) {
        unsafe { core::ptr::write_volatile((self.0 + off as usize) as *mut u32, v) }
    }
}

/// DMA over the caller's page allocator, physical equal to virtual, and a
/// compiler fence where the driver wants the descriptor stores ordered before
/// the doorbell write (the volatile MMIO store already orders on x86; the fence
/// stops the compiler from moving the buffer stores past it).
pub struct PoolDma {
    pub alloc_pages: fn(usize) -> Option<u64>,
}

impl Dma for PoolDma {
    fn alloc(&mut self, bytes: usize, align: usize) -> (usize, usize) {
        let pages = bytes.div_ceil(4096).max(1);
        let virt = (self.alloc_pages)(pages).unwrap_or(0) as usize;
        let _ = align;
        (virt, virt)
    }

    fn read(&mut self, virt: usize, out: &mut [u8]) {
        unsafe { core::ptr::copy_nonoverlapping(virt as *const u8, out.as_mut_ptr(), out.len()) };
    }

    fn write(&mut self, virt: usize, in_: &[u8]) {
        unsafe { core::ptr::copy_nonoverlapping(in_.as_ptr(), virt as *mut u8, in_.len()) };
    }

    fn fence(&mut self) {
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    }
}
