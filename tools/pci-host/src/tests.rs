use super::pci::{self, BarKind, COMMAND_BUS_MASTER, COMMAND_INTX_DISABLE, COMMAND_IO, COMMAND_MEMORY, Config, MSIX_ENABLE, MSIX_FUNCTION_MASK, Message, Mmio, Pci};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread;
use std::vec::Vec;

// A simulated bus. Config space behaves like registers: read-only fields ignore
// writes, a BAR written all ones answers the size mask its device implements,
// and a function that is not there answers all ones. Every read and write is
// recorded, so a test can see what the scan did, not only what it left behind.

const CAPS: u32 = 1 << 4; // status bit 4: a capability list is present
const WR_COMMAND: u32 = 0x0000_04EF; // command bits a device really takes

#[derive(Clone, PartialEq)]
struct Dev {
    bus: u8,
    dev: u8,
    func: u8,
    d: [u32; 64], // the image, by dword
    wr: [u32; 64], // the bits a write can change
}

impl Dev {
    fn new(bus: u8, dev: u8, func: u8, vendor: u16, device: u16, class: u32, header: u8) -> Dev {
        let mut d = Dev { bus, dev, func, d: [0; 64], wr: [0; 64] };
        // Identity, class and header type are hard-wired: nothing to write.
        d.reg(0x00, (device as u32) << 16 | vendor as u32, 0);
        d.reg(0x08, class << 8, 0);
        d.reg(0x0C, (header as u32) << 16, 0x0000_00FF);
        d
    }

    /// Set a register and which bits of it a write may change.
    fn reg(&mut self, off: u16, value: u32, writable: u32) -> &mut Dev {
        let at = off as usize / 4;
        self.d[at] = value;
        self.wr[at] = writable;
        self
    }

    /// Status, which no write reaches.
    fn status(&mut self, s: u16) -> &mut Dev {
        let at = 1; // the dword at 0x04
        self.d[at] = (s as u32) << 16 | self.d[at] & 0xFFFF;
        self.wr[at] = WR_COMMAND;
        self
    }

    fn command(&mut self, c: u16) -> &mut Dev {
        let at = 1; // the dword at 0x04
        self.d[at] = self.d[at] & 0xFFFF_0000 | c as u32;
        self.wr[at] = WR_COMMAND;
        self
    }

    /// A memory BAR of this size at this address, 32- or 64-bit, prefetchable
    /// or not. Address 0 leaves the window unassigned but still sized.
    fn bar(&mut self, slot: usize, size: u64, addr: u64, wide: bool, prefetch: bool) -> &mut Dev {
        let type_bits = u32::from(wide) << 2 | u32::from(prefetch) << 3;
        self.reg(0x10 + slot as u16 * 4, (addr as u32 & !(size as u32 - 1) & !0xF) | type_bits, (!(size - 1)) as u32 & !0xF);
        if wide {
            self.reg(0x10 + slot as u16 * 4 + 4, (addr >> 32) as u32, (!(size - 1) >> 32) as u32);
        }
        self
    }

    fn io_bar(&mut self, slot: usize, size: u32, addr: u32) -> &mut Dev {
        self.reg(0x10 + slot as u16 * 4, addr & !(size - 1) & !3 | 1, !(size - 1) & !3)
    }

    /// Capability header: the id, the next pointer, and the control word above
    /// them. Only the control word takes writes.
    fn cap(&mut self, at: u8, id: u8, next: u8, control: u16, writable: u16) -> &mut Dev {
        self.reg(at as u16, id as u32 | (next as u32) << 8 | (control as u32) << 16, (writable as u32) << 16)
    }

    /// Start the list here, which is what puts the capabilities bit in status.
    fn cap_list(&mut self, at: u8) -> &mut Dev {
        self.status(CAPS as u16);
        self.reg(0x34, at as u32, 0)
    }

    fn pin(&mut self, line: u8, pin: u8) -> &mut Dev {
        self.reg(0x3C, (pin as u32) << 8 | line as u32, 0x0000_00FF)
    }

    fn bus_numbers(&mut self, primary: u8, secondary: u8, subordinate: u8) -> &mut Dev {
        self.reg(0x18, (subordinate as u32) << 16 | (secondary as u32) << 8 | primary as u32, 0xFFFF_FF00)
    }
}

/// The bus: the functions on it, and the traffic it saw.
#[derive(Default)]
pub struct Sim {
    devs: Vec<Dev>,
    log: Rc<RefCell<Log>>,
}

#[derive(Default)]
struct Log {
    writes: Vec<(u8, u8, u8, u16, u32)>,
    reads: Vec<(u8, u8, u8, u16)>,
}

impl Sim {
    /// Add a function and hand it back to fill in.
    #[allow(clippy::too_many_arguments)] // a whole config header in one call
    fn dev(&mut self, bus: u8, dev: u8, func: u8, vendor: u16, device: u16, class: u32, header: u8) -> &mut Dev {
        self.devs.push(Dev::new(bus, dev, func, vendor, device, class, header));
        self.devs.last_mut().unwrap()
    }

    fn image(&self, bus: u8, dev: u8, func: u8) -> &[u32; 64] {
        &self.devs.iter().find(|d| d.bus == bus && d.dev == dev && d.func == func).unwrap().d
    }

    fn scan(&mut self) -> Pci {
        self.scan_in(0, 0xFF)
    }

    fn scan_in(&mut self, from: u8, to: u8) -> Pci {
        let mut pci = Pci::new();
        pci.scan(self, from, to);
        pci
    }
}

impl Config for Sim {
    fn read32(&self, bus: u8, dev: u8, func: u8, off: u16) -> u32 {
        self.log.borrow_mut().reads.push((bus, dev, func, off));
        match self.devs.iter().find(|d| d.bus == bus && d.dev == dev && d.func == func) {
            Some(d) => d.d[off as usize / 4],
            None => 0xFFFF_FFFF,
        }
    }

    fn write32(&mut self, bus: u8, dev: u8, func: u8, off: u16, value: u32) {
        self.log.borrow_mut().writes.push((bus, dev, func, off, value));
        if let Some(d) = self.devs.iter_mut().find(|d| d.bus == bus && d.dev == dev && d.func == func) {
            let at = off as usize / 4;
            d.d[at] = value & d.wr[at] | d.d[at] & !d.wr[at];
        }
    }
}

/// Writes to one register of one function, in the order they landed.
fn writes(sim: &Sim, bus: u8, dev: u8, func: u8, off: u16) -> Vec<u32> {
    sim.log.borrow().writes.iter().filter(|w| w.0 == bus && w.1 == dev && w.2 == func && w.3 == off).map(|w| w.4).collect()
}

fn reads(sim: &Sim, bus: u8, dev: u8, func: u8, off: u16) -> usize {
    sim.log.borrow().reads.iter().filter(|r| r.0 == bus && r.1 == dev && r.2 == func && r.3 == off).count()
}

/// A window over a mapped BAR, recording what it was told.
struct Table {
    mem: Vec<u32>,
    log: Vec<(usize, u32)>,
}

impl Table {
    fn new(bytes: usize) -> Table {
        Table { mem: vec![0; bytes / 4], log: Vec::new() }
    }
}

impl Mmio for Table {
    fn read32(&self, offset: usize) -> u32 {
        self.mem[offset / 4]
    }

    fn write32(&mut self, offset: usize, value: u32) {
        self.log.push((offset, value));
        self.mem[offset / 4] = value;
    }
}

// A machine with something in every corner the layer has to handle: a host
// bridge, VGA with a prefetchable and an I/O BAR, an SD host whose 64-bit BAR
// was never assigned, an xHCI with MSI-X behind a PCI Express capability, a
// capability list that loops, an AHCI with 64-bit MSI and per-vector masking, a
// bridge to bus 1 with an Ethernet behind it, and a multi-function device with a
// hole where function 2 would be.
fn machine() -> Sim {
    let mut s = Sim::default();
    s.dev(0, 0x00, 0, 0x8086, 0x3198, 0x06_0000, 0x80).pin(0, 0);
    s.dev(0, 0x02, 0, 0x8086, 0x3185, 0x03_0000, 0x00)
        .bar(0, 16 << 20, 0x9000_0000, false, true)
        .bar(2, 4 << 20, 0xA000_0000, false, false)
        .io_bar(4, 64, 0x3000)
        .pin(16, 1);
    s.dev(0, 0x0E, 0, 0x8086, 0x31CC, 0x08_0501, 0x00) // the card reader
        .bar(0, 8 << 10, 0, true, false)
        .bar(2, 4 << 10, 0xA140_0000, false, false)
        .cap(0x50, 0x01, 0, 0x0003, 0x0003)
        .cap_list(0x50);
    // xHCI: 64-bit BAR0, PCI Express capability, then MSI-X inside BAR0.
    s.dev(0, 0x15, 0, 0x8086, 0x31A8, 0x0C_0330, 0x00)
        .bar(0, 64 << 10, 0xA120_0000, true, false)
        .cap(0x40, 0x10, 0x70, 0x0002, 0)
        .cap(0x70, 0x11, 0, 0x0007, 0xC000)
        .reg(0x74, 0x0000_0100, 0) // table at 0x100 in BAR0
        .reg(0x78, 0x0000_0300, 0) // pending bits at 0x300
        .cap_list(0x40)
        .pin(0, 2);
    // Capability list that loops: 0x40 -> 0x50 -> 0x60 -> 0x40.
    s.dev(0, 0x16, 0, 0x1A03, 0x2000, 0x0C_0320, 0x00)
        .cap(0x40, 0x05, 0x50, 0b010 << 1 | 1 << 7, 0x0071) // MSI, 64-bit, four vectors
        .cap(0x50, 0x03, 0x60, 0, 0) // serial bus, of no interest here
        .cap(0x60, 0x01, 0x40, 0x0003, 0x0003) // power management, then back to 0x40
        .cap_list(0x40);
    // AHCI: I/O BARs, a 64-bit memory BAR, MSI with per-vector masking, and
    // both decoders left on by firmware.
    s.dev(0, 0x17, 0, 0x8086, 0x31E3, 0x01_0601, 0x00)
        .io_bar(0, 8, 0x3060)
        .io_bar(1, 4, 0x3070)
        .bar(4, 16 << 10, 0xA110_0000, true, false)
        .cap(0x50, 0x05, 0, 0b011 << 1 | 1 << 7 | 1 << 8, 0x0071)
        .reg(0x54, 0, 0xFFFF_FFFF) // message address
        .reg(0x58, 0, 0xFFFF_FFFF) // and its upper half
        .reg(0x5C, 0, 0x0000_FFFF) // message data
        .reg(0x60, 0x0000_0002, 0) // pending bits, read-only, one waiting
        .reg(0x64, 0x0000_FFFF, 0x0000_FFFF) // mask bits, all masked at reset
        .cap_list(0x50)
        .command(0x0007);
    s.dev(0, 0x1C, 0, 0x1A03, 0x1150, 0x06_0400, 0x01).bus_numbers(0, 1, 1).pin(0, 2);
    s.dev(0, 0x1F, 0, 0x8086, 0x31E7, 0x06_0100, 0x80);
    s.dev(0, 0x1F, 1, 0x8086, 0x31D4, 0x0C_0500, 0x00).io_bar(4, 64, 0x3040).pin(0, 3);
    s.dev(0, 0x1F, 3, 0x8086, 0x3198, 0x04_0300, 0x00)
        .bar(0, 16 << 10, 0xA130_0000, true, true)
        .cap(0x50, 0x01, 0, 0x0003, 0x0003)
        .cap_list(0x50)
        .pin(0, 4);
    // Ethernet behind the bridge, with a 32-bit-only MSI capability.
    s.dev(1, 0x00, 0, 0x8086, 0x15B3, 0x02_0000, 0x00)
        .bar(0, 128 << 10, 0xA080_0000, true, false)
        .bar(2, 4 << 10, 0xA000_4000, false, false)
        .cap(0x40, 0x05, 0, 0b010 << 1, 0x0071)
        .reg(0x44, 0, 0xFFFF_FFFF)
        .reg(0x48, 0, 0x0000_FFFF)
        .cap_list(0x40)
        .pin(17, 1);
    s
}

