//! The Wyse's one PCI segment: the ECAM window the MCFG names, the table the
//! scan fills, BAR windows, claims and interrupts.
//!
//! `src/pci.rs` is the machine-independent half - config access, enumeration,
//! BAR sizing, capabilities, the MSI message format - and names nothing
//! outside itself, so the host tests include it directly. This file is the
//! board half: it keeps the one `Ecam`, holds the table, hands out claims,
//! allocates vectors through `crate::irq::x86` and answers for the page table.
//! `src/pci.rs` re-exports all of it under `feature = "wyse"`, so a driver only
//! ever writes `pci::find` and `pci::claim`.
//!
//! Why the split is where it is: the enumeration rules, the class codes and the
//! message format are the same on any x86_64 board with an MCFG. The page table,
//! the interrupt controller and the boot log are not.
//!
//! Cost. `init` runs once, on core 0, after the cores are online. The walk reads
//! one dword per absent device on the buses firmware says are there, then sizes
//! each BAR it finds and walks each capability list, so the bill is a few tens of
//! thousands of config reads at worst - a few hundred microseconds under QEMU's
//! TCG, and the boot line carries the time it took. Everything after that is per
//! driver at bring-up: one claim, one vector, a handful of config writes. Nothing
//! here runs on an interrupt, a packet or a frame.
//!
//! Sources: PCI Express 6.0 §6.1 (command register), §6.8.2 (MSI and MSI-X),
//! §7.2 (type 0 and type 1 headers); PCI-to-PCI Bridge Architecture 1.0 (the
//! apertures); ACPI 6.5 §5.2.17 (MCFG) and §5.2.7.2 (IAPC_BOOT_ARCH); Intel SDM
//! Vol 3A §11.4.5 (Message Signalled Interrupts); Intel VT-d 4.1 §8.9 (the
//! remapping hardware state register, read for the log line only).

use core::cell::{Cell, UnsafeCell};
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::pci::{self, Claim, Config, Ecam, Function, Message, Pci, PAGE_SIZE};
use crate::println;
use crate::sync::SpinLock;

/// How many legacy interrupt-source overrides the route lookup remembers. The
/// MADT has two or three on this class of machine; a line it cannot name falls
/// back to active-high edge, which is what an unpinned legacy line is anyway.
const MAX_OVERRIDES: usize = 8;

/// Where the one segment's config space lives. The window is taken on every
/// access sequence, so `None` is the state before `init` and the state a
/// board with no MCFG never leaves.
static ECAM: SpinLock<Option<Bus>> = SpinLock::new(None);

/// The scan's result. Written once by `init`, read from every core after the
/// `READY` flag is set, and never written again, which is why the reads below
/// take no lock: a lock on the read path of every driver would cost more than
/// the safety it buys, and the table is a few KiB of plain data that cannot
/// change under a reader any more.
struct Shared(UnsafeCell<Pci>);
// Safety: the only writer is `init`, on core 0, and it publishes its work with
// the `READY` flag below; from then on the cell is read-only, so no two cores
/// are ever in it at once and no reader can see a value change beneath it.
unsafe impl Sync for Shared {}
static TABLE: Shared = Shared(UnsafeCell::new(Pci::new()));
static READY: AtomicBool = AtomicBool::new(false);

/// What each table entry is: 0 free, 1 claimed. Indexed by table index, so one
/// function can never be a handle two drivers hold.
static CLAIMS: [AtomicU32; pci::CAP] = [const { AtomicU32::new(0) }; pci::CAP];

/// Memory BAR windows not live in the page table, one bit per table entry.
static UNMAPPED: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];

/// Assigned memory BAR windows that are live, and the same count when `init`
/// finished, for the summary line.
static MAPPED: AtomicUsize = AtomicUsize::new(0);

/// The ECAM window `init` picked, so `mcfg_base` and `bus_info` can answer after
/// the fact: the base in one word, and the segment and bus range packed below.
/// Written once, by `init`, before the table is published.
static MCFG_BASE: AtomicU64 = AtomicU64::new(0);
static BUS_INFO: AtomicUsize = AtomicUsize::new(0);

/// FADT IAPC_BOOT_ARCH bit 3: the platform says MSI is not supported. Set from
/// the table at `init`; nothing guesses at it afterwards.
static MSI_OK: AtomicBool = AtomicBool::new(true);

/// The VT-d state for the log: 0 no table, 1 table without an active
/// remapping unit, 2 remapping active, which means a plain local APIC message
/// is not delivered.
static REMAP: AtomicU32 = AtomicU32::new(0);

/// MADT interrupt source overrides: the legacy IRQ, the GSI it reaches, and
/// the polarity and trigger flags.
static OVERRIDES: SpinLock<Overrides> = SpinLock::new(Overrides::new());

struct Overrides {
    irq: [u8; MAX_OVERRIDES],
    gsi: [u32; MAX_OVERRIDES],
    flags: [u16; MAX_OVERRIDES],
    n: usize,
}

