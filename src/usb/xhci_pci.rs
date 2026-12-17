// xHCI on a PCI function: find it, size and enable its BAR, program MSI-X with
// one entry per interrupter and one interrupter per core, and hand the BAR to
// `Xhci::open`.
//
// Sources: xHCI 1.2 sections 4.17 (interrupters, event rings, the Interrupter
// Target), 5.3 (capability registers: HCSPARAMS1.MaxIntrs), 5.5 (runtime
// registers, one 32-byte block per interrupter), 5.5.2 (IMAN, IMOD, ERSTSZ,
// ERSTBA, ERDP), 6.2.2 (slot context, Interrupter Target in dword 2 bits 23:16)
// and 6.4.1 (TRB flags, Interrupter Target in bits 23:22); PCI Express Base
// Specification 6.0 sections 6.1.1 (command register), 6.8.1.3 (64-bit memory
// BARs), 6.8.2.1 (Message Address/Data) and 6.8.2.3 (MSI-X table and the
// function mask).
//
// Everything here runs once, on the core that brings the bus up. The event
// rings afterwards belong to the cores their MSI-X entries name, and nothing on
// this path is per interrupt or per packet.

use crate::pci::{self, Config, Function, Message, Mmio};

#[cfg(target_os = "none")]
use alloc::string::String;

use super::xhci::{self, Bus, Dma, Kernel};
use super::Host;

/// Class code of an xHCI controller: class 0x0C, subclass 0x03, programming
/// interface 0x30 (PCI Code and ID Assignment Specification, base class 0x0C,
/// subclass 0x03). 0x80 is a controller with the xHCI legacy interface, which
/// the driver hands over in `legacy_handoff` before the reset.
pub const CLASS_XHCI: u8 = 0x0C;
pub const SUBCLASS_USB: u8 = 0x03;
pub const PROG_XHCI: u8 = 0x30;
pub const PROG_XHCI_LEGACY: u8 = 0x80;

/// Where the front end found its controller.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Found {
    pub bus: u8,
    pub dev: u8,
    pub func: u8,
    pub vendor: u16,
    pub device: u16,
    /// BAR0, which is the register window for every xHCI controller.
    pub bar: u64,
    pub bar_size: u64,
    /// Interrupters in use, and so MSI-X entries programmed.
    pub interrupters: u8,
}

impl Found {
    pub fn name(&self) -> &'static str {
        "xHCI"
    }
}

/// What the front end could not do, as one line for the boot log.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refusal {
    /// No function with the xHCI class in the table.
    NotFound,
    /// BAR0 is not a memory BAR firmware assigned.
    NoBar,
    /// Neither MSI-X nor MSI, so the controller cannot interrupt anyone.
    NoInterrupt,
    /// The BAR does not answer.
    NoRegisters,
    /// The window is smaller than the register space the controller itself
    /// describes, so some part of it - usually the runtime registers - is not
    /// reachable. Sized and mapped by the PCI step; reported here.
    WindowTooSmall,
}

impl Refusal {
    pub fn text(&self) -> &'static str {
        match self {
            Refusal::NotFound => "no xHCI function on PCI",
            Refusal::NoBar => "BAR0 is not an assigned memory window",
            Refusal::NoInterrupt => "no MSI-X and no MSI capability",
            Refusal::NoRegisters => "the BAR does not answer",
            Refusal::WindowTooSmall => "register space runs past the window",
        }
    }
}

/// A window over the MSI-X table, through `pci::Mmio` so the host tests can
/// hand in an array.
pub struct Table<'a, M: Mmio + ?Sized>(pub &'a mut M);

impl<M: Mmio + ?Sized> Mmio for Table<'_, M> {
    fn read32(&self, offset: usize) -> u32 {
        self.0.read32(offset)
    }
    fn write32(&mut self, offset: usize, value: u32) {
        self.0.write32(offset, value)
    }
}

/// Every xHCI function in the table. The order is the scan's, so it is stable.
pub fn functions(devices: &pci::Pci) -> impl Iterator<Item = &Function> {
    devices.iter().filter(|f| f.class == CLASS_XHCI && f.subclass == SUBCLASS_USB && matches!(f.prog, PROG_XHCI | PROG_XHCI_LEGACY))
}

