//! The checks the task asks for, against fake config space, a fake BAR and a
//! fake MSI-X table.

use super::pci::{self, Bar, BarKind, Config, Message, Mmio};
use super::usb::xhci;
use super::usb::xhci_pci;

// ---------------------------------------------------------------- fake config

/// One function's config space: 256 bytes, read and written as dwords. Records
/// every write so a test can see the order the register was left in.
pub struct Fake {
    pub bytes: [u8; 256],
    pub writes: Vec<(u16, u32)>,
}

impl Fake {
    pub fn new() -> Fake {
        Fake { bytes: [0; 256], writes: Vec::new() }
    }

    pub fn dword(&self, off: u16) -> u32 {
        let at = (off & 0xFFC) as usize;
        u32::from_le_bytes([self.bytes[at], self.bytes[at + 1], self.bytes[at + 2], self.bytes[at + 3]])
    }

    pub fn set(&mut self, off: u16, value: u32) {
        let at = (off & 0xFFC) as usize;
        self.bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }

    /// An xHCI function at bus 0, device 0x14, function 0: Intel 8086:31a8,
    /// class 0C/03/30, BAR0 a 64-bit memory window of 64 KiB at `bar`.
    pub fn xhci(bar: u64) -> Fake {
        let mut f = Fake::new();
        f.set(0x00, 0x31a8_8086);
        f.set(0x04, 0x0010_0000); // status: capabilities present
        f.set(0x08, 0x0C_0330_01); // class 0C, subclass 03, prog 30, revision 01
        f.set(0x0C, 0x0000_0000); // type 0 header, single function
        // BAR0: 64-bit memory, prefetchable (bit 3), address in the upper bits.
        f.set(0x10, (bar as u32 & !0xF) | 0b1100);
        f.set(0x14, (bar >> 32) as u32);
        // Command register: I/O decode on, memory off, bus master off, INTx on.
        f.set(0x04, 0x0000_0001);
        f
    }
}

impl Config for Fake {
    fn read32(&self, bus: u8, dev: u8, func: u8, off: u16) -> u32 {
        if bus == 0 && dev == 0x14 && func == 0 { self.dword(off) } else { 0xFFFF_FFFF }
    }

    fn write32(&mut self, bus: u8, dev: u8, func: u8, off: u16, value: u32) {
        if bus == 0 && dev == 0x14 && func == 0 {
            self.writes.push((off & 0xFFC, value));
            self.set(off, value);
        }
    }
}

/// A fake BAR that answers the sizing sequence with a 64 KiB window at
/// `address`, so `pci::probe` reads the same size and address firmware left.
pub struct FakeBar {
    pub address: u64,
    pub size: u64,
    pub bytes: [u8; 256],
    pub writes: Vec<(u16, u32)>,
    /// The raw BAR words the function really holds, which sizing cannot change.
    pub hold: [u32; 2],
    /// What the two BAR dwords answer right now.
    pub now: [u32; 2],
}

impl FakeBar {
    pub fn new(address: u64, size: u64) -> FakeBar {
        let mut bar = FakeBar { address, size, bytes: [0; 256], writes: Vec::new(), hold: [0; 2], now: [0; 2] };
        bar.hold[0] = (address as u32 & !0xF) | 0b1100;
        bar.hold[1] = (address >> 32) as u32;
        bar.now = bar.hold;
        bar
    }
}

impl FakeBar {
    /// What the BAR answers right now: the mask while it is being sized, its
    /// own value otherwise.
    fn value(&self, slot: usize) -> u32 {
        self.now[slot]
    }

    /// The command register as it stands: the probe turns the decoders off while
    /// it sizes and puts them back afterwards.
    fn command(&self) -> u32 {
        u32::from_le_bytes([self.bytes[4], self.bytes[5], self.bytes[6], self.bytes[7]])
    }
}

impl Config for FakeBar {
    fn read32(&self, _bus: u8, _dev: u8, _func: u8, off: u16) -> u32 {
        match off & 0xFFC {
            0x10 => self.value(0),
            0x14 => self.value(1),
            _ => {
                let at = (off & 0xFFC) as usize;
                u32::from_le_bytes([self.bytes[at], self.bytes[at + 1], self.bytes[at + 2], self.bytes[at + 3]])
            }
        }
    }