impl Overrides {
    const fn new() -> Overrides {
        Overrides { irq: [0; MAX_OVERRIDES], gsi: [0; MAX_OVERRIDES], flags: [0; MAX_OVERRIDES], n: 0 }
    }
}

impl Claim {
    /// A memory BAR as the driver wants it: the CPU address - the physical
    /// address, the map is the identity one - and the size. `None` when the slot
    /// holds nothing, is an I/O port range, was never assigned an address, or
    /// the window faulted and could not be mapped.
    pub fn bar(&self, slot: usize) -> Option<(u64, u64)> {
        let bar = self.function.bars.get(slot)?;
        if !bar.memory() || !bar.assigned() || unmapped(self.index) {
            return None;
        }
        Some((bar.addr, bar.size))
    }

    /// A memory BAR as a dword window: a `pci::Mmio` over the whole BAR, for the
    /// controllers whose registers are 32-bit wide - which is every Stage 2
    /// device here. Byte and word access goes through `crate::mmio::Mmio` over
    /// [`Claim::bar`].
    pub fn window(&self, slot: usize) -> Option<pci::Reg> {
        self.bar(slot).map(|(at, _)| pci::Reg(at as usize))
    }

    /// The command register as it stands. A snapshot: change the register
    /// through [`Claim::bus_master`] or [`pci::with_config`], never from this.
    pub fn command(&self) -> u16 {
        with_config(|cfg| self.function.command(cfg))
    }

    /// Bus mastering on or off, one bracket. A driver parks its device over a
    /// reset or a power transition with this.
    pub fn bus_master(&self, on: bool) {
        with_config(|cfg| {
            if on {
                self.function.enable(cfg, false, false, true);
            } else {
                let command = self.function.command(cfg) & !pci::COMMAND_BUS_MASTER;
                self.function.set_command(cfg, command);
            }
        });
    }

    /// Stop the device driving the bus and mask what it can interrupt with:
    /// the function-wide MSI-X mask or the MSI enable bit, then decoders and
    /// mastering off. The vectors stay allocated - the caller owns them and
    /// gives them back with [`pci::disable_msi`].
    pub fn shutdown(&self) {
        with_config(|cfg| {
            if self.function.caps.msix.is_some() {
                self.function.set_msix_function_mask(cfg, true);
            } else if self.function.caps.msi.is_some() {
                self.function.set_msi_enable(cfg, false);
            }
            self.function.disable(cfg);
        });
    }

    /// MSI-X entries the function has, 0 without the capability.
    pub fn msix_entries(&self) -> usize {
        msix_entries(self.function)
    }

    /// [`pci::enable_msi`] for this function.
    pub fn enable_msi(&self, core: usize, handler: crate::irq::Handler) -> Option<Message> {
        enable_msi(self.function, core, handler)
    }

    /// [`pci::enable_msi_any`] for this function.
    pub fn enable_msi_any(&self, handler: crate::irq::Handler) -> Option<(usize, Message)> {
        enable_msi_any(self.function, handler)
    }

    /// [`pci::enable_msix`] for this function.
    pub fn enable_msix(
        &self,
        entry: usize,
        core: usize,
        handler: crate::irq::Handler,
    ) -> Option<Message> {
        enable_msix(self.function, entry, core, handler)
    }
}