/// Bring one function up: memory decode and bus mastering on, INTx off, BAR0
/// handed to the driver. Interrupts are programmed separately by
/// `program_msix`, because that needs a message per interrupter from the
/// interrupt layer.
///
/// `intr_limit` is how many interrupters the caller wants, in practice the
/// number of cores; the count actually used is
/// min(HCSPARAMS1.MaxIntrs, MSI-X table entries, intr_limit).
///
/// False from `enable` means the function has no assigned memory BAR0, and
/// nothing is written.
pub fn enable(cfg: &mut dyn Config, f: &Function) -> Result<(u64, u64), Refusal> {
    let Some(bar) = f.bars.first() else { return Err(Refusal::NoBar) };
    if !bar.memory() || !bar.assigned() {
        return Err(Refusal::NoBar);
    }
    // Memory decode for the BAR and bus mastering for the DMA the controller
    // does (PCI Express 6.0 section 6.1.1, command register bits 1 and 2).
    f.enable(cfg, true, false, true);
    // INTx off, so only MSI or MSI-X can raise an interrupt (section 6.1.1,
    // command register bit 10). Every message carries its own core, which is
    // the whole point of the exercise.
    f.disable_intx(cfg);
    Ok((bar.addr, bar.size))
}

/// Interrupters this function can have: min(MaxIntrs, MSI-X entries, cores).
/// Reads HCSPARAMS1 from the BAR, which must already decode memory.
pub fn interrupter_count(base: usize, f: &Function, cores: usize, dma: &mut dyn Dma) -> u8 {
    // HCSPARAMS1, xHCI 1.2 section 5.3.2: MaxIntrs in bits 15:8.
    let max_intrs = ((dma.read32(base + 0x04) & (0xFF << 8)) >> 8) as u8;
    let table = f.caps.msix.map_or(0, |m| m.entries as usize);
    xhci::interrupter_count(max_intrs, table, cores)
}

/// Program MSI-X: entry n carries the message `message_for(n)` returned, and
/// entry n belongs to interrupter n. The function mask is cleared last, so no
/// message can fire against a half-written table (PCI Express 6.0 section
/// 6.8.2.3: the mask bit of a vector control word, and the function mask in
/// the MSI-X Message Control register).
///
/// False when the function has no MSI-X, the table BAR was never assigned, or
/// the caller returned no message for some interrupter, with nothing written.
pub fn program_msix(
    cfg: &mut dyn Config,
    f: &Function,
    table: &mut dyn Mmio,
    interrupters: u8,
    message_for: impl Fn(usize) -> Option<Message>,
) -> bool {
    let Some(msix) = f.caps.msix else { return false };
    if interrupters == 0 || interrupters as u16 > msix.entries || f.msix_table().is_none() {
        return false;
    }
    // Up to MAX_INTERRUPTERS messages, all collected before anything is
    // written, so a caller that cannot name a core for one interrupter leaves
    // the table untouched.
    let mut messages = [Message { address: 0, data: 0 }; xhci::MAX_INTERRUPTERS];
    for (n, message) in messages.iter_mut().enumerate().take(interrupters as usize) {
        let Some(m) = message_for(n) else { return false };
        *message = m;
    }
    if !f.program_msix_entries(cfg, table, 0, &messages[..interrupters as usize]) {
        return false;
    }
    // Belt and braces: `program_msix_entries` already clears the function mask,
    // but the spec's order is table, then mask, then enable, so say so here as
    // well; a second read-modify-write of a register nothing else touches.
    f.set_msix_function_mask(cfg, false)
}

/// One vector for every interrupt, when there is no MSI-X: MSI with one
/// message aimed at the core that runs the controller. Returns false with
/// nothing written when the function has no MSI or cannot serve the message.
pub fn program_msi(cfg: &mut dyn Config, f: &Function, message: Message) -> bool {
    f.program_msi(cfg, message, 1)
}