#[test]
fn finds_every_function_in_order() {
    let mut s = machine();
    let pci = s.scan();
    let got: Vec<(u8, u8, u8)> = pci.iter().map(|f| (f.bus, f.dev, f.func)).collect();
    assert_eq!(
        got,
        vec![
            (0, 0x00, 0),
            (0, 0x02, 0),
            (0, 0x0E, 0),
            (0, 0x15, 0),
            (0, 0x16, 0),
            (0, 0x17, 0),
            (0, 0x1C, 0),
            (0, 0x1F, 0),
            (0, 0x1F, 1),
            (0, 0x1F, 3), // function 2 is absent; 3 still turns up
            (1, 0x00, 0), // behind the bridge, on the number firmware left
        ]
    );
    assert_eq!(pci.len(), got.len());
    assert!(!pci.overflow && !pci.is_empty());
    assert!(pci.get(11).is_none() && pci.get(1000).is_none(), "nothing past the count");
}

#[test]
fn reads_identity_class_and_bus_numbers() {
    let mut s = machine();
    let pci = s.scan();

    let xhci = pci.find(0x0C, 0x03, 0x30).unwrap();
    assert_eq!((xhci.vendor, xhci.device), (0x8086, 0x31A8));
    assert_eq!(xhci.id(), 0x31A8_8086);
    assert_eq!(xhci.class_code(), 0x0C_0330);
    assert_eq!(xhci.revision, 0);
    assert_eq!(xhci.name(), "USB 3 controller (xHCI)");
    assert_eq!(xhci.interrupt(), "MSI-X", "the best interrupt there is");
    assert!(!xhci.bridge() && !xhci.multifunction());

    let sd = pci.find(0x08, 0x05, 0x01).unwrap();
    assert_eq!(sd.name(), "SD host controller");
    assert_eq!(sd.interrupt(), "no interrupt");

    let audio = pci.find(0x04, 0x03, 0x00).unwrap();
    assert_eq!(audio.irq_pin, 4);
    assert_eq!(audio.interrupt(), "INTD");

    let bridge = pci.find(0x06, 0x04, 0x00).unwrap();
    assert!(bridge.bridge());
    assert_eq!((bridge.secondary, bridge.subordinate), (1, 1), "the bytes at 0x19 and 0x1A");
    assert_eq!(bridge.name(), "PCI bridge");
    assert_eq!(bridge.interrupt(), "INTB");
    assert!(bridge.bars.iter().all(|b| b.kind == BarKind::Absent), "a bridge has no BARs to size");

    assert!(pci.find(0x06, 0x01, 0x00).unwrap().multifunction(), "header bit 7");
    assert_eq!(pci.find(0x06, 0x00, 0x00).unwrap().name(), "Host bridge");
    assert_eq!(pci.find(0x03, 0x00, 0x00).unwrap().name(), "VGA compatible controller");
    assert_eq!(pci.find(0x01, 0x06, 0x01).unwrap().name(), "SATA controller (AHCI)");
    assert_eq!(pci.find(0x0C, 0x05, 0x00).unwrap().name(), "SMBus");
    assert_eq!(pci.find_where(|f| f.bus == 1).unwrap().name(), "Ethernet controller");
    assert_eq!(pci.find_where(|f| f.bus == 1).unwrap().irq_line, 17, "the line firmware routed");

    assert_eq!(pci::class_name(0x0C, 0x03, 0x20), "USB 2 controller (EHCI)");
    assert_eq!(pci::class_name(0x01, 0x08, 0x02), "NVM Express controller");
    assert_eq!(pci::class_name(0x07, 0x00, 0x02), "Serial controller");
    assert_eq!(pci::class_name(0xFF, 0xFF, 0xFF), "Unknown device");
}

#[test]
fn sizes_bars_and_keeps_the_firmware_address() {
    let mut s = machine();
    let pci = s.scan();

    let xhci = pci.find(0x0C, 0x03, 0x30).unwrap();
    assert_eq!(xhci.bars[0].kind, BarKind::Mem64);
    assert_eq!(xhci.bars[0].addr, 0xA120_0000);
    assert_eq!(xhci.bars[0].size, 64 * 1024);
    assert_eq!(xhci.bars[0].span(), 64 * 1024);
    assert!(xhci.bars[0].memory() && !xhci.bars[0].io() && !xhci.bars[0].prefetch());
    assert_eq!(xhci.bars[1].kind, BarKind::High, "a 64-bit BAR takes the next slot");
    assert_eq!(xhci.bars[2].kind, BarKind::Absent);
    assert_eq!(xhci.memory_bar(0), Some(0xA120_0000));
    assert_eq!(xhci.memory_bar(1), None, "the upper half is not a window");
    assert_eq!(xhci.memory_bar(6), None);

    let vga = pci.find(0x03, 0x00, 0).unwrap();
    assert_eq!(vga.bars[0].kind, BarKind::Pref32);
    assert!(vga.bars[0].prefetch() && vga.bars[0].memory());
    assert_eq!(vga.bars[0].size, 16 << 20);
    assert_eq!(vga.bars[1].kind, BarKind::Absent, "a hole between BARs");
    assert_eq!(vga.bars[2].kind, BarKind::Mem32);
    assert_eq!(vga.bars[2].size, 4 << 20);
    assert_eq!(vga.bars[4].kind, BarKind::Io);
    assert_eq!(vga.bars[4].addr, 0x3000);
    assert_eq!(vga.bars[4].size, 64);
    assert!(vga.bars[4].io() && !vga.bars[4].memory() && !vga.bars[4].prefetch());
    assert_eq!(vga.memory_bar(4), None, "an I/O window is not memory");

    let ahci = pci.find(0x01, 0x06, 0x01).unwrap();
    assert_eq!((ahci.bars[0].kind, ahci.bars[0].addr, ahci.bars[0].size), (BarKind::Io, 0x3060, 8));
    assert_eq!(ahci.bars[1].size, 4);
    assert_eq!(ahci.bars[2].kind, BarKind::Absent);
    assert_eq!((ahci.bars[4].kind, ahci.bars[4].addr, ahci.bars[4].size), (BarKind::Mem64, 0xA110_0000, 16 * 1024));
    assert_eq!(ahci.bars[5].kind, BarKind::High);

    let audio = pci.find(0x04, 0x03, 0).unwrap();
    assert_eq!(audio.bars[0].kind, BarKind::Pref64, "prefetchable and 64-bit at once");

    // A window firmware left out still gets a size, and reads as unassigned.
    let sd = pci.find(0x08, 0x05, 0x01).unwrap();
    assert_eq!(sd.bars[0].kind, BarKind::Mem64);
    assert_eq!(sd.bars[0].addr, 0);
    assert!(!sd.bars[0].assigned());
    assert_eq!(sd.bars[0].size, 8 * 1024);
    assert_eq!(sd.bars[0].span(), 8 * 1024);
    assert_eq!(sd.memory_bar(0), None);
    assert_eq!(sd.bars[2].addr, 0xA140_0000, "the one it did assign");
}

#[test]
fn sizing_turns_decoding_off_and_changes_nothing() {
    let mut s = machine();
    let before: Vec<[u32; 64]> = s.devs.iter().map(|d| d.d).collect();

    let pci = s.scan();
    assert_eq!(pci.len(), 11);

    // Every register of every device is back where the scan found it.
    for (d, want) in s.devs.iter().zip(before.iter()) {
        assert_eq!(&d.d, want, "{:02x}:{:02x}.{} moved", d.bus, d.dev, d.func);
    }

    // The AHCI came up decoding, so sizing had to take the decoders off first.
    assert_eq!(writes(&s, 0, 0x17, 0, 0x04), vec![CAPS << 16 | 0x0004, CAPS << 16 | 0x0007]);
    assert_eq!(writes(&s, 0, 0x17, 0, 0x20), vec![0xFFFF_FFFF, 0xA110_0004], "sized, then restored");
    assert_eq!(writes(&s, 0, 0x17, 0, 0x24), vec![0xFFFF_FFFF, 0], "upper half sized and restored");
    assert_eq!(writes(&s, 0, 0x17, 0, 0x10), vec![0xFFFF_FFFF, 0x3061], "an I/O BAR is sized too");
    // Decoding was already off elsewhere, so nothing was written to get at it,
    // and the BARs were still sized.
    assert!(writes(&s, 0, 0x15, 0, 0x04).is_empty());
    assert_eq!(writes(&s, 0, 0x15, 0, 0x10), vec![0xFFFF_FFFF, 0xA120_0004]);
    // The unassigned window was written back as it read.
    assert_eq!(writes(&s, 0, 0x0E, 0, 0x10), vec![0xFFFF_FFFF, 0x0000_0004]);
    // A bridge has no BARs, and a device with no list is not walked.
    assert!(writes(&s, 0, 0x1F, 0, 0x04).is_empty());
    assert_eq!(reads(&s, 0, 0x1F, 0, 0x34), 0, "status said no list, so the pointer is not read");
}

#[test]
fn the_capability_loop_is_cut_off() {
    let mut s = machine();
    let pci = s.scan();
    let ehci = pci.find(0x0C, 0x03, 0x20).unwrap();
    assert_eq!(ehci.caps.msi.map(|m| m.offset), Some(0x40), "the first capability was read");
    assert_eq!(ehci.caps.msi.map(|m| m.wide), Some(true));
    assert_eq!(ehci.caps.msi.map(|m| m.masking), Some(false));
    assert_eq!(ehci.caps.msi.map(|m| m.vectors), Some(4));
    assert_eq!(ehci.caps.power, Some(0x60), "and the one after it");
    assert_eq!(ehci.caps.msix, None);
    assert_eq!(ehci.caps.pci_express, None);
    // The walk came back to 0x40 and stopped rather than spinning.
    assert_eq!(reads(&s, 0, 0x16, 0, 0x40), 1);
    assert_eq!(reads(&s, 0, 0x16, 0, 0x50), 1);
    assert_eq!(reads(&s, 0, 0x16, 0, 0x60), 1);
    // Each capability of a well-behaved device is read once too.
    assert_eq!(reads(&s, 0, 0x15, 0, 0x40), 1, "PCI Express");
    assert_eq!(reads(&s, 0, 0x15, 0, 0x70), 1, "MSI-X");
}

#[test]
fn reads_msi_and_msix_details() {
    let mut s = machine();
    let pci = s.scan();

    let xhci = pci.find(0x0C, 0x03, 0x30).unwrap();
    let msix = xhci.caps.msix.unwrap();
    assert_eq!(msix.offset, 0x70);
    assert_eq!(msix.entries, 8);
    assert_eq!((msix.table_bar, msix.table_offset), (0, 0x100));
    assert_eq!((msix.pending_bar, msix.pending_offset), (0, 0x300));
    assert_eq!(xhci.msix_table(), Some((0xA120_0100, 8 * 16)));
    assert_eq!(xhci.msix_pending(), Some((0xA120_0300, 4)));
    assert_eq!(xhci.caps.pci_express, Some(0x40), "offset kept for link state later");
    assert_eq!(xhci.caps.power, None);
    assert_eq!(xhci.caps.msi, None, "MSI-X is not MSI");

    let ahci = pci.find(0x01, 0x06, 0x01).unwrap();
    let msi = ahci.caps.msi.unwrap();
    assert_eq!((msi.offset, msi.wide, msi.masking, msi.vectors), (0x50, true, true, 8));
    assert_eq!(ahci.caps.msix, None);

    let sd = pci.find(0x08, 0x05, 0x01).unwrap();
    assert_eq!(sd.caps.power, Some(0x50));
    assert_eq!(sd.caps.msi, None, "a power management capability is not MSI");
    assert_eq!(sd.msix_table(), None);
}