/// Bring PCI up: the MCFG window, the scan, BAR assignment from the bridge
/// windows, the BAR windows themselves, and the log. Returns the number of
/// functions found; zero says there is no PCI on this boot and every driver
/// will print its own refusal.
///
/// Called once, from `devices::init`, with the cores online. A second call
/// changes nothing and returns the count from the first.
pub fn init(acpi: &crate::acpi::Acpi) -> usize {
    let start = crate::timer::now();
    if READY.load(Ordering::Relaxed) {
        return table().len();
    }
    if let Some(f) = acpi.fadt {
        MSI_OK.store(!f.msi_unsupported, Ordering::Relaxed);
    }
    note_overrides(acpi);
    note_remapping(acpi);

    let Some(segment) = segment(acpi) else {
        println!("pci: no MCFG from ACPI, no PCI config space");
        READY.store(true, Ordering::Relaxed);
        return 0;
    };
    let ecam = Ecam::new(segment.base as usize, segment.start_bus, segment.end_bus);
    // Filled in the cell it will be read from, not on the stack. The stack
    // version cost 12 KiB of core 0's boot stack, and a callee that ran past the
    // bottom of it rewrote the table where it lay: the log printed empty records,
    // the summary counted nothing, and `Pci::iter` sliced past the end and
    // panicked - three faces of one fault, each depending on how much of the
    // frame the deeper call had eaten. The cell is private, and `table()` hands
    // out nothing until `READY` is set at the end of this function, so the scan
    // is the only writer and no reader can be in it.
    // Safety: single writer, publication by the release store below.
    let slot = TABLE.0.get();
    unsafe { core::ptr::write(slot, Pci::new()) };
    let table = unsafe { &mut *slot };
    let mut reader = Bus::new(ecam);
    table.scan(&mut reader, segment.start_bus, segment.end_bus);

    // The BARs firmware left at zero, filled from the windows the bridges
    // report. Every window the scan already placed is under the top of what is
    // left, so an address chosen here cannot land on one in use.
    let mut pool = pci::Pool::new();
    for s in acpi.mcfg[..acpi.n_mcfg].iter().filter(|s| s.base != 0) {
        // Config space is never a BAR target: reserve the whole MCFG window.
        let span = (u64::from(s.end_bus) - u64::from(s.start_bus) + 1) << 20;
        pool.reserve(s.base, s.base + span);
    }
    let windows_open = table.fill_pool(&reader, &mut pool);
    // A second handle for the writes, so the one published below still carries
    // no probe state and the first page a driver touches gets asked about.
    let mut writer = Bus::new(ecam);
    let assigned = table.assign(&mut writer, &mut pool);
    let mapped = map_windows(table);

    *ECAM.lock() = Some(reader);

    // Publish before the log, not after. The summary line is rebuilt from the
    // published table every time something asks for it - that is what lets the
    // shell print it again after bring-up - and printing it before the publish
    // read an empty table: it reported a bus with nothing on it while the scan
    // underneath had found seven functions.
    let found = table.len();
    // The mutable borrow ends here, by name: from the release onward the only
    // reference anyone holds is the shared one `table()` hands out.
    #[allow(dropping_references)] // deliberate last use: ends the &mut borrow here; `let _ =` would extend it to end of scope
    drop(table);
    READY.store(true, Ordering::Release);

    pci::table().log_lines(&mut |l| println!("{l}"));
    log_summary(&mut |l| println!("{l}"));
    if assigned.total() != 0 {
        println!(
            "pci: {} memory BARs assigned from bridge windows, {} left at zero for want of room, {} refused the address",
            assigned.assigned, assigned.no_room, assigned.refused
        );
    }
    println!(
        "pci: {} functions, {} memory windows uncached, {} bridge windows open, {} us",
        found,
        mapped.0,
        windows_open,
        crate::timer::ticks_to_us(crate::timer::now().saturating_sub(start))
    );
    if mapped.1 != 0 {
        println!("pci: {} memory windows are not mapped, see the lines above", mapped.1);
    }
    MAPPED.store(mapped.0, Ordering::Relaxed);

    found
}

/// The MCFG entry for segment 0, or the first one there is. A board with
/// several segments gets one of them, which is the whole of what the plan asks
/// for at this step; `Ecam::covers` bounds every access to its own bus range.
fn segment(acpi: &crate::acpi::Acpi) -> Option<crate::acpi::Segment> {
    // The choice itself is `pci::Mcfg::boot`, which the host checks cover; all
    // that is left here is the conversion between that and the ACPI shape, and
    // remembering what was picked for `mcfg_base` and `bus_info`.
    let mut listed = [pci::Mcfg::default(); crate::acpi::MAX_SEGMENTS];
    let n = acpi.n_mcfg.min(crate::acpi::MAX_SEGMENTS);
    for (out, s) in listed[..n].iter_mut().zip(acpi.mcfg[..n].iter()) {
        *out = pci::Mcfg { base: s.base, segment: s.segment, start_bus: s.start_bus, end_bus: s.end_bus };
    }
    let pick = pci::Mcfg::boot(&listed[..n])?;
    MCFG_BASE.store(pick.base, Ordering::Relaxed);
    BUS_INFO.store(
        usize::from(pick.segment) << 16 | usize::from(pick.start_bus) << 8 | usize::from(pick.end_bus),
        Ordering::Relaxed,
    );
    acpi.mcfg[..n].iter().find(|s| {
        s.base == pick.base && s.segment == pick.segment && s.start_bus == pick.start_bus && s.end_bus == pick.end_bus
    }).copied()
}

/// The MADT overrides, kept for the polarity and trigger a legacy route must
/// honour. Bus 0 only: that is the ISA bus, the only one with legacy lines.
fn note_overrides(acpi: &crate::acpi::Acpi) {
    let mut kept = OVERRIDES.lock();
    for o in acpi.madt.overrides[..acpi.madt.n_override].iter() {
        if o.bus != 0 || kept.n == MAX_OVERRIDES {
            continue;
        }
        let at = kept.n;
        kept.irq[at] = o.irq;
        kept.gsi[at] = o.gsi;
        kept.flags[at] = o.flags;
        kept.n += 1;
    }
}