/// The whole front end for one function: enable, count interrupters, program
/// MSI-X (or MSI), open the controller. `message_for` gives the message for an
/// interrupter; `cores` is how many interrupters are wanted.
///
/// The messages point at event rings that exist by then, and the rings are
/// drained by whichever core each message names. Nothing here is on a
/// per-interrupt path.
///
/// The controller is opened before the messages are programmed, because the
/// interrupter count comes from the controller's own HCSPARAMS1 and because the
/// event rings must exist before an interrupt can point at them.
pub fn attach(
    cfg: &mut dyn Config,
    f: &Function,
    table: Option<&mut dyn Mmio>,
    cores: usize,
    message_for: impl Fn(usize) -> Option<Message>,
) -> Result<(super::xhci::Xhci, Found), Refusal> {
    let (bar, bar_size) = enable(cfg, f)?;
    let base = bar as usize;
    // The identity map covers the BAR (the x86 kernel maps device memory
    // uncached), so the CPU address is the BAR address.
    let mut probe = Kernel;
    if crate::exception::probe_faults(base as u64, false) {
        return Err(Refusal::NoRegisters);
    }
    let wanted = interrupter_count(base, f, cores, &mut probe);
    let mut hc = super::xhci::Xhci::open(base, Bus::DIRECT, Kernel, wanted as usize).map_err(|reason| {
        // The controller answered reads at the BAR and still did not come up, so
        // "the BAR does not answer" would be a lie: say what the handshake
        // refused to do, because the fix differs completely between a part that
        // will not reset and one that will not start.
        crate::println!("usb: xHCI {:02x}:{:02x}.{:x} at {base:#x} did not come up: {reason}", f.bus, f.dev, f.func);
        Refusal::NoRegisters
    })?;
    let mut programmed = 0;
    if let Some(table) = table {
        programmed = hc.interrupters();
        if !program_msix(cfg, f, table, programmed, &message_for) {
            programmed = 0;
        }
    }
    if programmed == 0 {
        // No MSI-X, or its table is out of reach: one message, one interrupter.
        let Some(message) = message_for(0) else {
            hc.halt();
            return Err(Refusal::NoInterrupt);
        };
        if !program_msi(cfg, f, message) {
            hc.halt();
            return Err(Refusal::NoInterrupt);
        }
        programmed = 1;
    }
    hc.program_interrupters();
    let found = Found {
        bus: f.bus,
        dev: f.dev,
        func: f.func,
        vendor: f.vendor,
        device: f.device,
        bar,
        bar_size,
        interrupters: programmed,
    };
    Ok((hc, found))
}

/// The interrupter a slot's transfers land on, for a controller brought up by
/// `attach`: the same hash the driver routes the slot with, so a caller can
/// decide whether the device on that slot is HID and wants no moderation.
pub fn interrupter_for(slot: u8, interrupters: u8) -> u8 {
    xhci::slot_interrupter(slot, interrupters)
}

// ---------------------------------------------------------------------------
// The kernel side: what `usb::init_pci` calls.
//
// Above this line the front end is a function of its arguments, which is what
// lets tools/xhcipci-host test it against fake config space and a byte array.
// Below it is the part that needs a machine: the table `pci::init` scanned, the
// vectors `pci::claim` and `irq::x86` hand out, and one handler per interrupter
// that runs on the core its message names.
//
// Costs, named. One vector per interrupter, each on the core
// `irq::x86::pick_core` says has the least to do, so this driver's interrupts do
// not add to core 0's load. Per interrupt: a non-blocking try for the controller,
// a drain of one ring, three atomic adds and the local end of interrupt - no
// wait, no allocation, no lock held across anything that can block. When the
// controller is held elsewhere - a control transfer in flight on the core that
// runs the bus layer - the handler takes nothing and leaves; the pending bit
// stays set, so the events are not lost, and that core drains every interrupter
// it has before it returns.
// ---------------------------------------------------------------------------
#[cfg(target_os = "none")]
use crate::pci::Claim;

/// Counters the interrupt path feeds, per controller slot in `usb::BUSES`. Two
/// slots is what the bus layer can hold, so two of each.
#[cfg(target_os = "none")]
mod irq_counters {
    use alloc::vec::Vec;
    use core::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