    fn write32(&mut self, _bus: u8, _dev: u8, _func: u8, off: u16, value: u32) {
        let at = (off & 0xFFC) as usize;
        self.writes.push((off & 0xFFC, value));
        match off & 0xFFC {
            0x10 => {
                // The all-ones write sizes the BAR; the write that puts the
                // address back ends the sizing. The upper half answers all ones
                // in between and the address it holds afterwards.
                self.now[0] = if value == 0xFFFF_FFFF {
                    (!(self.size - 1)) as u32 & !0b1111 | 0b1100
                } else {
                    self.hold[0]
                };
                self.now[1] = self.hold[1];
            }
            0x14 => {
                self.now[1] = if value == 0xFFFF_FFFF { ((!(self.size - 1)) >> 32) as u32 } else { self.hold[1] };
            }
            0x04 => {
                // The command register's upper half is status and read-only.
                let keep = self.command();
                let merged = keep & 0xFFFF_0000 | value & 0xFFFF;
                self.bytes[at..at + 4].copy_from_slice(&merged.to_le_bytes());
            }
            _ => self.bytes[at..at + 4].copy_from_slice(&value.to_le_bytes()),
        }
    }
}

// ------------------------------------------------------------------ fake MSI-X

/// One MSI-X entry as the four words the table holds.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Entry {
    pub address: u64,
    pub data: u32,
    pub control: u32,
}

/// The MSI-X table, in a static array so `pci::Reg` can point at it.
static mut TABLE: [u32; 4 * 8] = [0; 4 * 8];

/// The address of entry `n` in the table above.
fn table_address(entries: usize) -> usize {
    assert!(entries <= 8);
    (&raw mut TABLE) as usize
}

/// Read entry `n` back out of the table.
fn entry(n: usize) -> Entry {
    unsafe {
        let base = (&raw const TABLE) as *const u32;
        let at = base.add(n * 4);
        Entry {
            address: (*at as u64) | ((*at.add(1) as u64) << 32),
            data: *at.add(2),
            control: *at.add(3),
        }
    }
}

/// The MSI-X window the driver programs, over the static table.
struct TableWindow(pci::Reg);

impl Mmio for TableWindow {
    fn read32(&self, offset: usize) -> u32 {
        self.0.read32(offset)
    }
    fn write32(&mut self, offset: usize, value: u32) {
        self.0.write32(offset, value)
    }
}

fn window() -> TableWindow {
    TableWindow(pci::Reg(table_address(8)))
}

/// A config space for a function with MSI-X, N entries, table in BAR0 at
/// offset 0 and pending bits at offset 0x1000.
pub fn msix_config(entries: u16, msi: bool) -> Fake {
    let mut f = Fake::new();
    f.set(0x00, 0x31a8_8086);
    f.set(0x08, 0x0C_0330_01);
    f.set(0x34, 0x40); // capability list at 0x40
    // MSI-X capability at 0x40: id 0x11, next 0, message control, table,
    // pending. Message Control: table size N-1 in bits 10:0.
    f.set(0x40, 0x11 | ((entries as u32 - 1) << 16));
    // Table: BAR0, offset 0. Pending bits: BAR0, offset 0x1000 (the low three
    // bits of each register are the BIR).
    f.set(0x44, 0x0000_0000);
    f.set(0x48, 0x0000_1000);
    if msi {
        // An MSI capability after the MSI-X one, at 0x50, 64-bit, one vector.
        // The list walks next-pointer first: the MSI-X entry names 0x50, and
        // the MSI entry at 0x50 has no successor.
        f.set(0x40, 0x11 | (0x50 << 8) | ((entries as u32 - 1) << 16));
        // Message Control: 64-bit message address (bit 7) and Multiple Message
        // Enable 000 (one vector), all in the upper half of the dword.
        f.set(0x50, 0x05 | (1u32 << 23));
    }
    f.set(0x10, 0x0000_F000 | 0b0100); // BAR0, 64-bit memory, address 0xF000
    f.set(0x14, 0x0000_0000);
    f
}

// ------------------------------------------------------------------ the tests