/// Whether the firmware's VT-d unit is on, from the decoded ACPI struct. The
/// read of the hardware's status bit happens in the parse pass, before the
/// kernel's own page tables exist: a firmware table address is not readable
/// afterwards - the identity map is built from the memory map, and at least one
/// board leaves the page the DMAR table sits on out of it - so this file must
/// never go looking for a table itself.
fn note_remapping(acpi: &crate::acpi::Acpi) {
    if let Some(d) = acpi.dmar {
        REMAP.store(if d.enabled { 2 } else { 1 }, Ordering::Relaxed);
    }
}

/// VT-d interrupt remapping active, which means the plain messages
/// [`enable_msi`] builds are not delivered. The plan is that firmware leaves it
/// off; a board that does not says so on one line at boot.
pub fn remapping() -> bool {
    REMAP.load(Ordering::Relaxed) == 2
}

/// Whether the firmware has a DMAR table at all.
pub fn has_dmar() -> bool {
    REMAP.load(Ordering::Relaxed) != 0
}

/// Whether the platform allows MSI at all: FADT IAPC_BOOT_ARCH bit 3 says no,
/// and interrupt remapping that is on and undecoded says no too.
pub fn msi_supported() -> bool {
    MSI_OK.load(Ordering::Relaxed) && !remapping()
}

/// The table `init` filled: empty before it ran, and read-only after.
///
/// A caller that arrives before `init` published - a driver on another core, a
/// shell command, a check on the way to the banner - is handed `Pci::new()`, not
/// the cell. The cell is filled in place, so half of it is a real answer about
/// some function and the rest is the empty record, and a table index read out of
/// that is what took the boot down once already. `count` is the last thing that
/// makes sense to read, so the gate is here rather than in the caller.
pub fn table() -> &'static Pci {
    static EMPTY: Pci = Pci::new();
    if READY.load(Ordering::Acquire) {
        // Safety: `init` is the only writer and it is done; the release store of
        // `READY` puts everything it wrote before this read.
        unsafe { &*TABLE.0.get() }
    } else {
        &EMPTY
    }
}

/// The ECAM window `init` chose, 0 when the board has no MCFG or it was not
/// mapped. A driver never needs this; the boot log and a crash investigation
/// do, because it says where the config space the whole table came from was.
pub fn mcfg_base() -> u64 {
    MCFG_BASE.load(Ordering::Relaxed)
}

/// Where the interrupts of this board come from, as one line of context for a
/// driver's own log. The information is read once at `init` and cached; a driver
/// spends no config accesses on it.
#[derive(Clone, Copy, Debug, Default)]
pub struct BusInfo {
    /// ECAM window base, 0 when there is none.
    pub ecam: u64,
    /// Segment number the window belongs to.
    pub segment: u16,
    /// Bus range the window answers for.
    pub bus_start: u8,
    pub bus_end: u8,
    /// Device 0 function 0 of bus 0, which is the host bridge, class 0x06.00.
    pub host_bridge: (u16, u16),
    /// The device on bus 0 that routes the legacy pins, normally a LPC or ISA
    /// bridge at device 31 function 0: the PIRQ router, class 0x06.01. `None`
    /// when the board names none, which on a recent machine it usually does not.
    pub pirq_router: Option<(u8, u8, u16, u16)>,
    /// VT-d interrupt remapping is on, so a plain local APIC message is dropped
    /// and the drivers fall back to the legacy line.
    pub remapping: bool,
    /// The FADT said MSI is not usable on this board.
    pub msi_blocked: bool,
}

impl BusInfo {
    /// The line the boot log prints, and a driver's own error message can use.
    pub fn write(&self, out: &mut dyn core::fmt::Write) -> core::fmt::Result {
        write!(
            out,
            "pci: bus {}-{} of segment {}, host bridge {:04x}:{:04x}, {}{}",
            self.bus_start,
            self.bus_end,
            self.segment,
            self.host_bridge.0,
            self.host_bridge.1,
            if self.remapping { "VT-d remapping on" } else { "no interrupt remapping" },
            if self.msi_blocked { ", MSI not usable" } else { "" },
        )?;
        if let Some((dev, func, vendor, device)) = self.pirq_router {
            write!(out, ", PIRQ router at 0:{}{:x} ({:04x}:{:04x})", dev, func, vendor, device)?;
        }
        Ok(())
    }
}

/// The interrupt routing context, from what `init` already read. `None` before
/// `init` ran, which on the Wyse is `devices::init`, and no driver can be
/// running before that.
pub fn bus_info() -> Option<BusInfo> {
    let base = MCFG_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return None;
    }
    let words = BUS_INFO.load(Ordering::Relaxed);
    let host = table().iter().find(|f| f.class == 0x06 && f.subclass == 0x00);
    // Class 0x06.01, the ISA or LPC bridge, is what carries the PIRQ routing
    // registers on Intel chipsets. Slot and function come from the table, so a
    // board that put the router somewhere else still names it correctly.
    let router = table()
        .iter()
        .find(|f| f.bus == 0 && f.class == 0x06 && f.subclass == 0x01)
        .map(|f| (f.dev, f.func, f.vendor, f.device));
    Some(BusInfo {
        ecam: base,
        segment: (words >> 16) as u16,
        bus_start: (words & 0xFF) as u8,
        bus_end: (words >> 8) as u8,
        host_bridge: host.map(|f| (f.vendor, f.device)).unwrap_or((0, 0)),
        pirq_router: router,
        remapping: remapping(),
        msi_blocked: !msi_supported(),
    })
}