    /// Interrupts taken on this controller's messages.
    pub static IRQ: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    /// Transfer and port events that came off the rings on those interrupts.
    pub static EVENT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    /// Interrupts that found the controller held on another core.
    pub static SKIP: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    /// Bit set of the cores that ran this controller's handler, which is the
    /// number that says whether the vectors really went where they were told.
    pub static CORES: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
    /// The same two numbers per interrupter, because one controller with four
    /// rings and four vectors on four cores is only proved by the ring that took
    /// the event: a total says the bus is talking, a line each says which vector
    /// answered and on which core, which is the thing that breaks first.
    pub static IRQ_BY: [[AtomicU64; super::xhci::MAX_INTERRUPTERS]; 2] =
        [const { [const { AtomicU64::new(0) }; super::xhci::MAX_INTERRUPTERS] }; 2];
    pub static CORES_BY: [[AtomicU32; super::xhci::MAX_INTERRUPTERS]; 2] =
        [const { [const { AtomicU32::new(0) }; super::xhci::MAX_INTERRUPTERS] }; 2];

    pub fn add(bus: usize, interrupter: u8, core: usize, events: u64) {
        let (Some(irq), Some(event)) = (IRQ.get(bus), EVENT.get(bus)) else {
            return;
        };
        irq.fetch_add(1, Relaxed);
        event.fetch_add(events.max(1), Relaxed);
        CORES[bus].fetch_or(1u32 << core.min(31), Relaxed);
        if let (Some(by), Some(cores)) = (IRQ_BY.get(bus), CORES_BY.get(bus))
            && let (Some(n), Some(mask)) = (by.get(usize::from(interrupter)), cores.get(usize::from(interrupter)))
        {
            n.fetch_add(1, Relaxed);
            mask.fetch_or(1u32 << core.min(31), Relaxed);
        }
    }

    /// Interrupts answered per interrupter and the mask of cores that answered
    /// it, for the boot and shell report.
    pub fn by_interrupter(bus: usize) -> Vec<(u8, u64, u32)> {
        let Some(by) = IRQ_BY.get(bus) else { return Vec::new() };
        let Some(cores) = CORES_BY.get(bus) else { return Vec::new() };
        (0..by.len()).map(|n| (n as u8, by[n].load(Relaxed), cores[n].load(Relaxed))).collect()
    }

    pub fn skip(bus: usize) {
        if let Some(s) = SKIP.get(bus) {
            s.fetch_add(1, Relaxed);
        }
    }

    pub fn read(bus: usize) -> (u64, u64, u64, u32) {
        match (IRQ.get(bus), EVENT.get(bus), SKIP.get(bus), CORES.get(bus)) {
            (Some(a), Some(b), Some(c), Some(d)) => (a.load(Relaxed), b.load(Relaxed), c.load(Relaxed), d.load(Relaxed)),
            _ => (0, 0, 0, 0),
        }
    }
}

/// What a message's cookie carries: which controller, and which of its
/// interrupters. A PCI function and a 10-bit interrupter index both fit with
/// room to spare, and the handler needs nothing else - everything else it does
/// goes through the bus layer, which owns the drivers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IrqId {
    pub bus: usize,
    pub interrupter: u8,
}

impl IrqId {
    /// The handler's argument is a `usize` that travels through a function
    /// pointer, so the id is packed rather than pointed at.
    pub const fn pack(self) -> usize {
        self.bus << 16 | self.interrupter as usize
    }

    pub const fn unpack(v: usize) -> IrqId {
        IrqId {
            bus: (v >> 16) & 0xF,
            interrupter: (v & 0xFF) as u8,
        }
    }
}

/// What one interrupt did.
#[cfg(target_os = "none")]
pub struct Served {
    /// The core that ran the handler, for the report and the core mask.
    pub core: usize,
    /// Events that came off the ring.
    pub events: u64,
    /// Whether an endpoint that polls (a keyboard, a mouse, a hub's status pipe)
    /// completed. The only reason to bother the core that runs the bus layer
    /// right now: bulk completions are taken the next time round anyway, and a
    /// storage transfer does not care about the few hundred microseconds that
    /// costs it. A keystroke does.
    pub input: bool,
}