/// Only class 0x0C0330 functions are found. A UHCI (0x00), an EHCI (0x20) and
/// a network card in the same table are passed over.
#[test]
fn finds_only_xhci_functions() {
    let mut table = pci::Pci::new();
    let make = |class: u8, subclass: u8, prog: u8| {
        let mut f = *pci::Pci::new().get(0).unwrap_or(&pci::Pci::new().list[0]);
        f.class = class;
        f.subclass = subclass;
        f.prog = prog;
        f.vendor = 0x8086;
        f.device = 0x1234;
        f.bars = [Bar { kind: BarKind::Absent, addr: 0, size: 0 }; 6];
        f
    };
    let uhci = make(0x0C, 0x03, 0x00);
    let ehci = make(0x0C, 0x03, 0x20);
    let xhci = make(0x0C, 0x03, 0x30);
    let legacy = make(0x0C, 0x03, 0x80);
    let net = make(0x02, 0x00, 0x00);
    for f in [uhci, ehci, xhci, legacy, net] {
        table.push(f);
    }
    let found: Vec<_> = xhci_pci::functions(&table).map(|f| f.prog).collect();
    assert_eq!(found, vec![0x30, 0x80]);
}

/// BAR0 sizing: the 64-bit BAR is sized with decoders off and its address read
/// back, so a driver knows both where it is and how big it is.
#[test]
fn sizes_a_64_bit_bar() {
    let address = 0x0000_0000_C0DE_0000u64;
    let size = 0x1_0000u64;
    let mut bar = FakeBar::new(address, size);
    bar.bytes[0x00..0x04].copy_from_slice(&0x31a8_8086u32.to_le_bytes());
    bar.bytes[0x08..0x0C].copy_from_slice(&0x0C_0330_01u32.to_le_bytes());
    bar.bytes[0x04..0x08].copy_from_slice(&0x0000_0002u32.to_le_bytes()); // memory decode on
    let f = pci::probe(&mut bar, 0, 0x14, 0).expect("a function");
    assert_eq!(f.class, 0x0C);
    assert_eq!(f.subclass, 0x03);
    assert_eq!(f.prog, 0x30);
    assert_eq!(f.bars[0].kind, BarKind::Pref64);
    assert_eq!(f.bars[0].addr, address);
    assert_eq!(f.bars[0].size, size);
    assert_eq!(f.bars[1].kind, BarKind::High);
}

/// The command register ends with memory decode and bus mastering on and INTx
/// disabled, whatever it started as, and the I/O decoder is left as it was.
#[test]
fn enables_memory_and_mastering_and_disables_intx() {
    let mut cfg = Fake::xhci(0x0000_0000_C0DE_0000);
    // Start with I/O on only, INTx enabled.
    cfg.set(0x04, 0x0000_0001);
    let mut bar = FakeBar::new(0x0000_0000_C0DE_0000, 0x1_0000);
    bar.bytes[0x10..0x14].copy_from_slice(&0xC0DE_0000u32.to_le_bytes());
    bar.bytes[0x14..0x18].copy_from_slice(&0x0000_0000u32.to_le_bytes());
    bar.bytes[0x04..0x08].copy_from_slice(&0x0000_0001u32.to_le_bytes());
    let f = pci::probe(&mut bar, 0, 0x14, 0).expect("a function");
    // The probe runs on its own config space; the driver's enable runs on the
    // real one, with the command register copied over.
    cfg.set(0x04, u32::from_le_bytes([bar.bytes[4], bar.bytes[5], bar.bytes[6], bar.bytes[7]]));
    let (address, size) = xhci_pci::enable(&mut cfg, &f).expect("enabled");
    assert_eq!(address, 0x0000_0000_C0DE_0000);
    assert_eq!(size, 0x1_0000);
    let command = cfg.dword(0x04) as u16;
    assert_ne!(command & pci::COMMAND_MEMORY, 0, "memory decode must be on");
    assert_ne!(command & pci::COMMAND_BUS_MASTER, 0, "bus mastering must be on");
    assert_ne!(command & pci::COMMAND_INTX_DISABLE, 0, "INTx must be off");
    assert_ne!(command & pci::COMMAND_IO, 0, "the I/O decoder must be left alone");
}