/// How many functions the scan found.
pub fn count() -> usize {
    table().len()
}

/// Every function with this class code, in the scan's order.
pub fn find(class: u8, subclass: u8, prog: u8) -> impl Iterator<Item = &'static Function> {
    table().iter().filter(move |f| f.class == class && f.subclass == subclass && f.prog == prog)
}

/// Every function of this base class: `find_class(0x0C)` and a filter on
/// `subclass` is how a driver takes the USB hosts of every programming
/// interface, xHCI with or without legacy support among them.
pub fn find_class(class: u8) -> impl Iterator<Item = &'static Function> {
    table().iter().filter(move |f| f.class == class)
}

/// Every function with this vendor and device id.
pub fn find_id(vendor: u16, device: u16) -> impl Iterator<Item = &'static Function> {
    table().iter().filter(move |f| f.vendor == vendor && f.device == device)
}

/// Every function a caller names.
pub fn find_where(mut pred: impl FnMut(&Function) -> bool) -> impl Iterator<Item = &'static Function> {
    table().iter().filter(move |f| pred(f))
}

/// Run `f` with the segment's config space. The window is one lock, because a
/// read-modify-write of one function's registers must not interleave with
/// another core's of a different function of the same device, and an ECAM
/// access needs nothing else. Cost: one uncontended ticket lock, with
/// interrupts saved around it - some tens of cycles on a bring-up path.
///
/// Do not call this from an interrupt handler and do not hold it across
/// anything that waits: it is reentrant on one core for the `Claim` calls
/// below, which take it themselves.
pub fn with_config<T>(f: impl FnOnce(&mut dyn Config) -> T) -> T {
    match ECAM.lock().as_mut() {
        Some(ecam) => f(ecam),
        // No window: everything is absent, which is what a caller with no PCI
        // deserves and never a panic. `init` prints the reason once.
        None => f(&mut Absent),
    }
}

/// The segment's config space as the kernel reaches it: the MCFG window, with
/// every page probed before it is touched.
///
/// Why the probe is here and not in `pci::Ecam`: the ECAM arithmetic is the same
/// everywhere and the host tests use it, and it is this board's page table that
/// may not answer a window firmware named. The probe is one guarded load, and it
/// is done once per 4 KiB page rather than once per access - a page is one
/// function's registers, so a device proven present costs nothing extra to read
/// the rest of. A window the map does not cover reads absent, which is the answer
/// that lets the scan move on instead of stopping the boot.
pub struct Bus {
    ecam: Ecam,
    /// The page the last probe answered for, `usize::MAX` before the first. A
    /// `Cell` because `Config::read32` takes `&self`; the struct only ever lives
    /// inside `ECAM`, which is a lock, so this is single-threaded state.
    probed: Cell<usize>,
    /// The page faulted, so nothing on it is worth asking about again.
    dead: Cell<bool>,
}

impl Bus {
    pub fn new(ecam: Ecam) -> Bus {
        Bus { ecam, probed: Cell::new(usize::MAX), dead: Cell::new(false) }
    }

    /// The address a register lives at, or `None` past the window's own range.
    fn page_of(&self, bus: u8, dev: u8, func: u8, off: u16) -> Option<usize> {
        if !self.ecam.covers(bus) {
            return None;
        }
        Some(self.ecam.address(bus, dev, func, off) & !0xFFF)
    }

    /// Has this page answered a probe? Asks once per page and remembers.
    fn live(&self, page: usize) -> bool {
        if self.probed.get() != page {
            self.probed.set(page);
            self.dead.set(crate::exception::probe_faults(page as u64, false));
        }
        !self.dead.get()
    }
}

impl Config for Bus {
    fn read32(&self, bus: u8, dev: u8, func: u8, off: u16) -> u32 {
        match self.page_of(bus, dev, func, off).filter(|page| self.live(*page)) {
            None => 0xFFFF_FFFF,
            Some(_) => self.ecam.read32(bus, dev, func, off),
        }
    }

    fn write32(&mut self, bus: u8, dev: u8, func: u8, off: u16, value: u32) {
        // A page that never answered is not written either: the write would be
        // lost, and the read-back the caller checks says so anyway.
        if self.page_of(bus, dev, func, off).is_some_and(|page| self.live(page)) {
            self.ecam.write32(bus, dev, func, off, value);
        }
    }
}

/// Config space for a board with no MCFG: nothing answers, and every write is
/// dropped. The scan finds no functions, so no driver reaches further than a
/// refusal of its own.
struct Absent;