#[test]
fn programs_msi_on_a_64_bit_function_with_masking() {
    let mut s = machine();
    let pci = s.scan();
    let ahci = pci.find(0x01, 0x06, 0x01).unwrap();

    let (address, data) = pci::msi_message(3, 0x41);
    assert_eq!((address, data), (0xFEE0_3000, 0x41), "the local APIC form");
    let message = Message::to_core(3, 0x41);
    assert_eq!((message.address, message.data), (address, data as u32));
    assert_eq!((message.core(), message.vector()), (Some(3), 0x41), "which core, which vector");
    assert!(ahci.program_msi(&mut s, message, 1));

    assert_eq!(writes(&s, 0, 0x17, 0, 0x54), vec![0xFEE0_3000], "address low");
    assert_eq!(writes(&s, 0, 0x17, 0, 0x58), vec![0], "address high");
    assert_eq!(writes(&s, 0, 0x17, 0, 0x5C), vec![0x41], "vector in the data word");
    assert_eq!(writes(&s, 0, 0x17, 0, 0x64), vec![0], "no vector masked");
    assert_eq!(writes(&s, 0, 0x17, 0, 0x50), vec![0x0187_0005], "enabled, one vector, 64-bit and masking kept");
    assert_eq!(ahci.command(&s), 0x0007, "programming left the command alone");

    // The mask bits are there to be used one vector at a time, from the core
    // that owns the queue the vector belongs to.
    assert_eq!(ahci.msi_mask(&s), Some(0));
    assert!(ahci.set_msi_mask(&mut s, 0xF0));
    assert_eq!(writes(&s, 0, 0x17, 0, 0x64), vec![0, 0xF0]);
    assert_eq!(ahci.msi_mask(&s), Some(0xF0));
    assert_eq!(ahci.msi_pending(&s), Some(2), "a vector that fired while masked");
}

#[test]
fn every_message_is_a_local_apic_write() {
    // The address format is the whole reason an MSI arrives: bits 31:20 hold
    // 0xFEE, which is where the interrupt controller listens, and a write
    // anywhere else is a memory write nobody answers and no interrupt, ever.
    for id in [0u8, 1, 2, 3, 0x0F, 0x1C, 0xFF] {
        for vector in [0x20u8, 0x31, 0x40, 0x91, 0xFE] {
            let message = Message::to_core(id, vector);
            assert_eq!(message.address & 0xFFF0_0000, pci::MSI_ADDRESS_BASE, "the interrupt window, APIC {id}");
            assert_eq!(message.address & 0x000F_F000, (id as u64) << 12, "the destination field");
            assert_eq!(message.address & 0x0000_0FFF, 0, "no redirection hint, physical destination, no reserved bits set");
            assert_eq!(message.data & 0xFF, vector as u32, "the vector, in the low byte");
            assert_eq!(message.data & 0xFFFF_F800, 0, "fixed delivery, edge triggered, no redirection hint");
            assert_eq!((message.core(), message.vector()), (Some(id), vector), "read back the way it went in");
            assert_eq!(message, Message { address: pci::MSI_ADDRESS_BASE | (id as u64) << 12, data: vector as u32 });
            let (address, data) = pci::msi_message(id, vector);
            assert_eq!((message.address, message.data), (address, data as u32), "the raw form agrees");
        }
    }

    // Four cores, four addresses, all inside the window and all different.
    let four = [Message::to_core(0, 0x40), Message::to_core(1, 0x41), Message::to_core(2, 0x42), Message::to_core(3, 0x43)];
    assert_eq!(four.iter().map(|m| m.address).collect::<Vec<u64>>(), vec![0xFEE0_0000, 0xFEE0_1000, 0xFEE0_1000 + 0x1000, 0xFEE0_1000 + 0x2000]);
    assert_eq!(four.iter().filter_map(|m| m.core()).collect::<Vec<u8>>(), vec![0, 1, 2, 3]);

    // A message that is not an APIC write - interrupt remapping, or something a
    // caller made up - says so, rather than naming a core nobody meant.
    assert_eq!(Message { address: 0x0000_3000, data: 0x41 }.core(), None, "not 0xFEE at all");
    assert_eq!(Message { address: 0xFED0_1000, data: 0x41 }.core(), None, "the wrong window");
    assert_eq!(Message { address: 0x1_FEE0_1000, data: 0x41 }.core(), None, "above 4 GiB is not this form");
    assert_eq!(Message { address: 0xFEE0_1004, data: 0x41 }.core(), None, "destination mode logical names a group, not a core");
    assert_eq!(Message { address: 0xFEE0_1008, data: 0x41 }.core(), None, "a redirection hint means any core");
    assert_eq!(Message { address: 0xFEE0_1000, data: 0x0800_0041 }.core(), Some(1), "the data word says nothing about the core");
}

#[test]
fn programs_msi_on_a_32_bit_function() {
    let mut s = machine();
    let pci = s.scan();
    let eth = pci.find_where(|f| f.bus == 1).unwrap();

    assert!(eth.program_msi(&mut s, Message::to_core(2, 0x30), 1));
    assert_eq!(writes(&s, 1, 0, 0, 0x44), vec![0xFEE0_2000], "address");
    assert_eq!(writes(&s, 1, 0, 0, 0x48), vec![0x30], "data just above the address");
    assert!(writes(&s, 1, 0, 0, 0x4C).is_empty(), "no upper half to write");
    assert_eq!(s.image(1, 0, 0)[0x40 / 4] >> 16, 0x0005, "enabled, one vector");

    // A 32-bit function cannot reach above 4 GiB, so the caller hears about it.
    let high = Message { address: 0x1_0000_0000, data: 0x30 };
    assert!(!eth.program_msi(&mut s, high, 1));
    assert_eq!(writes(&s, 1, 0, 0, 0x44).len(), 1, "and nothing was written");
    // Nor can it serve more vectors than it said, nor a block it is not aligned
    // to, nor a count that is not a power of two.
    assert!(!eth.program_msi(&mut s, Message::to_core(2, 0x30), 8), "four at most here");
    assert!(!eth.program_msi(&mut s, Message::to_core(2, 0x31), 2), "a block has to be aligned");
    assert!(!eth.program_msi(&mut s, Message::to_core(2, 0x30), 3), "and is a power of two");
    assert_eq!(writes(&s, 1, 0, 0, 0x44).len(), 1, "still nothing written");
    // So is a function with no MSI at all.
    assert!(!pci.find(0x08, 0x05, 0x01).unwrap().program_msi(&mut s, Message::to_core(0, 0x30), 1));
    assert!(writes(&s, 0, 0x0E, 0, 0x50).is_empty());
    assert!(!pci.find(0x08, 0x05, 0x01).unwrap().set_msi_mask(&mut s, 0), "no per-vector masking to ask for");
}

#[test]
fn programs_a_block_of_msi_vectors_on_one_core() {
    let mut s = machine();
    let pci = s.scan();
    let ehci = pci.find(0x0C, 0x03, 0x20).unwrap();
    let msi = ehci.caps.msi.unwrap();
    assert_eq!((msi.offset, msi.wide, msi.masking, msi.vectors), (0x40, true, false, 4));

    // Four messages, all to core 1, on vectors 0x48 to 0x4B: the data word holds
    // the first and the device counts up from it.
    assert!(ehci.program_msi(&mut s, Message::to_core(1, 0x48), 4));
    assert_eq!(writes(&s, 0, 0x16, 0, 0x44), vec![0xFEE0_1000]);
    assert_eq!(writes(&s, 0, 0x16, 0, 0x48), vec![0]);
    assert_eq!(writes(&s, 0, 0x16, 0, 0x4C), vec![0x48]);
    assert_eq!(writes(&s, 0, 0x16, 0, 0x40), vec![0x00A5_5005], "Multiple Message Enable 2, enabled");
    assert_eq!(s.image(0, 0x16, 0)[0x40 / 4] >> 16, 0x00A5);
    assert!(writes(&s, 0, 0x16, 0, 0x54).is_empty(), "no mask register on this function");
    assert_eq!(ehci.msi_mask(&s), None, "so nothing to read either");

    // Two vectors is a smaller block, and one message to a different core is the
    // other shape of the same call.
    let mut s = machine();
    let pci = s.scan();
    let ehci = pci.find(0x0C, 0x03, 0x20).unwrap();
    assert!(ehci.program_msi(&mut s, Message::to_core(3, 0x42), 2));
    assert_eq!(writes(&s, 0, 0x16, 0, 0x40), vec![0x0095_5005], "Multiple Message Enable 1");
    assert_eq!(writes(&s, 0, 0x16, 0, 0x44), vec![0xFEE0_3000]);
}

#[test]
fn programs_an_msix_entry_and_the_control_word() {
    let mut s = machine();
    let pci = s.scan();
    let xhci = pci.find(0x0C, 0x03, 0x30).unwrap();
    let mut table = Table::new(4096);

    assert!(xhci.program_msix(&mut s, &mut table, 3, Message::to_core(5, 0x27)));
    assert_eq!(table.log, vec![(0x130, 0xFEE0_5000), (0x134, 0), (0x138, 0x27), (0x13C, 0)], "entry 3 at its offset in the table");
    assert_eq!(table.read32(0x13C), 0, "unmasked");
    assert_eq!(writes(&s, 0, 0x15, 0, 0x70), vec![0x8007_0011], "size kept, function mask off, enabled");

    assert!(!xhci.program_msix(&mut s, &mut table, 8, Message::to_core(0, 0x27)), "past the end of the table");
    assert_eq!(table.log.len(), 4, "a refused entry writes nothing");
    assert!(!pci.find(0x08, 0x05, 0x01).unwrap().program_msix(&mut s, &mut table, 0, Message::to_core(0, 0x27)), "no MSI-X here");
    assert!(!pci.find(0x06, 0x04, 0).unwrap().program_msix(&mut s, &mut table, 0, Message::to_core(0, 0x27)), "nor on the bridge");

    // Masking one entry is a word in that entry and nothing else, so a driver
    // can do it for its own queue without touching config space.
    assert!(xhci.set_msix_mask(&mut table, 3, true));
    assert_eq!(table.log[4..], [(0x13C, 1)]);
    assert!(xhci.set_msix_mask(&mut table, 3, false));
    assert_eq!(table.log[5..], [(0x13C, 0)]);
    assert_eq!(writes(&s, 0, 0x15, 0, 0x70).len(), 1, "and config space was not written again");
    assert!(!xhci.set_msix_mask(&mut table, 8, true), "no entry 8 to mask");
    assert_eq!(table.log.len(), 6, "a refused mask writes nothing");
    assert!(xhci.mask_msix_entries(&mut table, 0, 4, true), "a run at once");
    assert_eq!(table.log[6..], [(0x10C, 1), (0x11C, 1), (0x12C, 1), (0x13C, 1)]);
    assert!(!xhci.mask_msix_entries(&mut table, 6, 3, true), "the run has to fit");
    assert!(!xhci.mask_msix_entries(&mut table, 0, 0, true), "and be non-empty");

    // The function mask goes on and off without disturbing MSI-X Enable, which
    // is how every interrupt of one device is paused, from any core.
    assert!(xhci.set_msix_function_mask(&mut s, true));
    assert_eq!(writes(&s, 0, 0x15, 0, 0x70).last(), Some(&0xC007_0011), "enabled, and masked as a whole");
    assert!(xhci.set_msix_function_mask(&mut s, false));
    assert_eq!(writes(&s, 0, 0x15, 0, 0x70).last(), Some(&0x8007_0011), "enabled, and unmasked");

    // What the pending-bit array says about one entry, read through the window
    // the driver mapped for it.
    let mut pending = Table::new(4096);
    assert_eq!(xhci.msix_pending_bit(&pending, 0), Some(false));
    pending.mem[0x300 / 4] = 0b1010; // the array sits at its own offset, not at the window's start
    assert_eq!(xhci.msix_pending_bit(&pending, 1), Some(true));
    assert_eq!(xhci.msix_pending_bit(&pending, 3), Some(true));
    assert_eq!(xhci.msix_pending_bit(&pending, 2), Some(false));
    assert_eq!(xhci.msix_pending_bit(&pending, 8), None, "past the table");
    assert_eq!(pci.find(0x08, 0x05, 0x01).unwrap().msix_pending_bit(&pending, 0), None);
}