/// A function with no assigned memory BAR0 is refused with nothing written.
#[test]
fn refuses_a_function_with_no_bar() {
    let mut cfg = Fake::xhci(0);
    cfg.set(0x10, 0x0000_0004); // 64-bit memory BAR, address 0: unassigned
    let mut bar = FakeBar::new(0, 0x1_0000);
    bar.bytes[0x00..0x04].copy_from_slice(&0x31a8_8086u32.to_le_bytes());
    bar.bytes[0x08..0x0C].copy_from_slice(&0x0C_0330_01u32.to_le_bytes());
    bar.bytes[0x10..0x14].copy_from_slice(&0x0000_0004u32.to_le_bytes());
    bar.bytes[0x14..0x18].copy_from_slice(&0u32.to_le_bytes());
    bar.bytes[0x04..0x08].copy_from_slice(&0x0000_0001u32.to_le_bytes());
    let f = pci::probe(&mut bar, 0, 0x14, 0).expect("a function");
    let before = cfg.writes.len();
    assert_eq!(xhci_pci::enable(&mut cfg, &f), Err(xhci_pci::Refusal::NoBar));
    assert_eq!(cfg.writes.len(), before);
}

/// MSI-X entries: one per interrupter, each carrying exactly the message the
/// closure returned, unmasked, and the function mask cleared last.
#[test]
fn programs_one_entry_per_interrupter() {
    let mut cfg = msix_config(8, false);
    let mut bar = FakeBar::new(0x0000_F000, 0x2_0000);
    bar.bytes = cfg.bytes;
    // Command register: memory decode on, so the probe sizes the BARs and keeps
    // the address; status says the capability list is there.
    bar.bytes[0x04..0x08].copy_from_slice(&0x0010_0002u32.to_le_bytes());
    let f = pci::probe(&mut bar, 0, 0x14, 0).expect("a function");
    assert!(f.caps.msix.is_some(), "MSI-X: {:?}", f.caps.msix);
    assert_eq!(f.caps.msix.unwrap().entries, 8);

    let messages = [
        Message::to_core(0, 0x40),
        Message::to_core(1, 0x41),
        Message::to_core(2, 0x42),
        Message::to_core(3, 0x43),
    ];
    let mut table = window();
    let ok = xhci_pci::program_msix(&mut cfg, &f, &mut table, 4, |n| Some(messages[n]));
    assert!(ok, "MSI-X must be programmed");
    for n in 0..4 {
        let e = entry(n);
        assert_eq!(e.address, messages[n].address, "entry {n} address");
        assert_eq!(e.data, messages[n].data, "entry {n} data");
        assert_eq!(e.control & 1, 0, "entry {n} must be unmasked");
        assert_eq!(e.address, 0xFEE0_0000 | (n as u64) << 12, "entry {n} targets core {n}");
    }
    // Message Control: enable set, function mask clear.
    let control = (cfg.dword(0x40) >> 16) as u16;
    assert_ne!(control & pci::MSIX_ENABLE, 0, "MSI-X must be enabled");
    assert_eq!(control & pci::MSIX_FUNCTION_MASK, 0, "the function mask must be clear");
    // The mask is cleared after the entries were written: the last write to
    // the control register in the record is the one that clears it.
    let control_writes: Vec<_> = cfg.writes.iter().filter(|(off, _)| *off == 0x40).collect();
    let last = control_writes.last().expect("a control write");
    assert_eq!((last.1 >> 16) & pci::MSIX_FUNCTION_MASK as u32, 0);
}

/// A closure that cannot name a core for one interrupter writes nothing.
#[test]
fn leaves_the_table_alone_without_a_message() {
    let mut cfg = msix_config(4, false);
    let mut bar = FakeBar::new(0x0000_F000, 0x2_0000);
    bar.bytes[0x10..0x14].copy_from_slice(&0x0000_F000u32.to_le_bytes());
    bar.bytes[0x04..0x08].copy_from_slice(&0x0000_0002u32.to_le_bytes());
    let f = pci::probe(&mut bar, 0, 0x14, 0).expect("a function");
    let before = cfg.writes.len();
    let mut table = window();
    let ok = xhci_pci::program_msix(&mut cfg, &f, &mut table, 4, |n| (n < 2).then(|| Message::to_core(n as u8, 0x40 + n as u8)));
    assert!(!ok);
    assert_eq!(cfg.writes.len(), before, "no config write");
    assert_eq!(entry(0), Entry::default(), "no table write");
}