impl Config for Absent {
    fn read32(&self, _bus: u8, _dev: u8, _func: u8, _off: u16) -> u32 {
        0xFFFF_FFFF
    }

    fn write32(&mut self, _bus: u8, _dev: u8, _func: u8, _off: u16, _value: u32) {}
}

/// Take a function: memory decode and bus mastering on, INTx silenced where the
/// function can send a message instead, and the entry marked so no second
/// driver can have it.
///
/// `None` when it is already claimed, when the table does not hold it, when it
/// has no assigned memory BAR or when that BAR is not mapped - a function with
/// nothing to read is not worth claiming, and the caller has a reason to print.
pub fn claim(f: &Function) -> Option<Claim> {
    let index = table().index_of(f)?;
    let bar = f.bars.iter().find(|b| b.memory() && b.assigned())?;
    if unmapped(index) || !live(bar.addr, bar.size) {
        return None;
    }
    if CLAIMS[index].compare_exchange(0, 1, Ordering::AcqRel, Ordering::Relaxed).is_err() {
        return None;
    }
    with_config(|cfg| {
        f.enable(cfg, true, false, true);
        if f.caps.msi.is_some() || f.caps.msix.is_some() {
            f.disable_intx(cfg);
        }
    });
    Some(Claim { function: table().get(index)?, index })
}

/// Give a claimed function back: mastering off and the claim released, so a
/// later driver can take it. The vectors are the driver's to free first.
pub fn release(claim: &Claim) {
    claim.shutdown();
    if let Some(slot) = CLAIMS.get(claim.index) {
        slot.store(0, Ordering::Release);
    }
}

/// Whether a driver holds this function.
pub fn is_claimed(f: &Function) -> bool {
    table().index_of(f).is_some_and(|i| CLAIMS[i].load(Ordering::Acquire) != 0)
}

/// Functions nobody has claimed, which is what the boot log's summary line
/// prints.
pub fn unclaimed() -> usize {
    let n = table().len();
    CLAIMS[..n].iter().filter(|c| c.load(Ordering::Relaxed) == 0).count()
}

/// Allocate a vector on the quietest core and build the message for it, without
/// touching the function: for a driver that programs the function itself through
/// a Stage 1 front. Freeing it needs both halves, so the core comes back too.
pub fn alloc_msi(handler: crate::irq::Handler) -> Option<(usize, Message)> {
    let (core, message) = crate::irq::x86::msi_any(handler)?;
    msi_supported().then_some((core, message)).or_else(|| {
        crate::irq::x86::free_msi(core, message);
        None
    })
}

/// Point a function's MSI capability at `handler` on `core`: allocate the
/// vector there, write the address and data, unmask, enable. One message and
/// one vector.
///
/// `None` - with the vector given back - when the function has no MSI, the
/// platform refuses MSI, the core is out of vectors, or the function will not
/// take the block. The caller's fallback is [`route_intx`].
pub fn enable_msi(f: &Function, core: usize, handler: crate::irq::Handler) -> Option<Message> {
    f.caps.msi?;
    let message = msi_for(core, handler)?;
    if with_config(|cfg| f.program_msi(cfg, message, 1)) {
        Some(message)
    } else {
        crate::irq::x86::free_msi(core, message);
        None
    }
}

/// [`enable_msi`] on whichever core has the fewest device vectors, which is the
/// call for a driver with one interrupt: CLAUDE.md wants device work off core 0
/// and this is how it gets off. Returns the core it chose, because freeing the
/// vector needs it.
pub fn enable_msi_any(f: &Function, handler: crate::irq::Handler) -> Option<(usize, Message)> {
    let core = crate::irq::x86::pick_core();
    enable_msi(f, core, handler).map(|message| (core, message))
}

/// How many MSI-X entries a function has: 0 without the capability, so a driver
/// asks once and loops.
pub fn msix_entries(f: &Function) -> usize {
    f.caps.msix.map_or(0, |m| m.entries as usize)
}

/// A window over the MSI-X table for a driver that programs its own entries with
/// [`pci::Function::program_msix_entries`]. `None` without the capability, or
/// when the BAR holding the table is not live - the table lives inside a BAR, so
/// the mapping that covers the function covers it.
pub fn msix_window(f: &Function) -> Option<pci::Reg> {
    let (at, bytes) = f.msix_table()?;
    let index = table().index_of(f)?;
    // The window opens at the BAR, not at the table: `Msix::entry` already
    // counts the table's offset in. Opening it at the table put every entry
    // write a second offset further on - BAR0+0x6000 for QEMU's xHCI, whose
    // table is at 0x3000 of a 16 KiB BAR.
    let bar = at - u64::from(f.caps.msix?.table_offset);
    (!unmapped(index) && live(at, bytes as u64)).then_some(pci::Reg(bar as usize))
}