#[test]
fn msix_entries_go_to_four_different_cores() {
    // The shape a multi-queue device wants: one queue and one message per core,
    // four entries, four APIC ids, and the capability switched on once.
    let mut s = machine();
    let pci = s.scan();
    let xhci = pci.find(0x0C, 0x03, 0x30).unwrap();
    let mut table = Table::new(4096);
    let per_core = [Message::to_core(0, 0x40), Message::to_core(1, 0x41), Message::to_core(2, 0x42), Message::to_core(3, 0x43)];

    assert!(xhci.program_msix_entries(&mut s, &mut table, 0, &per_core));
    assert_eq!(
        table.log,
        vec![
            (0x100, 0xFEE0_0000),
            (0x104, 0),
            (0x108, 0x40),
            (0x10C, 0),
            (0x110, 0xFEE0_1000),
            (0x114, 0),
            (0x118, 0x41),
            (0x11C, 0),
            (0x120, 0xFEE0_2000),
            (0x124, 0),
            (0x128, 0x42),
            (0x12C, 0),
            (0x130, 0xFEE0_3000),
            (0x134, 0),
            (0x138, 0x43),
            (0x13C, 0),
        ],
        "one 16-byte slot per entry, each aimed at its own core"
    );
    for (n, message) in per_core.iter().enumerate() {
        assert_eq!((message.core(), message.vector()), (Some(n as u8), 0x40 + n as u8), "nothing defaults to core 0");
    }
    assert_eq!(writes(&s, 0, 0x15, 0, 0x70), vec![0x8007_0011], "one control write for four entries");
    assert_eq!(table.read32(0x10C) | table.read32(0x11C) | table.read32(0x12C) | table.read32(0x13C), 0, "every entry unmasked");

    // A run starting partway into the table is fine; one that runs over the end
    // is refused whole, with nothing written at all.
    let mut table = Table::new(4096);
    assert!(xhci.program_msix_entries(&mut s, &mut table, 6, &per_core[..2]));
    assert_eq!(table.log.len(), 8);
    assert_eq!(writes(&s, 0, 0x15, 0, 0x70).len(), 2);
    assert!(!xhci.program_msix_entries(&mut s, &mut table, 6, &per_core), "only two entries left from 6");
    assert_eq!(table.log.len(), 8, "so the refused call wrote nothing at all");
    assert!(!xhci.program_msix_entries(&mut s, &mut table, 0, &[]), "an empty run is not programming");
    assert!(!pci.find(0x08, 0x05, 0x01).unwrap().program_msix_entries(&mut s, &mut table, 0, &per_core), "no MSI-X here");

    // A function whose table BAR was never assigned gets no window at all.
    let mut s = Sim::default();
    s.dev(0, 0x0B, 0, 0x1AF4, 0x1041, 0x01_0802, 0x00)
        .bar(0, 4 << 10, 0, true, false) // sized, but firmware assigned nothing
        .cap(0x40, 0x11, 0, 0x0003, 0xC000)
        .reg(0x44, 0x0000_0100, 0)
        .reg(0x48, 0x0000_0300, 0)
        .cap_list(0x40);
    let pci = s.scan();
    let nvme = pci.find(0x01, 0x08, 0x02).unwrap();
    let mut table = Table::new(4096);
    assert!(!nvme.program_msix(&mut s, &mut table, 0, Message::to_core(0, 0x40)), "no address to write the table through");
    assert!(!nvme.program_msix_entries(&mut s, &mut table, 0, &per_core));
    assert!(nvme.msix_table().is_none() && nvme.msix_pending().is_none());
    assert!(table.log.is_empty());
}

#[test]
fn enable_disable_and_read_only_bits() {
    let mut s = machine();
    let pci = s.scan();
    let sd = pci.find(0x08, 0x05, 0x01).unwrap();
    assert_eq!(sd.command(&s), 0);

    sd.enable(&mut s, true, false, true);
    assert_eq!(sd.command(&s), 0x0006);
    assert_eq!(writes(&s, 0, 0x0E, 0, 0x04).len(), 1);
    sd.enable(&mut s, true, false, true);
    assert_eq!(writes(&s, 0, 0x0E, 0, 0x04).len(), 1, "an enable that changes nothing writes nothing");

    sd.disable_intx(&mut s);
    assert_eq!(sd.command(&s), 0x0406);
    sd.disable_intx(&mut s);
    assert_eq!(writes(&s, 0, 0x0E, 0, 0x04).len(), 2, "and once is enough");

    sd.enable(&mut s, true, true, true);
    assert_eq!(sd.command(&s), 0x0407, "INTx disable survives");
    sd.disable(&mut s);
    assert_eq!(sd.command(&s), 0x0400, "only decoders and mastering come off");

    // Bits the device does not implement never land, and writing the register
    // replaces it, so INTx disable goes with them.
    sd.set_command(&mut s, 0x01C6);
    assert_eq!(sd.command(&s), 0x00C6, "only the bits in 0x4EF are real");
    assert_eq!(s.image(0, 0x0E, 0)[0x04 / 4] >> 16, CAPS, "status is untouched throughout");
}

#[test]
fn exact_log_lines() {
    let mut s = machine();
    let pci = s.scan();
    let mut lines: Vec<String> = Vec::new();
    pci.log_lines(&mut |l| lines.push(l.to_string()));
    assert_eq!(
        lines,
        vec![
            "pci 00:00.0 8086:3198 Host bridge, no interrupt",
            "pci 00:02.0 8086:3185 VGA compatible controller, BAR0 pref 0x90000000 16 MiB, BAR2 0xA0000000 4 MiB, BAR4 io 0x3000 64 B, INTA",
            "pci 00:0e.0 8086:31cc SD host controller, BAR0 unassigned, BAR2 0xA1400000 4 KiB, no interrupt",
            "pci 00:15.0 8086:31a8 USB 3 controller (xHCI), BAR0 0xA1200000 64 KiB, MSI-X table 0+0x100/8",
            "pci 00:16.0 1a03:2000 USB 2 controller (EHCI), MSI",
            "pci 00:17.0 8086:31e3 SATA controller (AHCI), BAR0 io 0x3060 8 B, BAR1 io 0x3070 4 B, BAR4 0xA1100000 16 KiB, MSI",
            "pci 00:1c.0 1a03:1150 PCI bridge, bus 01-01, INTB",
            "pci 00:1f.0 8086:31e7 ISA bridge, no interrupt",
            "pci 00:1f.1 8086:31d4 SMBus, BAR4 io 0x3040 64 B, INTC",
            "pci 00:1f.3 8086:3198 HD Audio, BAR0 pref 0xA1300000 16 KiB, INTD",
            "pci 01:00.0 8086:15b3 Ethernet controller, BAR0 0xA0800000 128 KiB, BAR2 0xA0004000 4 KiB, MSI",
        ]
    );
    for line in &lines {
        assert!(line.len() <= 192, "{}", line.len());
    }
}

#[test]
fn a_line_too_long_is_cut_not_wrapped() {
    let mut s = Sim::default();
    let d = s.dev(0, 3, 0, 0x10DE, 0x1234, 0x03_0000, 0x00);
    for slot in 0..6 {
        d.bar(slot, 4 << 20, 0xA000_0000 + slot as u64 * 0x40_0000, false, false);
    }
    let pci = s.scan();
    let mut lines: Vec<String> = Vec::new();
    pci.log_lines(&mut |l| lines.push(l.to_string()));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].len(), 192, "the line stops at the buffer");
    assert!(lines[0].starts_with("pci 00:03.0 10de:1234 VGA compatible controller, BAR0 0xA0000000 4 MiB"), "{}", lines[0]);
}

#[test]
fn finds_by_class_and_by_id() {
    let mut s = machine();
    let pci = s.scan();
    assert_eq!(pci.find(0x0C, 0x03, 0x30).map(|f| (f.bus, f.dev)), Some((0, 0x15)));
    assert_eq!(pci.find(0x01, 0x06, 0x01).map(|f| f.device), Some(0x31E3));
    assert_eq!(pci.find_id(0x8086, 0x31A8).map(|f| f.name()), Some("USB 3 controller (xHCI)"));
    assert_eq!(pci.find_id(0x8086, 0x15B3).map(|f| (f.bus, f.dev, f.func)), Some((1, 0, 0)));
    assert!(pci.find_id(0x8086, 0x1234).is_none(), "a device that is not there");
    assert!(pci.find(0x01, 0x08, 0x02).is_none(), "no NVMe in this machine");
    assert_eq!(pci.find_where(|f| f.bridge()).map(|f| f.dev), Some(0x1C));
    assert_eq!(pci.get(0).map(|f| f.dev), Some(0));
}

#[test]
fn the_bus_range_bounds_the_walk() {
    // A bridge claiming buses 2 to 8 must not be followed past the end of the
    // range, and one claiming the bus it sits on must not restart the walk.
    let mut s = Sim::default();
    s.dev(0, 0x1C, 0, 0x1A03, 0x1150, 0x06_0400, 0x01).bus_numbers(0, 2, 8);
    s.dev(0, 0x1D, 0, 0x1A03, 0x1151, 0x06_0400, 0x01).bus_numbers(0, 0, 4);
    s.dev(1, 0, 0, 0x10EC, 0x8126, 0x02_0000, 0x00).bar(0, 4 << 10, 0xFD00_0000, false, false);
    s.dev(2, 0, 0, 0x10EC, 0x8125, 0x02_0000, 0x00).bar(0, 4 << 10, 0xFE00_0000, false, false);

    let pci = s.scan_in(0, 1);
    assert_eq!(pci.iter().map(|f| (f.bus, f.dev, f.func)).collect::<Vec<(u8, u8, u8)>>(), vec![(0, 0x1C, 0), (0, 0x1D, 0), (1, 0, 0)]);
    assert!(!pci.overflow, "bus 2 is outside the range the MCFG entry gave");

    let pci = s.scan_in(0, 8);
    assert_eq!(pci.iter().filter(|f| f.bus == 2).count(), 1, "the wider range reaches it");
    assert_eq!(pci.iter().filter(|f| f.bus == 0).count(), 2, "the root bus is walked once");

    let pci = s.scan_in(2, 8);
    assert_eq!(pci.iter().map(|f| f.bus).collect::<Vec<u8>>(), vec![2], "starting at bus 2 sees only bus 2");
}

#[test]
fn a_bus_offered_twice_is_scanned_once() {
    // Two bridges for one link, as a switch leaves them: both claim bus 1.
    let mut s = Sim::default();
    s.dev(0, 0x1C, 0, 0x1A03, 0x1152, 0x06_0400, 0x01).bus_numbers(0, 1, 1);
    s.dev(0, 0x1D, 0, 0x1A03, 0x1153, 0x06_0400, 0x01).bus_numbers(0, 1, 1);
    s.dev(1, 0x00, 0, 0x1A03, 0x1154, 0x06_0400, 0x01).bus_numbers(1, 1, 1); // loops back
    s.dev(1, 0x1F, 0, 0x10EC, 0x8125, 0x02_0000, 0x00);
    let pci = s.scan();
    assert_eq!(pci.iter().filter(|f| f.bus == 1).count(), 2);
    assert_eq!(reads(&s, 1, 0x1F, 0, 0x00), 1, "bus 1 was walked once, not twice");
}