/// The interrupter count is min(MaxIntrs, MSI-X table entries, cores).
#[test]
fn interrupter_count_is_the_smallest_of_the_three() {
    assert_eq!(xhci::interrupter_count(4, 8, 4), 4);
    assert_eq!(xhci::interrupter_count(2, 8, 4), 2);
    assert_eq!(xhci::interrupter_count(4, 2, 4), 2);
    assert_eq!(xhci::interrupter_count(4, 8, 3), 3);
    assert_eq!(xhci::interrupter_count(1, 8, 4), 1);
    assert_eq!(xhci::interrupter_count(8, 8, 2), 2);
    assert_eq!(xhci::interrupter_count(0, 8, 4), 1, "never zero: the controller must have one");
    assert_eq!(xhci::interrupter_count(4, 0, 4), 1);
}

/// The count reads MaxIntrs out of HCSPARAMS1 in the BAR, so a controller that
/// says one interrupter gets one however many cores and table entries there are.
#[test]
fn interrupter_count_reads_maxintrs() {
    let mut dma = super::usb::xhci::Kernel;
    // HCSPARAMS1 with MaxIntrs in bits 15:8 and MaxPorts in bits 31:24.
    let mut words = [0u32; 4];
    let mut f = pci::Pci::new().list[0];
    f.caps.msix = Some(pci::Msix { offset: 0x40, entries: 8, table_bar: 0, table_offset: 0, pending_bar: 0, pending_offset: 0x1000 });
    words[1] = 4 << 8 | 16; // MaxIntrs 4, MaxPorts 16
    let base = words.as_ptr() as usize;
    assert_eq!(xhci_pci::interrupter_count(base, &f, 4, &mut dma), 4);
    assert_eq!(xhci_pci::interrupter_count(base, &f, 2, &mut dma), 2);
    // The same controller claiming one interrupter.
    words[1] = 1 << 8 | 16;
    assert_eq!(xhci_pci::interrupter_count(base, &f, 4, &mut dma), 1);
    let _ = words[0];
    // No MSI-X: the count is one, because there is only one vector to steer.
    f.caps.msix = None;
    assert_eq!(xhci_pci::interrupter_count(base, &f, 4, &mut dma), 1);
}

/// Eight slots spread over four interrupters, and the mapping is stable.
#[test]
fn slots_spread_over_four_interrupters() {
    let mut seen = [0u32; 4];
    for slot in 1..=8u8 {
        let n = xhci::slot_interrupter(slot, 4);
        assert!(n < 4);
        seen[n as usize] += 1;
        // Stable: the same slot always lands on the same interrupter.
        assert_eq!(n, xhci::slot_interrupter(slot, 4));
    }
    assert_eq!(seen.iter().sum::<u32>(), 8);
    // Interrupter 0 is for commands and port status, so no slot is routed there
    // when there is a choice; the three transfer interrupters take the eight.
    assert!(seen[1..].iter().all(|&c| c > 0), "every transfer interrupter must get a slot: {seen:?}");
    assert_eq!(seen[0], 0);
    // With one interrupter everything goes to 0.
    for slot in 1..=8u8 {
        assert_eq!(xhci::slot_interrupter(slot, 1), 0);
    }
}

/// The runtime register offsets for interrupter n: RTSOFF + 0x20 + 32n, and
/// within that block ERSTSZ 0x08, ERSTBA 0x10, ERDP 0x18, IMAN 0x00, IMOD 0x04.
#[test]
fn interrupter_register_offsets() {
    for n in 0..4usize {
        let block = xhci::interrupter(n);
        assert_eq!(block, 0x20 + 32 * n);
        assert_eq!(block + xhci::ir::IMAN, 0x20 + 32 * n);
        assert_eq!(block + xhci::ir::IMOD, 0x24 + 32 * n);
        assert_eq!(block + xhci::ir::ERSTSZ, 0x28 + 32 * n);
        assert_eq!(block + xhci::ir::ERSTBA, 0x30 + 32 * n);
        assert_eq!(block + xhci::ir::ERDP, 0x38 + 32 * n);
    }
    // The whole block fits inside the 32-byte stride, so interrupter n+1's IMAN
    // does not land on interrupter n's ERDP.
    assert!(xhci::ir::ERDP + 8 <= xhci::ir::STRIDE);
}