/// The handler every vector programmed here points at. It runs on the core the
/// message names with that core's interrupts masked - `irq::x86`'s guarantee -
/// so it cannot be reentered and must not be slow. Four things: drain this
/// interrupter's ring, hand the consumer pointer and the pending bit back, count
/// it, and wake the core that runs the bus layer if what arrived polls.
///
/// It does not enumerate, submit a transfer or touch a device: reading a keyboard
/// report from here would need a control transfer, a control transfer waits for
/// an event, and the event it would wait for is this one. What it does is take
/// the events, which is the state the bus layer reads when it next runs.
#[cfg(target_os = "none")]
pub fn on_interrupt(cookie: usize) {
    let id = IrqId::unpack(cookie);
    // Before anything else, and whatever follows: the bit is why `usb::poll` may
    // skip a pass, and an interrupt that found the controller locked on another
    // core is exactly the case where the next pass must not be skipped.
    xhci::note_work(id.interrupter);
    // The ring is drained by core 0's next bus pass, not here: this handler
    // only wakes it. Draining on this core (the 17:24 design) contends for the
    // global BUSES lock with core 0's block ops and bus pass: with interrupts
    // actually reaching cores 1-3 (the 20:20 APIC-id fix), the keyboard login
    // lost every key (0 of 3 boots) and stick writes failed with EBUSY/EIO.
    // Waking core 0 instead: 3 of 3 logins. Cost: one wake IPI per interrupt
    // and the event drain on core 0's pass (microseconds per event); a later
    // design can move the drain back off core 0 with per-interrupter locks.
    irq_counters::add(id.bus, id.interrupter, crate::cpu::core_id(), 0);
    crate::irq::wake_main();
}

/// Interrupts, events drained by them, interrupts that found the controller
/// elsewhere, and the mask of cores that answered, for one controller.
#[cfg(target_os = "none")]
pub fn interrupts(bus: usize) -> (u64, u64, u64, u32) {
    irq_counters::read(bus)
}

/// The same count ring by ring, with the mask of the cores that answered each
/// one. A controller that took four vectors and answered all of them from one
/// core has not done what it was told, and only these lines say so.
#[cfg(target_os = "none")]
pub fn interrupts_by_ring(bus: usize) -> alloc::vec::Vec<(u8, u64, u32)> {
    irq_counters::by_interrupter(bus)
}


/// The MSI-X table as the controller has it, kept from bring-up for `usb`. See
/// the readback in `bring_up`, which says why it is kept rather than printed.
/// A vector this front end took: the core it names, and the message that carries
/// both the vector and that core.
#[cfg(target_os = "none")]
#[derive(Clone, Copy)]
struct Vector {
    core: usize,
    message: Message,
}

/// Take every xHCI function the PCI scan found and bring each one up in the bus
/// slot of the same number. Returns how many came up. A function that refused
/// prints one line saying why, because a board with a controller nobody attached
/// is the failure worth seeing at boot.
///
/// `pci::init` has run by then, so the table is complete and every assigned
/// memory BAR is already mapped uncached: this claims the functions it wants and
/// asks for their windows, and writes no command bit of its own.
#[cfg(target_os = "none")]
pub fn attach_all(found: &mut [Option<xhci::Xhci>]) -> usize {
    let cores = crate::smp::online().max(1);
    let mut attached = 0;
    for f in functions(pci::table()).filter(|f| !pci::is_claimed(f)) {
        if attached == found.len() {
            crate::println!("usb: more xHCI functions than the kernel carries controllers, the rest left alone");
            break;
        }
        let Some(claim) = pci::claim(f) else {
            crate::println!("usb: xHCI {:02x}:{:02x}.{:x} claimed by another driver", f.bus, f.dev, f.func);
            continue;
        };
        match bring_up(&claim, attached, cores) {
            Ok(hc) => {
                found[attached] = Some(hc);
                attached += 1;
            }
            Err(why) => crate::println!(
                "usb: xHCI {:02x}:{:02x}.{:x} {:04x}:{:04x} not used: {}",
                f.bus,
                f.dev,
                f.func,
                f.vendor,
                f.device,
                why.text()
            ),
        }
    }
    attached
}