#[test]
fn an_empty_bus_yields_nothing() {
    let mut s = Sim::default();
    let pci = s.scan();
    assert!(pci.is_empty() && pci.get(0).is_none() && !pci.overflow);
    let mut lines = 0;
    pci.log_lines(&mut |_| lines += 1);
    assert_eq!(lines, 0);
}

#[test]
fn the_table_is_fixed_so_overflow_is_reported() {
    let mut s = Sim::default();
    for dev in 0..32u8 {
        let mut d = Dev::new(0, dev, 0, 0x1234, dev as u16, 0x02_0000, 0x80); // multi-function
        s.devs.push(d.clone());
        for func in 1..4 {
            d.func = func;
            s.devs.push(d.clone());
        }
    }
    let pci = s.scan();
    assert_eq!(pci.len(), pci::CAP, "the table holds 64 and no more");
    assert!(pci.overflow, "and says so");
    let mut lines = 0;
    pci.log_lines(&mut |_| lines += 1);
    assert_eq!(lines, pci::CAP);
    assert!(pci.iter().all(|f| f.name() == "Ethernet controller"));
}

#[test]
fn the_ecam_address_follows_the_mcfg_entry() {
    let ecam = pci::Ecam::new(0xE000_0000, 0, 0xFF);
    assert_eq!(ecam.address(0, 0, 0, 0), 0xE000_0000);
    assert_eq!(ecam.address(0, 1, 0, 0), 0xE000_8000);
    assert_eq!(ecam.address(0, 0, 3, 0), 0xE000_3000);
    assert_eq!(ecam.address(1, 0, 0, 0), 0xE010_0000);
    assert_eq!(ecam.address(0, 0x1F, 7, 0x10), 0xE00F_F010);
    assert_eq!(ecam.address(0, 0, 0, 0x1FF), 0xE000_01FC, "dwords only, and inside the page");
    assert!(ecam.covers(0) && ecam.covers(0xFF));

    // A second segment starts counting at its own first bus.
    let ecam = pci::Ecam::new(0x8000_0000, 0x20, 0x30);
    assert_eq!(ecam.address(0x20, 0, 0, 0), 0x8000_0000);
    assert_eq!(ecam.address(0x21, 0, 0, 0x10), 0x8010_0010);
    assert!(ecam.covers(0x20) && ecam.covers(0x30) && !ecam.covers(0x1F) && !ecam.covers(0x31));
    // Anything outside is no device rather than a fault, and nothing is read.
    assert_eq!(ecam.read32(0x1F, 0, 0, 0), 0xFFFF_FFFF);
    assert_eq!(ecam.read32(0x31, 0, 0, 0), 0xFFFF_FFFF);
    assert_eq!(ecam.read32(0x20, 32, 0, 0), 0xFFFF_FFFF);
    assert_eq!(ecam.read32(0x20, 0, 8, 0), 0xFFFF_FFFF);
}

fn dword(bus: u8, dev: u8, func: u8, off: usize) -> usize {
    (bus as usize) << 18 | (dev as usize) << 13 | (func as usize) << 10 | (off / 4)
}

#[test]
fn a_real_ecam_window_scans_like_any_other() {
    // Config space in a buffer two buses wide, read through the volatile path
    // the kernel uses. What is not set up stays all ones, as no device answers.
    let mut space = vec![0xFFFF_FFFFu32; 2 * 0x4_0000];
    {
        let mut poke = |bus: u8, dev: u8, func: u8, off: usize, value: u32| space[dword(bus, dev, func, off)] = value;
        for (bus, dev) in [(0u8, 0u8), (0, 0x1C), (1, 0)] {
            for off in (0..0x40).step_by(4) {
                poke(bus, dev, 0, off, 0); // a plain header, no windows
            }
            poke(bus, dev, 0, 0x00, 0xFFFF_FFFF); // still nothing answering there
        }
        poke(0, 0, 0, 0x00, 0x3198_8086); // host bridge
        poke(0, 0, 0, 0x08, 0x0600_0000);
        poke(0, 0x1C, 0, 0x00, 0x1150_1A03); // and a bridge to bus 1
        poke(0, 0x1C, 0, 0x08, 0x0604_0000);
        poke(0, 0x1C, 0, 0x0C, 1 << 16);
        poke(0, 0x1C, 0, 0x18, 1 << 8 | 1 << 16);
        poke(1, 0, 0, 0x00, 0x15B3_8086); // Ethernet behind it
        poke(1, 0, 0, 0x04, 0x0002_0000); // memory decoding on
        poke(1, 0, 0, 0x0C, 0);           // a plain header
        poke(1, 0, 0, 0x08, 0x0200_0000);
        poke(1, 0, 0, 0x10, 0xA080_0004); // 64-bit memory BAR
    }

    let base = space.as_mut_ptr() as usize;
    let mut ecam = pci::Ecam::new(base, 0, 1);
    let mut pci = Pci::new();
    pci.scan(&mut ecam, 0, 1);
    assert_eq!(pci.iter().map(|f| (f.bus, f.dev, f.func)).collect::<Vec<(u8, u8, u8)>>(), vec![(0, 0, 0), (0, 0x1C, 0), (1, 0, 0)]);
    assert!(!pci.overflow);
    assert_eq!(pci.find(0x06, 0x04, 0).map(|f| (f.secondary, f.subordinate)), Some((1, 1)));
    let eth = pci.find(0x02, 0x00, 0).unwrap();
    // Memory in a buffer is writable down to the last bit, so sizing sees one
    // dword of window. What matters here is the address came back unchanged.
    assert_eq!((eth.bars[0].kind, eth.bars[0].size), (BarKind::Mem64, 16));
    assert_eq!(eth.memory_bar(0), Some(0xA080_0000));
    assert_eq!(space[dword(1, 0, 0, 0x10)], 0xA080_0004, "the type bits survived too");
    assert_eq!(space[dword(1, 0, 0, 0x14)], 0);

    // Outside the window nothing answers, so nothing is found.
    let mut pci = Pci::new();
    pci.scan(&mut ecam, 2, 3);
    assert!(pci.is_empty() && !pci.overflow);
}

// Multi-core. The bus below is one a kernel shares between cores, so every core
// has its own handle on it: the `&mut` the layer asks for then proves only that
// one core is inside its own handle, and the read-modify-writes of a command or
// a control word would lose a change without the bracket. What this bus does in
// `acquire` and `release` is what the kernel would do with a spinlock over one
// MCFG window, and what a legacy 0xCF8/0xCFC implementation has to do over its
// index and data ports, where even a single access is two steps.

/// A config write on the shared bus: the bracket it happened in, the core that
/// issued it, where it landed, and what it carried.
type Write = (u32, u8, u8, u8, u8, u16, u32);

/// A bus several cores can be on at once: the register file behind a mutex, and
/// one bus lock that covers a whole read-modify-write sequence.
struct Bus {
    devs: Mutex<Vec<Dev>>,
    lock: AtomicBool,
    brackets: AtomicU32,
    /// Every config write, so a test can see whether two sequences interleaved.
    log: Mutex<Vec<Write>>,
}

thread_local! {
    /// The bracket this core is inside, or none.
    static BRACKET: Cell<u32> = const { Cell::new(0) };
}

/// One core's handle on a shared bus.
struct Core<'a> {
    bus: &'a Bus,
    id: u8,
}

impl Bus {
    fn shared(sim: &Sim) -> Bus {
        Bus {
            devs: Mutex::new(sim.devs.clone()),
            lock: AtomicBool::new(false),
            brackets: AtomicU32::new(0),
            log: Mutex::new(Vec::new()),
        }
    }

    fn find(devs: &[Dev], bus: u8, dev: u8, func: u8) -> Option<&Dev> {
        devs.iter().find(|d| d.bus == bus && d.dev == dev && d.func == func)
    }

    fn find_mut(devs: &mut [Dev], bus: u8, dev: u8, func: u8) -> Option<&mut Dev> {
        devs.iter_mut().find(|d| d.bus == bus && d.dev == dev && d.func == func)
    }

    /// A register as the bus holds it now.
    fn image(&self, bus: u8, dev: u8, func: u8, off: u16) -> u32 {
        Bus::find(&self.devs.lock().unwrap(), bus, dev, func).unwrap().d[off as usize / 4]
    }

    /// Config writes to one register, in the order they landed.
    fn writes(&self, bus: u8, dev: u8, func: u8, off: u16) -> Vec<u32> {
        self.log.lock().unwrap().iter().filter(|w| w.2 == bus && w.3 == dev && w.4 == func && w.5 == off).map(|w| w.6).collect()
    }

    /// The brackets the layer took, as runs of (number, core, writes): a
    /// sequence that interleaved with another shows up twice, or with two cores.
    fn runs(&self) -> Vec<(u32, u8, usize)> {
        let mut out: Vec<(u32, u8, usize)> = Vec::new();
        for (bracket, core, _, _, _, _, _) in self.log.lock().unwrap().iter() {
            if *bracket == 0 {
                continue; // a lone access, which needs no bracket
            }
            match out.last_mut() {
                Some((last, _, count)) if *last == *bracket => *count += 1,
                _ => {
                    assert!(out.iter().all(|(seen, _, _)| *seen != *bracket), "bracket {bracket} came back after it ended");
                    out.push((*bracket, *core, 1));
                }
            }
        }
        out
    }

    /// Forget the writes so far, so a test counts only what comes after. The
    /// bracket counter keeps running, which is what `taken` deltas are for.
    fn forget(&self) {
        self.log.lock().unwrap().clear();
    }

    fn taken(&self) -> u32 {
        self.brackets.load(Ordering::Relaxed)
    }
}

impl Config for Core<'_> {
    fn read32(&self, bus: u8, dev: u8, func: u8, off: u16) -> u32 {
        Bus::find(&self.bus.devs.lock().unwrap(), bus, dev, func).map_or(0xFFFF_FFFF, |d| d.d[off as usize / 4])
    }

    fn write32(&mut self, bus: u8, dev: u8, func: u8, off: u16, value: u32) {
        {
            let mut devs = self.bus.devs.lock().unwrap();
            if let Some(d) = Bus::find_mut(&mut devs, bus, dev, func) {
                let at = off as usize / 4;
                d.d[at] = value & d.wr[at] | d.d[at] & !d.wr[at];
            }
        }
        self.bus.log.lock().unwrap().push((BRACKET.get(), self.id, bus, dev, func, off, value));
    }

    fn acquire(&mut self) {
        while self.bus.lock.swap(true, Ordering::Acquire) {
            thread::yield_now();
        }
        BRACKET.set(self.bus.brackets.fetch_add(1, Ordering::Relaxed) + 1);
    }

    fn release(&mut self) {
        BRACKET.set(0);
        self.bus.lock.store(false, Ordering::Release);
    }
}

/// A window over an MSI-X table shared between cores. The entries are 16 bytes
/// apart, so one core's entry never touches another's; the mutex keeps the
/// simulated memory and its log straight.
struct Window<'a> {
    table: &'a Mutex<Table>,
}

impl Mmio for Window<'_> {
    fn read32(&self, offset: usize) -> u32 {
        self.table.lock().unwrap().read32(offset)
    }

    fn write32(&mut self, offset: usize, value: u32) {
        self.table.lock().unwrap().write32(offset, value);
    }
}

/// Scan a shared bus the way a driver would, and hand back one function.
fn scan_shared(bus: &Bus) -> pci::Function {
    let mut core = Core { bus, id: 0 };
    let mut pci = Pci::new();
    pci.scan(&mut core, 0, 0xFF);
    *pci.get(0).expect("the function is there")
}