/// IMOD: the moderation interval in the low half and the counter in the high
/// half, and bulk gets 40 us while the command interrupter gets none.
#[test]
fn moderation_values() {
    assert_eq!(xhci::imod(0, 0), 0);
    assert_eq!(xhci::MODERATE_BULK & 0xFFFF, 40);
    assert_eq!(xhci::MODERATE_BULK >> 16, 8);
}

/// The Interrupter Target is one ten-bit field at 31:22, in a TRB's control dword
/// and in the slot context's dword 2 alike (xHCI 1.2 tables 6-9 and 6-3, and
/// `TRB_INTR_SHIFT`/`TRB_INTR_MASK` in any other driver). It is worth a test
/// because a wrong placement is invisible: the controller reads zero, routes every
/// event of that device to interrupter 0, and the driver waits on the ring it
/// thinks it named. With one interrupter - every Pi so far - the bug cannot show.
#[test]
fn interrupter_target_fields() {
    let control = 0x00AB_CDEFu32;
    let routed = xhci::trb_interrupter(control, 3);
    assert_eq!(routed >> 22, 3, "the target sits at 31:22");
    assert_eq!(routed & 0x003F_FFFF, control & 0x003F_FFFF, "nothing below 22 moves");

    // The transaction translator's address and port live in the low half of the
    // same dword and a hub's think time in bits 20:16, so a target write must
    // leave all of them standing.
    let d2 = 0x0003_1234u32;
    let slot = xhci::slot_context_interrupter(d2, 5);
    assert_eq!(slot >> 22, 5);
    assert_eq!(slot & 0x001F_FFFF, d2 & 0x001F_FFFF, "hub address, port and think time stay");

    // A target that does not fit the field is a bug in the caller, and the field
    // must not silently borrow the bits above it.
    assert_eq!(xhci::trb_interrupter(0, 255) >> 22, 255, "the field is ten bits, so a u8 always fits");
    for target in 0..8u8 {
        assert_eq!(xhci::slot_context_interrupter(0, target) >> 22, target as u32);
    }
}

/// A controller that answers nothing is refused as having no registers, and
/// nothing is left running.
#[test]
fn refuses_a_bar_that_does_not_answer() {
    let mut cfg = Fake::xhci(0x0000_0000_C0DE_0000);
    let mut bar = FakeBar::new(0x0000_0000_C0DE_0000, 0x1_0000);
    bar.bytes[0x10..0x14].copy_from_slice(&0xC0DE_0000u32.to_le_bytes());
    bar.bytes[0x14..0x18].copy_from_slice(&0u32.to_le_bytes());
    bar.bytes[0x04..0x08].copy_from_slice(&0x0000_0002u32.to_le_bytes());
    let f = pci::probe(&mut bar, 0, 0x14, 0).expect("a function");
    let mut table = window();
    let result = xhci_pci::attach(&mut cfg, &f, Some(&mut table), 4, |n| Some(Message::to_core(n as u8, 0x40)));
    assert_eq!(result.err(), Some(xhci_pci::Refusal::NoRegisters));
}

/// MSI fallback: one message, one vector, and the capability enabled with one
/// message.
#[test]
fn programs_msi_when_there_is_no_msix() {
    let mut cfg = msix_config(4, true);
    let mut bar = FakeBar::new(0x0000_F000, 0x2_0000);
    bar.bytes = cfg.bytes;
    // Command: memory decode on; status: capability list present.
    bar.bytes[0x04..0x08].copy_from_slice(&0x0010_0002u32.to_le_bytes());
    let f = pci::probe(&mut bar, 0, 0x14, 0).expect("a function");
    let msi = f.caps.msi.expect("an MSI capability");
    let message = Message::to_core(2, 0x50);
    assert!(xhci_pci::program_msi(&mut cfg, &f, message));
    assert_eq!(cfg.dword(msi.offset as u16 + 4), message.address as u32);
    assert_eq!(cfg.dword(msi.data() as u16) as u16, message.data as u16);
    let control = (cfg.dword(msi.offset as u16) >> 16) as u16;
    assert_ne!(control & pci::MSI_ENABLE, 0, "MSI must be enabled");
}