/// One MSI-X entry: allocate the vector on `core`, write the entry through the
/// function's own table window, unmask it and switch the capability on. Every
/// entry carries its own message, so four calls with four cores is one queue and
/// one interrupt per core, which is what a multi-queue device wants.
///
/// `None` - vector given back - when there is no MSI-X, the entry is out of
/// range, the table is not mapped, or the function does not take the write.
pub fn enable_msix(f: &Function, entry: usize, core: usize, handler: crate::irq::Handler) -> Option<Message> {
    let mut table = msix_window(f)?;
    let message = msi_for(core, handler)?;
    let ok = with_config(|cfg| f.program_msix(cfg, &mut table, entry, message));
    if ok {
        Some(message)
    } else {
        crate::irq::x86::free_msi(core, message);
        None
    }
}

/// [`enable_msix`] on the quietest core.
pub fn enable_msix_any(f: &Function, entry: usize, handler: crate::irq::Handler) -> Option<(usize, Message)> {
    let core = crate::irq::x86::pick_core();
    enable_msix(f, entry, core, handler).map(|message| (core, message))
}

/// Give back the vector a message carries and switch the capability off, leaving
/// the address and data in place: a driver reloading or parking a queue. The
/// core is the one `enable_msi` named, because that is where the vector lives.
pub fn disable_msi(f: &Function, core: usize, message: Message) -> bool {
    let off = with_config(|cfg| f.set_msi_enable(cfg, false));
    crate::irq::x86::free_msi(core, message) && off
}

/// The GSI a function's legacy pin reaches, as the firmware left it in the
/// function's own `Interrupt Line` register.
///
/// Platform firmware writes that register from `_PRT` and the routing
/// registers, so it is the ACPI-free way to the same number - there is no AML
/// interpreter yet, and until there is one this is the honest approximation.
/// `None` when the function has no pin, the register is zero or 0xFF (nothing
/// routed), or no registered I/O APIC answers for the line.
pub fn intx_gsi(f: &Function) -> Option<u32> {
    if !(1..=4).contains(&f.irq_pin) {
        return None;
    }
    let gsi = u32::from(f.irq_line);
    if gsi == 0 || gsi == 0xFF {
        return None;
    }
    crate::irq::x86::ioapic_for(gsi).map(|_| gsi)
}

/// Route a function's legacy pin through the I/O APIC to `handler` on the
/// quietest core, and return the vector. The line is unmasked, so a level pin
/// that is already asserted fires as soon as the handler is in place.
///
/// A function with no routed pin gets `None`: the boot log said `no interrupt`
/// for it, and the driver must cope without one. All five Stage 2 devices do
/// MSI, so this exists so that a function without it fails loudly rather than
/// silently, and so the fallback the plan asks for is real.
pub fn route_intx(f: &Function, handler: crate::irq::Handler) -> Option<u8> {
    let gsi = intx_gsi(f)?;
    let core = crate::irq::x86::pick_core();
    let (polarity, trigger) = override_of(gsi);
    crate::irq::x86::route_gsi(gsi, polarity, trigger, core, handler)
}

/// Mask or unmask a routed legacy line, leaving its vector and handler alone.
pub fn mask_intx(f: &Function, masked: bool) -> bool {
    intx_gsi(f).is_some_and(|gsi| crate::irq::x86::mask_gsi(gsi, masked))
}

/// A message for `handler` on `core`, or None when the platform or the core
/// says no. The vector is allocated here, so the message and the IDT slot are
/// made in the same breath and cannot disagree.
fn msi_for(core: usize, handler: crate::irq::Handler) -> Option<Message> {
    if !msi_supported() || core >= crate::irq::x86::MAX_CORES {
        return None;
    }
    crate::irq::x86::msi(core, handler)
}

/// The polarity and trigger the MADT asks for on this GSI, or active-high edge:
/// the PC legacy default, and what a line with no override is.
fn override_of(gsi: u32) -> (crate::ioapic::Polarity, crate::ioapic::Trigger) {
    use crate::ioapic::{Polarity, Trigger};
    let table = OVERRIDES.lock();
    for i in 0..table.n {
        if table.gsi[i] == gsi {
            // Bits 1:0 polarity: 0 conforms to the legacy source, 1 active-low,
            // 3 reserved; bits 3:2 trigger: 0 conforms, 1 edge, 3 level. A
            // legacy IRQ conforms to high and edge.
            return (
                match table.flags[i] & 3 {
                    1 => Polarity::Low,
                    _ => Polarity::High,
                },
                match (table.flags[i] >> 2) & 3 {
                    1 => Trigger::Edge,
                    3 => Trigger::Level,
                    _ => Trigger::Edge,
                },
            );
        }
    }
    (Polarity::High, Trigger::Edge)
}

/// Whether a table entry's windows are missing. Bit per entry, two words.
fn unmapped(index: usize) -> bool {
    index < pci::CAP && UNMAPPED[index / 32].load(Ordering::Relaxed) & (1 << (index % 32)) != 0
}