/// One xHCI: eight MSI-X entries in BAR0, and a command register that takes
/// writes. This is what the cores below contend for.
fn msix_machine() -> Sim {
    let mut s = Sim::default();
    s.dev(0, 0x15, 0, 0x8086, 0x31A8, 0x0C_0330, 0x00)
        .bar(0, 64 << 10, 0xA120_0000, true, false)
        .command(0)
        .cap(0x70, 0x11, 0, 0x4007, 0xC000)
        .reg(0x74, 0x0000_0100, 0)
        .reg(0x78, 0x0000_0300, 0)
        .cap_list(0x70);
    s
}

/// One AHCI: 64-bit MSI with per-vector masking, eight vectors available.
fn msi_machine() -> Sim {
    let mut s = Sim::default();
    s.dev(0, 0x17, 0, 0x8086, 0x31E3, 0x01_0601, 0x00)
        .command(0)
        .cap(0x50, 0x05, 0, 0b011 << 1 | 1 << 7 | 1 << 8, 0x0071)
        .reg(0x54, 0, 0xFFFF_FFFF)
        .reg(0x58, 0, 0xFFFF_FFFF)
        .reg(0x5C, 0, 0x0000_FFFF)
        .reg(0x60, 0, 0)
        .reg(0x64, 0x0000_FFFF, 0x0000_FFFF)
        .cap_list(0x50);
    s
}

#[test]
fn a_change_outside_a_bracket_is_lost_and_one_inside_is_not() {
    let bus = Bus::shared(&msix_machine());
    let mut one = Core { bus: &bus, id: 1 };
    let mut two = Core { bus: &bus, id: 2 };

    // Two cores, one command register, nothing between the read and the write:
    // the second write-back drops the first change. This is a driver touching
    // the register by hand instead of going through the layer.
    let a = one.read16(0, 0x15, 0, 0x04);
    let b = two.read16(0, 0x15, 0, 0x04);
    one.write16(0, 0x15, 0, 0x04, a | COMMAND_BUS_MASTER);
    two.write16(0, 0x15, 0, 0x04, b | COMMAND_MEMORY);
    assert_eq!(one.read16(0, 0x15, 0, 0x04) & 0b111, COMMAND_MEMORY, "bus mastering never landed");

    // The same two changes through the layer, each in a bracket of its own.
    let f = scan_shared(&bus);
    f.set_command(&mut one, 0);
    f.enable(&mut one, true, false, false);
    f.enable(&mut two, false, false, true);
    assert_eq!(f.command(&one), COMMAND_MEMORY | COMMAND_BUS_MASTER, "both changes survive");
    assert_eq!(f.command(&two), COMMAND_MEMORY | COMMAND_BUS_MASTER, "seen from either core");
}

#[test]
fn four_cores_bring_up_one_function_at_the_same_time() {
    let bus = Bus::shared(&msix_machine());
    let f = scan_shared(&bus);
    assert_eq!(f.caps.msix.map(|m| m.entries), Some(8));
    let before = bus.taken();
    bus.forget(); // the scan's own bracket is not part of what is being checked
    let table = Mutex::new(Table::new(4096));
    let (shared, window) = (&bus, &table);

    thread::scope(|scope| {
        for id in 0..4u8 {
            scope.spawn(move || {
                let mut core = Core { bus: shared, id };
                let mut win = Window { table: window };
                // One core, one queue: its own bit in the command register, its
                // own vector on its own APIC, its own mask.
                match id {
                    0 => f.enable(&mut core, false, true, false),
                    1 => f.enable(&mut core, true, false, false),
                    2 => f.enable(&mut core, false, false, true),
                    _ => f.disable_intx(&mut core),
                }
                assert!(f.program_msix(&mut core, &mut win, id as usize, Message::to_core(id, 0x40 + id)));
                assert!(f.set_msix_mask(&mut win, id as usize, true), "masked until the queue runs");
            });
        }
    });

    let core = Core { bus: &bus, id: 0 };
    assert_eq!(f.command(&core), COMMAND_IO | COMMAND_MEMORY | COMMAND_BUS_MASTER | COMMAND_INTX_DISABLE, "every change is there");
    assert_eq!(bus.writes(0, 0x15, 0, 0x04).len(), 4, "each core wrote the command register once");
    assert_eq!(bus.image(0, 0x15, 0, 0x70) >> 16, u32::from(MSIX_ENABLE | 7), "enabled, function mask off, size kept");

    // Four entries, four cores, four vectors, and the mask its owner set.
    {
        let table = table.lock().unwrap();
        for id in 0..4u32 {
            assert_eq!(table.read32(0x100 + (id * 16) as usize), 0xFEE0_0000 | id << 12, "entry {id} goes to APIC {id}");
            assert_eq!(table.read32(0x108 + (id * 16) as usize), 0x40 + id, "and to its own vector");
            assert_eq!(table.read32(0x10C + (id * 16) as usize), 1, "masked by its own core");
        }
    }

    // Eight sequences, each whole, each from one core.
    assert_eq!(bus.taken() - before, 8, "three enables, one INTx, four MSI-X controls");
    let seen = bus.runs();
    assert_eq!(seen.len(), 8, "no two sequences interleaved");
    assert!(seen.iter().all(|(_, _, count)| *count == 1), "each wrote once: {seen:?}");
    assert_eq!(bus.log.lock().unwrap().iter().filter(|w| w.0 != 0).count(), 8, "nothing wrote outside a bracket");

    // And after boot the same four cores still pause and resume the device's
    // interrupts at once, one function mask between them.
    thread::scope(|scope| {
        for id in 0..4u8 {
            scope.spawn(move || {
                let mut core = Core { bus: shared, id };
                assert!(f.set_msix_function_mask(&mut core, id % 2 == 0));
            });
        }
    });
    let control = bus.image(0, 0x15, 0, 0x70) >> 16;
    assert_eq!(control & u32::from(MSIX_ENABLE), u32::from(MSIX_ENABLE), "MSI-X stayed on");
    let mask = control & u32::from(MSIX_FUNCTION_MASK);
    assert!(mask == 0 || mask == u32::from(MSIX_FUNCTION_MASK), "the function mask is on or off, whichever core wrote last, never a torn mix");
    assert_eq!(control & 0x7FF, 7, "and it is still an eight-entry table");
    assert_eq!(bus.taken() - before, 12, "four more brackets, one per core");
}

#[test]
fn only_the_read_modify_writes_take_the_lock() {
    let bus = Bus::shared(&msix_machine());
    let msi_bus = Bus::shared(&msi_machine());
    let f = scan_shared(&bus);
    let ahci = scan_shared(&msi_bus);
    let mut core = Core { bus: &bus, id: 1 };
    let mut msi_core = Core { bus: &msi_bus, id: 2 };
    let table = Mutex::new(Table::new(4096));
    let mut window = Window { table: &table };

    let start = bus.taken();
    f.enable(&mut core, true, true, true);
    assert_eq!(bus.taken() - start, 1, "read the command, write it back");
    let start = bus.taken();
    f.disable(&mut core);
    assert_eq!(bus.taken() - start, 1);
    let start = bus.taken();
    f.disable_intx(&mut core);
    assert_eq!(bus.taken() - start, 1);
    let start = bus.taken();
    f.set_command(&mut core, 0);
    assert_eq!(bus.taken() - start, 0, "writing the register whole is one access, and the read under write16 only keeps the read-only half");
    let start = bus.taken();
    f.program_msix(&mut core, &mut window, 1, Message::to_core(1, 0x41));
    assert_eq!(bus.taken() - start, 1, "the entry needs no lock, the control word does");
    let start = bus.taken();
    f.program_msix_entries(&mut core, &mut window, 2, &[Message::to_core(2, 0x42), Message::to_core(3, 0x43)]);
    assert_eq!(bus.taken() - start, 1, "two entries to two cores, one control write");
    let start = bus.taken();
    f.set_msix_function_mask(&mut core, true);
    assert_eq!(bus.taken() - start, 1);
    let start = bus.taken();
    f.set_msix_mask(&mut window, 1, false);
    f.mask_msix_entries(&mut window, 2, 2, false);
    f.command(&core);
    assert_eq!(f.msix_pending_bit(&window, 1), Some(false));
    assert_eq!(bus.taken() - start, 0, "single accesses take no lock at all");

    let start = msi_bus.taken();
    assert!(ahci.program_msi(&mut msi_core, Message::to_core(2, 0x48), 4));
    assert_eq!(msi_bus.taken() - start, 1, "the message registers and the control word are one sequence");
    let start = msi_bus.taken();
    assert!(ahci.set_msi_mask(&mut msi_core, 0x0F));
    assert_eq!(ahci.msi_mask(&msi_core), Some(0x0F));
    assert_eq!(ahci.msi_pending(&msi_core), Some(0));
    assert_eq!(msi_bus.taken() - start, 0, "a mask write is one dword");

    // Four entries to four cores on two functions at once: the runs stay apart.
    let start = bus.taken();
    assert!(f.program_msix_entries(&mut core, &mut window, 4, &[Message::to_core(0, 0x50), Message::to_core(1, 0x51), Message::to_core(2, 0x52), Message::to_core(3, 0x53)]));
    assert_eq!(bus.taken() - start, 1);
    let table = table.lock().unwrap();
    for id in 0..4u32 {
        assert_eq!(table.read32(0x140 + (id * 16) as usize), 0xFEE0_0000 | id << 12);
        assert_eq!(table.read32(0x148 + (id * 16) as usize), 0x50 + id);
    }
}

// The resource side: what a bridge says it can reach, what the pool hands out
// of it, and what a function ends up with. Same simulated bus, so a write to a
// BAR is a write to a register image that answers with only the bits the
// device implements.

/// A bridge: the bus numbers, and the two memory windows it decodes. The words
/// are writable, because firmware wrote them and a driver may rewrite them.
/// The base and the inclusive limit of a window as the two 12-bit fields of one
/// dword, both in 1 MiB units: base in bits 15:4, limit in bits 31:20 - the
/// limit field sits where the address bits are. The inverse of what the layer
/// reads back, nibble for nibble.
fn aperture_words(start: u64, end: u64) -> u32 {
    let base = ((start >> 20) as u32 & 0xFFF) << 4;
    let limit = (end - 1) as u32 & 0xFFF0_0000;
    base | limit
}

/// A bridge aperture as a start and an exclusive end; `None` is a window the
/// bridge decodes nothing of.
type Aperture = Option<(u64, u64)>;

/// A bridge: bus numbers, and the memory and prefetchable windows it decodes.
fn bridge(s: &mut Sim, bus: u8, dev: u8, func: u8, secondary: u8, subordinate: u8, windows: (Aperture, Aperture)) -> &mut Dev {
    let d = s.dev(bus, dev, func, 0x1a03, 0x1150, 0x06_0400, 0x01);
    d.bus_numbers(bus, secondary, subordinate);
    let (memory, prefetch) = windows;
    if let Some((start, end)) = memory {
        // Bits 3:0 of the memory window word are the BAR type: 001b, 32-bit.
        d.reg(0x20, aperture_words(start, end) | 1, 0xFFF0_FFF0);
    }
    if let Some((start, end)) = prefetch {
        let wide = start > u64::from(u32::MAX) || end > u64::from(u32::MAX);
        // Bits 3:1 of the prefetchable word are its type: 010b 64-bit, 001b
        // 32-bit, with bit 0 reserved and reading zero.
        d.reg(0x24, aperture_words(start, end) | if wide { 4 } else { 2 }, 0xFFF0_FFFC);
        d.reg(0x28, (start >> 32) as u32, 0xFFFF_FFFF);
        d.reg(0x2C, ((end - 1) >> 32) as u32, 0xFFFF_FFFF);
    }
    d
}