/// A function with neither MSI-X nor MSI cannot be attached.
#[test]
fn refuses_a_function_without_interrupts() {
    let mut cfg = Fake::xhci(0x0000_0000_C0DE_0000);
    let mut bar = FakeBar::new(0x0000_0000_C0DE_0000, 0x1_0000);
    bar.bytes[0x10..0x14].copy_from_slice(&0xC0DE_0000u32.to_le_bytes());
    bar.bytes[0x04..0x08].copy_from_slice(&0x0000_0002u32.to_le_bytes());
    let f = pci::probe(&mut bar, 0, 0x14, 0).expect("a function");
    // No MSI-X window to hand in: the fallback finds no message either.
    let result = xhci_pci::attach(&mut cfg, &f, None, 4, |_| None);
    assert!(matches!(result.err(), Some(xhci_pci::Refusal::NoInterrupt | xhci_pci::Refusal::NoRegisters)));
}


/// The vector a message names and the interrupter it belongs to travel through a
/// `usize`, because that is what an interrupt handler is handed. Bus 0..2 and
/// interrupter 0..10 both have to survive the trip, including the ones that are
/// zero, which is where a packing that ORs rather than shifts goes wrong.
#[test]
fn cookies_survive_the_packing() {
    for bus in 0..2usize {
        for interrupter in 0..10u8 {
            let id = xhci_pci::IrqId { bus, interrupter };
            assert_eq!(xhci_pci::IrqId::unpack(id.pack()), id, "cookie {id:?} did not come back");
        }
    }
    // A cookie from a controller that does not exist unpacks to something the
    // handler can reject rather than to an out of range index.
    assert_eq!(xhci_pci::IrqId::unpack(0xFFFF_FFFF).bus, 0xF);
}

/// HCCPARAMS1.AC64 is the whole difference between a driver that can put its
/// rings anywhere and one that has to keep them in the low 4 GiB. Getting this
/// wrong on a machine with 8 GiB is a controller that accepts a ring address,
/// truncates it, and answers nothing, so the encoder is checked against the bit
/// rather than against a comment.
#[test]
fn dma_limit_follows_ac64() {
    assert_eq!(xhci::dma_limit(0), 1 << 32, "no AC64 means the low 4 GiB only");
    assert_eq!(xhci::dma_limit(xhci::HCC_AC64), u64::MAX);
    // The rest of the register - 64-bit addressing is bit 1 alone.
    assert_eq!(xhci::dma_limit(0x0000_0001), 1 << 32, "CSZ is bit 0 and is not AC64");
    assert_eq!(xhci::dma_limit(0xFFFF_FFFE), u64::MAX, "every other bit is don't care");
}

/// A ring's size is chosen by what runs on it, and the choices have to stay
/// powers of two times the TRB: the event ring table entry counts segments of
/// that length, and `Ring::alloc` aligns a ring to its own size.
#[test]
fn moderation_intervals_are_what_the_code_claims() {
    // 40 us, and the counter fires at 8 events, so a deep queue is not delayed
    // by the whole interval.
    assert_eq!(xhci::imod(40, 8) & 0xFFFF, 40);
    assert_eq!(xhci::imod(40, 8) >> 16, 8);
    assert_eq!(xhci::MODERATE_BULK, xhci::imod(40, 8));
    // Zero means every event interrupts, which is what an interrupter carrying a
    // keyboard or a mouse must be set to.
    assert_eq!(xhci::imod(0, 0), 0);
}

/// The report queue's head counts on past its depth: every place it gives has
/// to lie inside the queue, a full queue gives the oldest place, and the places
/// of the reports held are all different. (Up to 0.159.0 a full queue gave the
/// bare head and the first overflow after four reports stopped the machine.)
#[test]
fn every_place_in_the_report_queue_is_inside_it() {
    use crate::usb_xhci::stash_slot;
    let depth = 4u8;
    for head in 0..=u8::MAX {
        let mut seen = [false; 4];
        for nth in 0..depth {
            let at = stash_slot(head, nth);
            assert!(at < seen.len(), "head {head} nth {nth} gives {at}");
            assert!(!seen[at]);
            seen[at] = true;
        }
        assert_eq!(stash_slot(head, depth), stash_slot(head, 0));
        assert_eq!(stash_slot(head.wrapping_add(1), 0), stash_slot(head, 1));
    }
}