/// Every assigned memory BAR, uncached and no-execute, and the counts of what
/// is live and what is not. The boot map carries the windows the UEFI memory
/// map reported as memory-mapped I/O - every BAR the firmware placed - and this
/// is what covers a BAR the kernel assigned itself, in a window firmware left
/// free and never reported.
///
/// `paging::map_device` is the seam: uncached, no-execute, kernel-only, one
/// range, refusing to change a mapping that is already there, callable from any
/// core and flushing this core's own TLB. The state is made first and read
/// second: a missing window is mapped and then probed, so a driver never finds
/// out by touching a register, and the log says which window is the problem.
fn map_windows(table: &Pci) -> (usize, usize) {
    let mut live_count = 0;
    let mut missing = 0;
    for (index, f) in table.iter().enumerate() {
        let mut hole = false;
        for bar in f.bars.iter() {
            if !bar.memory() || !bar.assigned() || bar.size == 0 {
                continue;
            }
            if !live(bar.addr, bar.size) {
                // A window the firmware never reported: ask for it once.
                if super::paging::map_device(bar.addr, bar.addr, bar.size).is_err()
                    || !live(bar.addr, bar.size)
                {
                    if !hole {
                        hole = true;
                        missing += 1;
                        UNMAPPED[index / 32].fetch_or(1 << (index % 32), Ordering::Relaxed);
                        println!(
                            "pci {:02x}:{:02x}.{:x}: BAR window {:#x} of {} bytes is not mapped, the function is not usable",
                            f.bus, f.dev, f.func, bar.addr, bar.size
                        );
                    }
                    continue;
                }
            }
            live_count += 1;
        }
    }
    (live_count, missing)
}

/// Map a device memory window so the CPU can read it: uncached, no-execute,
/// the identity one (virtual address is the physical).  A no-op when the boot
/// map already carried the window, because `map_device` refuses to change a
/// mapping that is already there; `false` when the window is not reachable and
/// cannot be mapped.
///
/// Read-side seam for a command that wants to read a BAR it did not bring up
/// itself (the `igd` probe reads a display BAR the boot map already mapped).
pub fn map_window(at: u64, size: u64) -> bool {
    if !live(at, size) {
        if super::paging::map_device(at, at, size).is_err() || !live(at, size) {
            return false;
        }
    }
    true
}

/// Whether a device window is reachable by the CPU: inside the address space
/// the kernel can name, and not faulting at either end of it. The first byte is
/// probed because a window the map never carried faults there, and the last
/// because a window may straddle a hole between two reported ranges. Reads only,
/// at the first and last byte of the BAR - register zero of every controller in
/// the plan is read-only, so the probe changes nothing in the device.
fn live(at: u64, size: u64) -> bool {
    use crate::exception::probe_faults;
    // A linear address has to be canonical, not merely below 1 << 48: a BAR
    // above 128 TiB has no mapping the identity map can hold, and probing it is
    // an exception on the core that brings the bus up. Every 64-bit BAR
    // firmware places there is a window this kernel cannot reach.
    if at == 0 || size == 0 || !super::paging::canonical_range(at, at + size) {
        return false;
    }
    let last = at + size - 1;
    !probe_faults(at, false) && (last & !(PAGE_SIZE - 1) == at & !(PAGE_SIZE - 1) || !probe_faults(last & !(PAGE_SIZE - 1) | 3, false))
}

/// One line for the log, rebuilt on request: the scan's counts and what is
/// claimed now. The shell can print it again after bring-up.
pub fn log_summary(out: &mut dyn FnMut(&str)) {
    let mut buf = [0u8; 256];
    let text = summary_into(&mut buf);
    if !text.is_empty() {
        out(text);
    }
}

/// The same line into a caller's buffer, empty when the buffer is too small.
pub fn summary_line(buf: &mut [u8]) -> &str {
    summary_into(buf)
}

fn summary_into(buf: &mut [u8]) -> &str {
    let mut w = Line { buf, len: 0 };
    let _ = table().tally().write(&mut w);
    let _ = write!(w, ", claimed {}", table().len() - unclaimed());
    core::str::from_utf8(&w.buf[..w.len]).unwrap_or("")
}

/// A `core::fmt::Write` over a caller's buffer that stops taking bytes when the
/// buffer is full instead of wrapping or panicking. Everything written through
/// it is ASCII, so a length check is a whole check.
struct Line<'a> {
    buf: &'a mut [u8],
    len: usize,
}

impl core::fmt::Write for Line<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let room = self.buf.len().saturating_sub(self.len);
        let take = s.len().min(room);
        self.buf[self.len..self.len + take].copy_from_slice(&s.as_bytes()[..take]);
        self.len += take;
        if take < s.len() {
            return Err(core::fmt::Error);
        }
        Ok(())
    }
}