/// The aperture words hold 12 bits of a 1 MiB-granular base and the same of an
/// inclusive limit; a window that is off reads zero and stays None.
#[test]
fn reads_a_bridges_own_windows() {
    let mut s = Sim::default();
    bridge(&mut s, 0, 0x1C, 0, 1, 1, (Some((0xA000_0000, 0xA080_0000)), Some((0x4_0000_0000, 0x4_4000_0000))));
    let table = s.scan();
    let b = table.find_id(0x1a03, 0x1150).unwrap();
    let (memory, prefetch) = b.apertures(&s);
    assert_eq!(memory, Some(pci::Hole { start: 0xA000_0000, end: 0xA080_0000, prefetch: false, owner: pci::NO_OWNER }));
    assert_eq!(prefetch, Some(pci::Hole { start: 0x4_0000_0000, end: 0x4_4000_0000, prefetch: true, owner: pci::NO_OWNER }), "the upper half of a 64-bit window comes from its own two words");

    let mut off = Sim::default();
    bridge(&mut off, 0, 0x1C, 0, 1, 1, (None, None));
    let table = off.scan();
    assert_eq!(table.find_id(0x1a03, 0x1150).unwrap().apertures(&off), (None, None), "no window is a disabled one");
}

#[test]
fn a_pool_fills_from_the_top_and_shrinks_as_it_gives() {
    let mut pool = pci::Pool::new();
    pool.add(pci::Hole { start: 0xA000_0000, end: 0xA080_0000, prefetch: false, owner: 0 });
    // 64 KiB, then 4 KiB, then 4 KiB: down from the top, never overlapping.
    assert_eq!(pool.take(0, 64 << 10, 64 << 10, true), Some(0xA07F_0000));
    assert_eq!(pool.take(0, 4 << 10, 4 << 10, true), Some(0xA07E_F000));
    assert_eq!(pool.take(0, 4 << 10, 4 << 10, true), Some(0xA07E_E000));
    assert_eq!(pool.room(0), 0xA07E_E000 - 0xA000_0000, "the window is what is left under the last address given out");
    // A 1 MiB BAR does not fit in what remains.
    // A 1 MiB BAR still fits: it lands a whole alignment below the last address,
    // and the sliver between is given up, because a BAR may not straddle one.
    assert_eq!(pool.take(0, 1 << 20, 1 << 20, true), Some(0xA060_0000));
    assert_eq!(pool.room(0), 0x60_0000);
    assert_eq!(pool.take(0, 16 << 20, 16 << 20, true), None, "16 MiB does not fit in 6 MiB");
}

#[test]
fn a_reserved_range_moves_the_address_below_it() {
    let mut pool = pci::Pool::new();
    pool.add(pci::Hole { start: 0xA000_0000, end: 0xA100_0000, prefetch: false, owner: 3 });
    // A second segment's config space, in the middle of the window.
    pool.reserve(0xA0F0_0000, 0xA100_0000);
    // The top 4 MiB of the window would straddle the reservation, and the next
    // address down is a whole alignment away: a BAR is never written across
    // something else's window, and never half in it either.
    assert_eq!(pool.take(3, 4 << 20, 4 << 20, true), Some(0xA080_0000));
    assert_eq!(pool.holes[0].end, 0xA080_0000, "the window shrank to what is left under the address");
    pool.reserve(0xA060_0000, 0xA070_0000);
    // Of the two 4 MiB steps left, A040_0000 would straddle the new range and
    // A000_0000 does not.
    assert_eq!(pool.take(3, 4 << 20, 4 << 20, true), Some(0xA000_0000), "and again under the next range down");
}

#[test]
fn a_32_bit_window_never_goes_above_four_gigabytes() {
    let mut pool = pci::Pool::new();
    pool.add(pci::Hole { start: 0xFF00_0000, end: 0x4_4000_0000, prefetch: true, owner: 2 });
    assert_eq!(pool.take(2, 4 << 20, 4 << 20, true), Some(0xFFC0_0000), "a 32-bit BAR stops at the top of the low window");
    assert_eq!(
        pool.holes[1],
        pci::Hole { start: 1 << 32, end: 0x4_4000_0000, prefetch: true, owner: 2 },
        "the part above 4 GiB survives a take from below it"
    );
    // 12 MiB is left below 4 GiB, and the window above it is 1 GiB: a 16 MiB
    // 32-bit BAR fits neither, which is what `low` is for.
    assert_eq!(pool.take(2, 16 << 20, 16 << 20, true), None);
    assert_eq!(pool.take(2, 16 << 20, 16 << 20, false), Some(0x4_3F00_0000), "a 64-bit BAR is free to go above it");
    let mut high = pci::Pool::new();
    high.add(pci::Hole { start: 0x4_0000_0000, end: 0x4_4000_0000, prefetch: true, owner: 1 });
    assert_eq!(high.take(1, 4 << 20, 4 << 20, true), None, "a window that starts above 4 GiB cannot serve a 32-bit BAR at all");
}

#[test]
fn an_unassigned_bar_is_placed_below_its_bridge_and_read_back() {
    let mut s = Sim::default();
    bridge(&mut s, 0, 0x1C, 0, 1, 1, (Some((0xA000_0000, 0xA080_0000)), None));
    // An SD host with a 4 KiB 64-bit BAR the firmware never gave an address.
    s.dev(1, 0, 0, 0x8086, 0x31cc, 0x08_0501, 0x00).bar(0, 4 << 10, 0, true, false);
    let mut table = s.scan();
    assert_eq!(table.len(), 2);
    assert!(!table.list[1].bars[0].assigned(), "the scan keeps it unassigned");

    let mut pool = pci::Pool::new();
    let windows = table.fill_pool(&s, &mut pool);
    assert_eq!(windows, 1, "one bridge, one window");
    let out = table.assign(&mut s, &mut pool);
    assert_eq!((out.assigned, out.no_room, out.refused), (1, 0, 0), "{out:?}");
    assert_eq!(table.list[1].bars[0].addr, 0xA07F_F000, "at the top of the aperture the bridge opens");
    assert_eq!(s.image(1, 0, 0)[0x10 / 4] & !0xF, 0xA07F_F000, "the BAR answers with what was written");
    assert_eq!(s.image(1, 0, 0)[0x14 / 4], 0, "and the half above it with zero");
    assert_eq!(writes(&s, 1, 0, 0, 0x04).last(), Some(&0), "decoding was put back as it was found");
}

#[test]
fn a_window_is_used_once_and_what_is_already_there_is_left_behind() {
    let mut s = Sim::default();
    bridge(&mut s, 0, 0x1C, 0, 1, 1, (Some((0xA000_0000, 0xA080_0000)), None));
    // Two functions, one with a BAR firmware placed at the bottom, one without.
    // Multi-function, so the scan looks at function 1 at all.
    s.dev(1, 0, 0, 0x8086, 0x31cc, 0x08_0501, 0x80).bar(0, 4 << 10, 0xA000_0000, true, false);
    s.dev(1, 0, 1, 0x8086, 0x31cc, 0x08_0501, 0x00).bar(0, 64 << 10, 0, true, false);
    let mut table = s.scan();
    let mut pool = pci::Pool::new();
    table.fill_pool(&s, &mut pool);
    assert_eq!(pool.room(0), 0, "the window stops below the BAR already there, so nothing is left of it");
    let out = table.assign(&mut s, &mut pool);
    assert_eq!((out.assigned, out.no_room), (0, 1), "so nothing is left to take: {out:?}");
    assert_eq!(s.image(1, 0, 1)[0x10 / 4] & !0xF, 0, "and the unassigned BAR stays unassigned");
}

#[test]
fn a_function_on_the_root_bus_is_left_where_the_firmware_left_it() {
    let mut s = Sim::default();
    // An SD host on bus 0 with no bridge above it: the host bridge's own range
    // is not readable in a generic way, so the address is not ours to invent.
    s.dev(0, 0x1C, 0, 0x8086, 0x31cc, 0x08_0501, 0x00).bar(0, 4 << 10, 0, true, false);
    let mut table = s.scan();
    let mut pool = pci::Pool::new();
    table.fill_pool(&s, &mut pool);
    assert_eq!(pool.n_holes, 0);
    let out = table.assign(&mut s, &mut pool);
    assert_eq!((out.assigned, out.no_room, out.refused), (0, 1, 0), "{out:?}");
    assert_eq!(s.image(0, 0x1C, 0)[0x10 / 4] & !0xF, 0);
}

#[test]
fn a_window_below_a_bridge_that_does_not_cover_it_is_dropped() {
    let mut s = Sim::default();
    // A root port decoding 0xA000_0000 up, and a downstream port claiming a
    // window outside it. Firmware would not do it; a broken or hostile bridge
    // might, and a BAR placed there would answer nothing.
    bridge(&mut s, 0, 0x1C, 0, 1, 2, (Some((0xA000_0000, 0xA080_0000)), None));
    bridge(&mut s, 1, 0, 0, 2, 2, (None, Some((0xB000_0000, 0xB010_0000))));
    s.dev(2, 0, 0, 0x8086, 0x31cc, 0x08_0501, 0x00).bar(0, 4 << 10, 0, true, false);
    let mut table = s.scan();
    let mut pool = pci::Pool::new();
    let windows = table.fill_pool(&s, &mut pool);
    assert_eq!(windows, 1, "only the root port's window is usable");
    assert!(pool.overflow, "and the layer says a window was dropped");
    let out = table.assign(&mut s, &mut pool);
    assert_eq!((out.assigned, out.no_room), (0, 1), "the BAR is left at zero rather than put where nobody decodes it");
}

/// The check behind the `refused` count: an address written that does not read
/// back means the function does not decode there, and the BAR is put back and
/// left unassigned. An aligned address inside the size mask always reads back on
/// this model of a device, so the misaligned write stands in for one function
/// that will not take the address the layer chose.
#[test]
fn an_address_the_function_does_not_answer_is_refused() {
    let mut s = machine();
    let table = s.scan();
    let at = table.iter().position(|f| f.vendor == 0x8086 && f.device == 0x31e3).unwrap();
    let mut f = table.list[at];
    let before = f.bars[4];
    // Bit 4 of a BAR is not address: it reads back as it was, and the write is
    // undone.
    assert!(!pci::place(&mut s, &mut f, 4, 0xA110_0010), "an address the function does not echo");
    assert_eq!(f.bars[4], before, "and the BAR is left as the scan found it");
    // Slot 4 of an AHCI function is the memory BAR at configuration word 0x20.
    assert_eq!(writes(&s, 0, 0x17, 0, 0x20).last(), Some(&(0xA110_0000 | 0x4)), "put back at the end");
    // The address the device does implement is accepted, and the table follows.
    assert!(pci::place(&mut s, &mut f, 4, 0xA120_0000));
    assert_eq!((f.bars[4].addr, f.bars[4].size), (0xA120_0000, 16 << 10));
    assert_eq!(s.image(0, 0x17, 0)[0x24 / 4], 0, "the half above a 64-bit BAR moved with it");
}

#[test]
fn the_summary_line_counts_each_function_once() {
    let mut s = machine();
    s.dev(1, 0x1F, 0, 0x10EC, 0x8125, 0x02_0000, 0x00);
    let table = s.scan();
    let mut lines: Vec<String> = Vec::new();
    table.log_summary(&mut |l| lines.push(l.to_string()));
    assert_eq!(lines.len(), 1);
    assert_eq!(
        lines[0],
        "pci: 12 functions: usb 2, sata 1, sd 1, net 2, audio 1, display 1, bridge 1, other 3, no irq 4, BARs unassigned 1",
        "{}",
        lines[0]
    );
}