/// Bring one claimed function up.
///
/// The order is deliberate: registers, then the interrupter count the controller
/// and the cores allow, then one vector per interrupter, then the controller
/// opened - which is what builds the event rings the vectors refer to - then
/// moderation, then the controller's interrupt output last. Nothing can raise a
/// message before there is an event ring to point at and somebody to take it.
#[cfg(target_os = "none")]
fn bring_up(claim: &Claim, bus: usize, cores: usize) -> Result<xhci::Xhci, Refusal> {
    // The interface registers are in the first assigned memory BAR, which is the
    // only one an xHCI function has (xHCI 1.2 section 5.5). None from `bar` says
    // firmware left it at zero or the mapping failed; the PCI step owns that
    // diagnosis and prints it, so this one says what it did about it.
    // A `None` here says firmware left every slot at zero, or the mapping failed;
    // `pci::init` prints which. It is not probed, because the step that owns the
    // bus already mapped the window and a probe of an unmapped address is a fault
    // with nothing to learn from it.
    let (base, span) = (0..6).find_map(|slot| claim.bar(slot)).ok_or(Refusal::NoRegisters)?;
    let base = base as usize;
    let f = claim.function;
    let mut probe = Kernel;
    // Where the controller says its own registers are, before anything is written
    // to them: the xHCI capability header is read-only and at offset zero, and the
    // runtime block and the doorbell array live wherever this particular part
    // says they do. Printing them costs three reads and is the only way a driver
    // can tell "no controller here" from "controller here, window too short" -
    // and the second one is a bug in somebody else's mapping, which is exactly
    // what a driver must not fail silently on.
    let cap0 = probe.read32(base);
    let caplength = (cap0 & 0xFF) as usize;
    let rtoff = (probe.read32(base + 0x18) & !0x1F) as usize;
    let dboff = (probe.read32(base + 0x14) & !0x03) as usize;
    let wanted = interrupter_count(base, f, cores, &mut probe).clamp(1, xhci::MAX_INTERRUPTERS as u8);
    // The last runtime register block this controller will be made to use, against
    // the window that has to hold it (xHCI 1.2 section 5.5: one 32-byte set per
    // interrupter, starting at RTSOFF + 0x20). Checked before the first write,
    // because writing past the end of a mapped window is a page fault on the core
    // that brings the bus up, which is the worst place in the kernel to be.
    let need = rtoff.max(dboff + 4 * xhci::MAX_INTERRUPTERS) + 0x20 + 32 * wanted as usize;
    if caplength == 0 || !(0x20..=0x80).contains(&caplength) || need > span as usize {
        crate::println!(
            "usb: xHCI {:02x}:{:02x}.{:x} window {:#x} is {} bytes, register space needs {} (capability {caplength}, runtime {rtoff:#x}, doorbells {dboff:#x})",
            f.bus,
            f.dev,
            f.func,
            base,
            span,
            need
        );
        return Err(Refusal::WindowTooSmall);
    }
    // Vectors first, and open with however many were actually taken: a vector is
    // a slot in a core's IDT and can fail for reasons this driver cannot see, and
    // an interrupter with no message behind it is a ring nothing would ever
    // report. The destination is the PCI step's choice (`_any`), which weighs
    // core 0 at two vectors against every other core and so sends a controller's
    // four messages to the run cores - the core that runs the shell is the one
    // core this driver must not add to.
    let mut vectors = [None; xhci::MAX_INTERRUPTERS];
    let mut taken = 0usize;
    for (n, slot) in vectors.iter_mut().enumerate().take(wanted as usize) {
        let handler = crate::irq::Handler::Entry(on_interrupt, IrqId { bus, interrupter: n as u8 }.pack());
        let vector = match claim.msix_entries() {
            0 => pci::enable_msi_any(f, handler),
            entries if n < entries => pci::enable_msix_any(f, n, handler),
            _ => None,
        };
        match vector {
            Some(v) => {
                *slot = Some(Vector { core: v.0, message: v.1 });
                taken = n + 1;
            }
            None => break,
        }
    }
    if taken == 0 {
        return Err(Refusal::NoInterrupt);
    }
    let mut hc = match xhci::Xhci::open(base, Bus::DIRECT, Kernel, taken) {
        Ok(hc) => hc,
        Err(reason) => {
            // The controller answered reads at the BAR and the vectors are
            // taken, so "no registers" would blame the window while the truth
            // is a handshake the part refused. Name it, and give the vectors
            // back on the way out.
            crate::println!("usb: xHCI {:02x}:{:02x}.{:x} at {base:#x} did not come up: {reason}", f.bus, f.dev, f.func);
            free_vectors(&vectors);
            return Err(Refusal::NoRegisters);
        }
    };
    // However many rings the controller has, only the ones with a message are
    // routed to, and the rest stay idle rather than silently never interrupting.
    hc.limit_interrupters(taken as u8);
    // Interrupter 0 answers a person and is never held; the rest carry bulk
    // transfers and are held, which is the whole point of having more than one.
    hc.program_interrupters();
    // Read the table back through the same window the PCI step wrote it through.
    // Nothing else in the kernel can tell "the message was never written" from
    // "the message was written and nothing delivered it", and the two belong to
    // different steps: the entry contents are the PCI step's, the counter the
    // handler moves is this driver's. The readback is still done - a controller
    // that took a driver and answers nothing is answered by these four numbers -
    // but it is kept for `usb` instead of printed: four lines of it is 456
    // characters, 40 ms of the boot before `ready` on the box, and five lines of
    // what is really one fact about the machine. The summary line says that fact,
    // and the readback is a command away.
    // A `?` on the window instead of a second `if let`, because the window's address
    // comes out of the capability the outer arm binds: there is no shape in which
    // both are named and the reading stays one step.
    let table = f.caps.msix.and_then(|msix| {
        let window = claim.window(msix.table_bar as usize)?;
        let control = pci::with_config(|cfg| cfg.read16(f.bus, f.dev, f.func, msix.offset as u16 + 2));
        let mut table = alloc::format!("  message control {control:#06x}, command {:04x}\n", claim.command());
        for n in 0..taken {
            let at = msix.entry(n);
            table += &alloc::format!(
                "  entry {n}: address {:x}{:08x} data {:#010x} vector control {:#06x}\n",
                window.read32(at + 4),
                window.read32(at),
                window.read32(at + 8),
                window.read32(at + 12)
            );
        }
        Some(table)
    });
    if let Some(table) = table {
        hc.set_vector_table(table);
    }
    hc.program_interrupters();
    crate::println!(
        "usb: xHCI {:02x}:{:02x}.{:x} {:04x}:{:04x} at {base:#x}, {taken} interrupter(s), {}, cores {}, {} port(s){}",
        f.bus,
        f.dev,
        f.func,
        f.vendor,
        f.device,
        claim.interrupt(),
        core_list(&vectors, taken),
        hc.root_ports(),
        if xhci::dma_narrow() { ", 32-bit addresses only" } else { "" }
    );
    hc.enable_interrupts();
    Ok(hc)
}

/// Give back vectors the function never got round to using, so the IDT slots go
/// back to the cores that offered them.
#[cfg(target_os = "none")]
fn free_vectors(vectors: &[Option<Vector>]) {
    for v in vectors.iter().flatten() {
        crate::irq::free_msi(v.core, v.message);
    }
}

/// The cores the vectors name, for the boot line: the answer to "will this
/// driver's interrupt work land on the core that runs the shell", printed where
/// somebody can see it.
#[cfg(target_os = "none")]
fn core_list(vectors: &[Option<Vector>], taken: usize) -> String {
    let mut out = String::new();
    for v in vectors.iter().flatten().take(taken) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&alloc::format!("{}", v.core));
    }
    if out.is_empty() {
        out.push('-');
    }
    out
}