#[test]
fn categories_name_the_five_kinds_a_driver_wants() {
    let kind = |class, subclass, prog| {
        let f = pci::Function {
            bus: 0,
            dev: 0,
            func: 0,
            vendor: 0x8086,
            device: 0x1234,
            class,
            subclass,
            prog,
            revision: 0,
            header: 0,
            irq_line: 0,
            irq_pin: 0,
            secondary: 0,
            subordinate: 0,
            caps: pci::Caps::default(),
            bars: [pci::Bar::ABSENT; 6],
        };
        f.category()
    };
    use pci::Category as C;
    assert_eq!(kind(0x0C, 0x03, 0x30), C::Usb);
    assert_eq!(kind(0x0C, 0x03, 0x80), C::Usb, "xHCI with legacy support is still a USB host");
    assert_eq!(kind(0x0C, 0x03, 0x20), C::Usb, "and so is an EHCI on a board with no xHCI");
    assert_eq!(kind(0x01, 0x06, 0x01), C::Sata);
    assert_eq!(kind(0x08, 0x05, 0x01), C::Sd);
    assert_eq!(kind(0x02, 0x00, 0x00), C::Net);
    assert_eq!(kind(0x04, 0x03, 0x00), C::Audio);
    assert_eq!(kind(0x03, 0x00, 0x00), C::Display);
    assert_eq!(kind(0x06, 0x01, 0x00), C::Other, "an ISA bridge is not the bridge the count means");
    assert_eq!(kind(0x0C, 0x05, 0x00), C::Other, "an SMBus is neither a USB host nor a modem");

    // A type 1 header is a bridge whatever its class code claims.
    let mut bridge = pci::Function { header: 0x01, ..kind_fn(0x06, 0x04, 0) };
    assert_eq!(bridge.category(), C::Bridge);
    bridge.header = 0x81; // multi-function bridge
    assert_eq!(bridge.category(), C::Bridge);
}

/// A function with nothing but a class code, for the category checks.
fn kind_fn(class: u8, subclass: u8, prog: u8) -> pci::Function {
    pci::Function {
        bus: 0,
        dev: 0,
        func: 0,
        vendor: 0x8086,
        device: 0x1234,
        class,
        subclass,
        prog,
        revision: 0,
        header: 0,
        irq_line: 0,
        irq_pin: 0,
        secondary: 0,
        subordinate: 0,
        caps: pci::Caps::default(),
        bars: [pci::Bar::ABSENT; 6],
    }
}

#[test]
fn msi_can_be_switched_off_and_on_again_without_losing_the_message() {
    let mut s = machine();
    let table = s.scan();
    let ahci = table.iter().position(|f| f.vendor == 0x8086 && f.device == 0x31e3).unwrap();
    let f = table.list[ahci];
    assert!(f.program_msi(&mut s, Message::to_core(2, 0x48), 1));
    assert!(f.set_msi_enable(&mut s, false), "and the call answers true with no capability to change");
    let control = |s: &Sim| (s.image(0, 0x17, 0)[0x50 / 4] >> 16) as u16;
    assert_eq!(control(&s) & 1, 0, "enable off");
    assert_eq!(control(&s) >> 4 & 7, 0, "the block still holds one message");
    assert_eq!(s.image(0, 0x17, 0)[0x54 / 4], 0xFEE0_2000, "the address is untouched: core 2, nowhere else");
    assert_eq!(s.image(0, 0x17, 0)[0x5c / 4] & 0xFFFF, 0x48, "so is the vector");
    assert!(f.set_msi_enable(&mut s, true));
    assert_eq!(control(&s) & 1, 1, "back on, with the same message");
    let xhci = table.list[table.iter().position(|f| f.vendor == 0x8086 && f.device == 0x31a8).unwrap()];
    assert!(!xhci.set_msi_enable(&mut s, false), "MSI-X alone has no MSI enable bit to clear, and the answer says so");
}

#[test]
fn the_mcfg_choice_takes_segment_zero_and_a_real_window() {
    use pci::Mcfg;
    // The 5070: one allocation, buses 0 to 255, under the 512 MiB top.
    let one = [Mcfg { base: 0xE000_0000, segment: 0, start_bus: 0, end_bus: 0xFF }];
    assert_eq!(Mcfg::boot(&one), Some(&one[0]));

    // A second segment listed first: the boot scan still wants segment 0, which
    // is where the root complex and every device the firmware mentioned sits.
    let two = [
        Mcfg { base: 0x5000_0000, segment: 1, start_bus: 0x30, end_bus: 0x3F },
        Mcfg { base: 0xE000_0000, segment: 0, start_bus: 0, end_bus: 0xFF },
    ];
    assert_eq!(Mcfg::boot(&two), Some(&two[1]), "segment 0 wins over the first listed");

    // Firmware that left an allocation with no address, and one whose range
    // cannot be walked: both are skipped, and the first usable one answers.
    let broken = [
        Mcfg { base: 0, segment: 0, start_bus: 0, end_bus: 0xFF },
        Mcfg { base: 0xF000_0000, segment: 0, start_bus: 0x10, end_bus: 0x04 },
        Mcfg { base: 0xE000_0000, segment: 0, start_bus: 0, end_bus: 0xFF },
    ];
    assert_eq!(Mcfg::boot(&broken), Some(&broken[2]), "a zero base is no window at all");

    // Nothing usable: the caller logs it and every driver refuses on its own.
    assert_eq!(Mcfg::boot(&[]), None);
    assert_eq!(Mcfg::boot(&[Mcfg::default()]), None);

    // Only the allocation's own range answers for a bus.
    let split = [
        Mcfg { base: 0xE000_0000, segment: 0, start_bus: 0, end_bus: 0x7F },
        Mcfg { base: 0xF000_0000, segment: 0, start_bus: 0x80, end_bus: 0xFF },
    ];
    assert!(split[0].covers(0x7F) && !split[0].covers(0x80));
    assert!(split[1].covers(0x80) && !split[1].covers(0x7F));
}

/// The bug the first Wyse boot found: when a bridge's own memory aperture is
/// switched off (base and limit both zero, which is what firmware leaves when
/// it does not want the window), the scan reports it as absent, so `fill_pool`
/// adds no window for the functions below it. `assign` must then leave their
/// BARs alone. It used to fall through to the shared pool and take a window
/// owned by some other bridge - or, with no window anywhere, index `holes[0]`
/// of an empty list and panic.
#[test]
fn a_bridge_with_no_window_leaves_its_functions_unassigned() {
    let mut s = Sim::default();
    // A root port with its memory window off, opening bus 1.
    // The bridge is multifunction, so the scan walks its functions; the AHCI
    // function sits below it on bus 1, which the bridge opens.
    let d = s.dev(0, 0x1C, 0, 0x1a03, 0x1150, 0x06_0400, 0x81);
    d.bus_numbers(0, 1, 1);
    // BAR5 is the last slot of a type 0 header, so the model has to hold the
    // register pair at 0x24 explicitly: a 32-bit ABAR of 8 KiB, unassigned.
    let ahci = s.dev(1, 0x1F, 2, 0x8086, 0x2922, 0x01_0601, 0x00);
    ahci.reg(0x24, 0, 0xFFFF_E000); // 8 KiB, no address: the case worth taking
    let mut table = s.scan();
    // The scan walks a bridge's functions but opens its bus only when the
    // bridge is function 0, so the AHCI function is added by hand, as a
    // machine whose firmware placed a device behind a window-less bridge
    // would still have it in the table.
    assert_eq!(table.len(), 1);
    let dev = super::pci::probe(&mut s, 1, 0x1F, 2).expect("the AHCI function");

    assert_eq!(dev.class_code(), 0x01_0601);
    table.push(dev);
    assert_eq!(table.len(), 2);
    let mut pool = pci::Pool::new();
    assert_eq!(table.fill_pool(&s, &mut pool), 0, "no window at all");

    let out = table.assign(&mut s, &mut pool);
    assert_eq!((out.assigned, out.no_room, out.refused), (0, 1, 0), "{out:?}");
    assert_eq!(s.image(1, 0x1F, 2)[0x24 / 4] & !0xF, 0, "BAR5 is left at zero, not moved into another bridge's window");
}

/// And with windows elsewhere in the machine, the function under the
/// window-less bridge must still not take one of them: the window belongs to
/// the bridge that opened it.
#[test]
fn a_windowless_bridge_does_not_borrow_another_bridges_window() {
    let mut s = Sim::default();
    // Two root ports: one with a window, one without.
    bridge(&mut s, 0, 0x1C, 0, 1, 1, (Some((0xA000_0000, 0xA080_0000)), None));
    bridge(&mut s, 0, 0x1D, 0, 2, 2, (None, None));
    // A device below each, both with an unassigned 4 KiB BAR.
    s.dev(1, 0, 0, 0x8086, 0x31cc, 0x08_0501, 0x00).bar(0, 4 << 10, 0, true, false);
    s.dev(2, 0, 0, 0x8086, 0x31cc, 0x08_0501, 0x00).bar(0, 4 << 10, 0, true, false);
    let mut table = s.scan();
    let mut pool = pci::Pool::new();
    assert_eq!(table.fill_pool(&s, &mut pool), 1, "one window, under the first root port");
    let out = table.assign(&mut s, &mut pool);
    assert_eq!((out.assigned, out.no_room), (1, 1), "{out:?}");
    assert_eq!(s.image(1, 0, 0)[0x10 / 4] & !0xF, 0xA07F_F000, "the function under the open bridge gets the window");
    assert_eq!(s.image(2, 0, 0)[0x10 / 4] & !0xF, 0, "the other one stays unassigned");
}

/// The case the scan exists for, and the one a first boot on a fresh board
/// finds: a controller whose BAR the firmware left at zero. Reading zero and
/// moving on is what made an xHCI's register window vanish, so the slot is
/// sized by the write, its type bits come from what read back, and the
/// assignment gives it an address in its bridge's window.
#[test]
fn a_bar_the_firmware_left_at_zero_is_sized_and_filled() {
    let mut s = Sim::default();
    bridge(&mut s, 0, 0x1C, 0, 1, 1, (Some((0xA000_0000, 0xA080_0000)), None));
    // An xHCI behind that bridge, 64-bit BAR0 of 64 KiB, no address at all. The
    // type bits are read-only, so the sizing write answers 0xFFFF_0004.
    let xhci = s.dev(1, 0, 0, 0x1b36, 0x000d, 0x0c_0330, 0x00);
    xhci.reg(0x10, 0b0100, 0xFFFF_0000); // the type bits are read-only
    xhci.reg(0x14, 0, 0xFFFF_FFFF); // the upper half is inside the mask whole
    let mut table = s.scan();
    assert_eq!(table.len(), 2, "the function is enumerated even with no address");
    let before = table.list[1];
    assert_eq!(before.bars[0].kind, pci::BarKind::Mem64, "its type bits came from the write");
    assert_eq!(before.bars[0].size, 64 << 10, "sized by the mask, not by the zero it holds");
    assert!(!before.bars[0].assigned(), "and still without an address");
    assert_eq!(before.bars[1].kind, pci::BarKind::High, "the upper half is its own, not a second BAR");
    for (slot, bar) in before.bars[2..6].iter().enumerate() {
        assert_eq!(bar.kind, pci::BarKind::Absent, "slot {} is not there", slot + 2);
    }

    let mut pool = pci::Pool::new();
    assert_eq!(table.fill_pool(&s, &mut pool), 1, "the window it needs is the bridge's");
    let out = table.assign(&mut s, &mut pool);
    assert_eq!((out.assigned, out.no_room, out.refused), (1, 0, 0), "{out:?}");
    assert_eq!(table.list[1].bars[0].addr, 0xA07F_0000, "at the top of the window, 64 KiB aligned");
    assert_eq!(s.image(1, 0, 0)[4], 0xA07F_0004, "the address and the type bits, as written");
    assert_eq!(s.image(1, 0, 0)[5], 0, "the upper half back to zero, below 4 GiB");
}
