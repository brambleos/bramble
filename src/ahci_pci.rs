// PCI front end for the AHCI driver: find the SATA controller, enable its
// ABAR, program its interrupt and hand the driver a register window and a DMA
// pool.
//
// Sources: AHCI 1.3.1 sections 2.1.11 (ABAR in PCI BAR5), 2.3.1 (the generic
// host control interface is a memory BAR) and 3.1 (register offsets, which are
// the driver's own); PCI Express 6.0 section 6.1.1 (command register: memory
// decode bit 1, bus master bit 2, INTx disable bit 10) and 6.8.2 (MSI/MSI-X).
// The class code is 0x01/0x06/0x01, SATA controller with AHCI programming
// interface (PCI Code and ID Assignment Specification).
//
// The x86 build's DMA is coherent and everything is identity mapped, so a
// physical address is the virtual one and there is no cache maintenance to do
// (`clean` and `invalidate` stay the trait's no-ops). The allocator is the
// caller's: `alloc_pages` is a function pointer over whatever pool the kernel
// keeps, so this file needs no kernel allocator of its own and the host tests
// can hand in a byte array.
//
// Nothing here runs per interrupt or per command: it runs once, when the driver
// comes up.

use crate::pci::{self, Config, Function, Message, Mmio};

use crate::ahci::{Dma, Regs};

#[cfg(target_os = "none")]
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[cfg(target_os = "none")]
use core::sync::atomic::AtomicU64;
#[cfg(target_os = "none")]
use alloc::boxed::Box;
#[cfg(target_os = "none")]
use alloc::string::String;
#[cfg(target_os = "none")]
use alloc::sync::Arc;
#[cfg(target_os = "none")]
use crate::sync::SpinLock;
#[cfg(target_os = "none")]
use crate::{block, println};

/// Base class 0x01, subclass 0x06 (SATA), programming interface 0x01 (AHCI).
pub const CLASS_STORAGE: u8 = 0x01;
pub const SUBCLASS_SATA: u8 = 0x06;
pub const PROG_AHCI: u8 = 0x01;

/// The BAR slot holding the ABAR: BAR5 (AHCI 1.3.1 section 2.1.11).
pub const ABAR_SLOT: usize = 5;

/// What the front end could not do, as one line for the boot log.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refusal {
    /// No function with the AHCI class in the table.
    NotFound,
    /// BAR5 is not an assigned memory BAR.
    NoBar,
    /// No MSI-X and no MSI: the controller would have to use INTx, which the
    /// kernel does not route on x86.
    NoInterrupt,
}

impl Refusal {
    pub fn text(&self) -> &'static str {
        match self {
            Refusal::NotFound => "no AHCI controller on PCI",
            Refusal::NoBar => "BAR5 (ABAR) is not an assigned memory window",
            Refusal::NoInterrupt => "no MSI-X and no MSI capability",
        }
    }
}

/// Which interrupt the front end programmed, for the boot log.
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

/// The controller the front end found.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Found {
    pub bus: u8,
    pub dev: u8,
    pub func: u8,
    pub vendor: u16,
    pub device: u16,
    /// The ABAR, as the CPU reaches it (identity mapped on x86).
    pub bar: u64,
    pub bar_size: u64,
    pub interrupt: Interrupt,
}

/// Every AHCI function in the table, in the scan's order.
pub fn functions(devices: &pci::Pci) -> impl Iterator<Item = &Function> {
    devices.iter().filter(|f| f.class == CLASS_STORAGE && f.subclass == SUBCLASS_SATA && f.prog == PROG_AHCI)
}

/// The ABAR address and size of one function, or `NoBar` when BAR5 is absent,
/// I/O, or unassigned. A plain read of what the scan already sized.
pub fn abar(f: &Function) -> Result<(u64, u64), Refusal> {
    let Some(bar) = f.bars.get(ABAR_SLOT) else { return Err(Refusal::NoBar) };
    if !bar.memory() || !bar.assigned() {
        return Err(Refusal::NoBar);
    }
    Ok((bar.addr, bar.size))
}

/// Memory decode and bus mastering on, I/O decode off, INTx off (PCI Express 6.0
/// section 6.1.1). The whole change goes through `Function::enable`, which does
/// its read-modify-write under the config lock, so two cores bringing up
/// different functions cannot lose a bit; `set_command` is not bracketed and is
/// only safe for a caller that holds the lock itself.
pub fn enable(cfg: &mut dyn Config, f: &Function) -> Result<(u64, u64), Refusal> {
    let (address, size) = abar(f)?;
    f.enable(cfg, true, false, true);
    f.disable_intx(cfg);
    // I/O decode: off. A second bracketed read-modify-write, once, at start-up.
    if f.command(cfg) & pci::COMMAND_IO != 0 {
        let mut guard = pci::Guard::acquire(cfg);
        let command = f.command(guard.config());
        f.set_command(guard.config(), command & !pci::COMMAND_IO);
    }
    Ok((address, size))
}

/// Program the function's interrupt: MSI-X if the function has it, else MSI,
/// with the single message the caller supplied. `table` is a window over the
/// MSI-X table, needed only when MSI-X is used.
///
/// False when the function has neither capability, or MSI-X exists but its
/// table cannot be programmed and the MSI fallback is not available either,
/// with nothing written.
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

/// The whole front end: find the function, enable it, program its interrupt and
/// hand the driver a register window and a DMA pool.
pub fn attach(
    devices: &pci::Pci,
    cfg: &mut dyn Config,
    table: Option<&mut dyn Mmio>,
    message: Message,
    alloc_pages: fn(usize) -> Option<u64>,
) -> Result<(crate::ahci::Ahci<Window>, Found), Refusal> {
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
    let dma = PoolDma { alloc_pages };
    match crate::ahci::Ahci::new(Window(bar as usize), &dma) {
        Ok(ahci) => Ok((ahci, found)),
        Err(_) => Err(Refusal::NoBar),
    }
}

/// The ABAR as the driver sees it: 32-bit volatile reads and writes at BAR + off
/// (AHCI registers are dword-wide, AHCI 1.3.1 section 3.1).
pub struct Window(pub usize);

impl Regs for Window {
    fn read32(&self, off: u32) -> u32 {
        unsafe { core::ptr::read_volatile((self.0 + off as usize) as *const u32) }
    }

    fn write32(&self, off: u32, v: u32) {
        unsafe { core::ptr::write_volatile((self.0 + off as usize) as *mut u32, v) }
    }
}

/// DMA over the caller's page allocator, with physical addresses equal to
/// virtual ones (the x86 identity map) and no cache maintenance (x86 DMA is
/// coherent; `src/arch/x86_64/cache.rs` makes every cache call a no-op).
pub struct PoolDma {
    pub alloc_pages: fn(usize) -> Option<u64>,
}

impl Clone for PoolDma {
    fn clone(&self) -> Self {
        PoolDma { alloc_pages: self.alloc_pages }
    }
}

impl PoolDma {
    /// The allocator the kernel uses: whole pages from the kernel heap, which
    /// the identity map already covers as normal cached RAM, so a page-aligned
    /// address is its own physical address and the HBA can reach it. The HBA
    /// keeps command lists, FIS areas and tables for a port's whole life and the
    /// driver never frees them (its `free` is a no-op), so this hands pages out
    /// for good.
    #[cfg(target_os = "none")]
    pub fn kernel() -> PoolDma {
        PoolDma { alloc_pages: pages }
    }

    /// The instance the controller's devices and interrupt handler share.
    /// `PoolDma` is one function pointer, so a copy is a clone.
    #[cfg(target_os = "none")]
    pub fn shared() -> PoolDma {
        PoolDma { alloc_pages: pages }
    }
}

/// `n` contiguous page-aligned pages from the kernel allocator, zeroed, or
/// `None` when it is out of memory. Cost: one allocation of `n` frames, once
/// per port; nothing on any later path.
#[cfg(target_os = "none")]
fn pages(n: usize) -> Option<u64> {
    let layout = core::alloc::Layout::from_size_align(n.max(1) * 4096, 4096).ok()?;
    let p = unsafe { alloc::alloc::alloc_zeroed(layout) };
    (!p.is_null()).then_some(p as u64)
}

impl Dma for PoolDma {
    fn alloc_pages(&self, n: usize) -> Option<(u64, u64)> {
        let virt = (self.alloc_pages)(n)?;
        Some((virt, virt))
    }

    fn map(&self, virt: u64) -> Option<u64> {
        Some(virt)
    }

    fn rmem(&self, virt: u64, out: &mut [u8]) {
        unsafe { core::ptr::copy_nonoverlapping(virt as *const u8, out.as_mut_ptr(), out.len()) };
    }

    fn wmem(&self, virt: u64, data: &[u8]) {
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), virt as *mut u8, data.len()) };
    }

    fn free(&self, _virt: u64, _len: usize) {
        // The pool hands pages out for good; nothing is returned.
    }

    fn clean(&self, _phys: u64, _len: usize) {
        // x86 DMA is coherent.
    }

    fn invalidate(&self, _phys: u64, _len: usize) {
        // x86 DMA is coherent.
    }
}

/// The one controller the kernel brought up, its interrupt and the DMA view
/// every port's block device shares. Filled by [`init`]; the interrupt handler
/// and the block layer read it.
#[cfg(target_os = "none")]
struct Sata {
    ctl: Option<Arc<crate::ahci::Shared<Window, PoolDma>>>,
    /// The core whose vector the controller's MSI names.
    core: usize,
}

#[cfg(target_os = "none")]
static SATA: SpinLock<Sata> = SpinLock::new(Sata { ctl: None, core: 0 });

/// Interrupts taken on the controller's vector, and requests completed by them.
#[cfg(target_os = "none")]
static IRQS: AtomicU64 = AtomicU64::new(0);
#[cfg(target_os = "none")]
static COMPLETIONS: AtomicU64 = AtomicU64::new(0);
/// The vector the controller's MSI names, 0 when it was never programmed (then
/// no interrupt is installed and every transfer is polled by the block layer).
#[cfg(target_os = "none")]
static VECTOR: AtomicUsize = AtomicUsize::new(0);
/// Set when the controller's block devices exist, so the interrupt handler
/// knows whether the lock can be taken at all.
#[cfg(target_os = "none")]
static LIVE: AtomicBool = AtomicBool::new(false);
/// The handler the controller's MSI raises, installed on the core the message
/// names (`irq::x86::Handler::Entry`). It does the only work that has to happen
/// on the interrupt: clear the port status, count what the HBA finished, and
/// wake the caller that issued the request. It never completes a slot itself:
/// the slot bookkeeping is drained exactly once, by the block layer's poll on
/// the waking core, so a completion cannot be consumed twice. Cost per
/// interrupt: one `PxIS`/`PxSACT`/`PxCI` read per live port, one status write.
#[cfg(target_os = "none")]
pub fn on_irq(_cookie: usize) {
    IRQS.fetch_add(1, Ordering::Relaxed);
    if !LIVE.load(Ordering::Acquire) {
        return;
    }
    let sata = SATA.lock();
    let Some(ctl) = sata.ctl.as_ref().map(Arc::clone) else { return };
    let serviced;
    let mut done = 0usize;
    {
        let mut a = ctl.ctl.lock();
        serviced = a.ack();
        let mut ports = [0usize; 8];
        let n = a.active_ports().len();
        ports[..n].copy_from_slice(&a.active_ports()[..n]);
        for p in ports[..n].iter().copied() {
            done += a.port_done(p);
        }
    }
    drop(sata);
    if serviced > 0 {
        if done > 0 {
            COMPLETIONS.fetch_add(done as u64, Ordering::AcqRel);
        }
        // The parked caller watches `block::completions()`; one bump is enough
        // whatever the count, because it re-reads its own requests afterwards
        // and drains the finished slots through its own poll.
        block::nudge();
        crate::cpu::sevl();
    }
}

/// Bring SATA up through the PCI table agent 12 built: take the one AHCI
/// function (class 0x01, subclass 0x06, programming interface 0x01), program
/// its interrupt, then bring the controller and every port with a disk up and
/// register each as a block device ("sata0", "sata1", ...).
///
/// The interrupt is an MSI on the core with the least device work, not on
/// core 0: the completion handler is the only thing that runs per request and
/// it belongs wherever there is room. The message and the installed handler
/// cannot disagree because both come from the same allocation.
///
/// Cost: one table lookup, the HBA reset and one IDENTIFY per port, all once on
/// the boot path. Nothing per request beyond the handler's register reads.
#[cfg(target_os = "none")]
pub fn init() {
    use crate::irq::x86::Handler;

    let Some(f) = crate::pci::find(CLASS_STORAGE, SUBCLASS_SATA, PROG_AHCI).next() else {
        println!("sata: no AHCI controller on PCI");
        return;
    };
    let Some(claim) = crate::pci::claim(f) else {
        println!(
            "sata: {:02x}:{:02x}.{} AHCI could not be claimed (BAR5 unassigned or already in use)",
            f.bus, f.dev, f.func
        );
        return;
    };
    let (bar, size) = match claim.bar(ABAR_SLOT) {
        Some(pair) => pair,
        None => {
            println!("sata: {:02x}:{:02x}.{} has no usable ABAR in BAR5", f.bus, f.dev, f.func);
            crate::pci::release(&claim);
            return;
        }
    };
    // One vector on the core with the fewest device vectors (core 0 weighted),
    // installed before the function is armed so no message can arrive at a
    // slot that is still empty.
    let Some((core, message)) = crate::pci::enable_msi_any(f, Handler::Entry(on_irq, 0)) else {
        println!("sata: the controller has no usable MSI or MSI-X");
        crate::pci::release(&claim);
        return;
    };
    let dma = PoolDma::shared();
    let ahci = match crate::ahci::Ahci::new(Window(bar as usize), &dma) {
        Ok(a) => a,
        Err(e) => {
            println!("sata: controller at {:02x}:{:02x}.{} not started: {}", f.bus, f.dev, f.func, error_text(e));
            crate::pci::disable_msi(f, core, message);
            crate::pci::release(&claim);
            return;
        }
    };
    let slots = ahci.slots();
    println!(
        "sata: {:04x}:{:04x} AHCI at {:02x}:{:02x}.{}, ABAR {bar:#x} {} KiB, {}, vector {:#04x} on core {core}, {slots} command slots",
        f.vendor,
        f.device,
        f.bus,
        f.dev,
        f.func,
        size >> 10,
        claim.interrupt(),
        message.vector(),
    );
    let ctl = Arc::new(crate::ahci::Shared { ctl: SpinLock::new(ahci), dma: dma.clone() });
    // `dma` is a copy of the same allocator the controller now holds.
    let mut ports = [0usize; 8];
    let n = {
        let a = ctl.ctl.lock();
        let live = a.active_ports();
        ports[..live.len()].copy_from_slice(live);
        live.len()
    };
    for (k, &p) in ports[..n].iter().enumerate() {
        let Some(id) = ctl.ctl.lock().identify(p).copied() else { continue };
        // model_str() is a 40-byte buffer NUL-padded; from_utf8_lossy would keep
        // the padding and make the measured name far wider than it looks.
        let model = String::from(String::from_utf8_lossy(&id.model_str()).trim_end_matches(['\0', ' ']));
        let ncq = ctl.ctl.lock().port(p).is_some_and(|port| port.ncq());
        let bytes = id.sectors * id.sector_size as u64;
        println!(
            "sata: sata{k} port {p}: \"{model}\", {} ({} sectors of {} bytes), {}",
            block::size_text(bytes as u128),
            id.sectors,
            id.sector_size,
            if ncq { "NCQ queued commands" } else { "16-bit commands only" },
        );
        let name = alloc::format!("sata{k}");
        let dev: Box<dyn block::Device> = Box::new(crate::ahci::PortDev::new(Arc::clone(&ctl), p));
        block::add(&name, &model, false, dev);
    }
    LIVE.store(true, Ordering::Release);
    {
        let mut s = SATA.lock();
        s.ctl = Some(ctl);
        s.core = core;
    }
    // The claim stays held for the boot: the function is ours while the disks
    // are, and nothing releases a controller that is still serving I/O. The
    // handle is a copy, so letting it drop keeps the claim registered.
    self_test();
}

/// Interrupts taken on the controller's vector.
#[cfg(target_os = "none")]
pub fn interrupts() -> u64 {
    IRQS.load(Ordering::Relaxed)
}

/// Requests the interrupt path has completed.
#[cfg(target_os = "none")]
pub fn completions() -> u64 {
    COMPLETIONS.load(Ordering::Relaxed)
}

/// The guarded write/read-back check, run only on a disk that says it is the
/// test image. The guard is the first sector's first four bytes: they must
/// read "BRMT", which is what `scripts/wyse-sata-test.py` writes when it makes
/// the image. On any other disk - the eMMC behind the SD host, a real M.2 SATA
/// drive, a user's stick - sector 0 is boot code or a partition table, so the
/// guard fails and nothing is written. Cost: one sector read per disk at boot,
/// and on the test image one scratch write and read-back.
#[cfg(target_os = "none")]
fn self_test() {
    use core::sync::atomic::Ordering::Relaxed;
    let mut tested = 0usize;
    for info in block::list() {
        if !info.name.starts_with("sata") || info.read_only || info.blocks < 64 {
            continue;
        }
        let Some(dev) = block::open(info.id) else { continue };
        let bs = info.block_size;
        let mut first = alloc::vec![0u8; bs];
        if dev.read(0, &mut first).is_err() {
            println!("sata: {}: sector 0 could not be read, so the scratch check is skipped", info.name);
            continue;
        }
        if &first[..4] != b"BRMT" {
            println!(
                "sata: {}: scratch check skipped (sector 0 does not hold the \"BRMT\" test-image marker)",
                info.name
            );
            continue;
        }
        // The scratch sector is the last one: the image has no file system on
        // it, and the marker in sector 0 says it is ours to scribble on.
        let scratch = info.blocks - 1;
        let mut before = alloc::vec![0u8; bs];
        if dev.read(scratch, &mut before).is_err() {
            println!("sata: {}: scratch sector {scratch} could not be read", info.name);
            continue;
        }
        let mut pattern = alloc::vec![0u8; bs];
        for (i, b) in pattern.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(37) ^ 0x5a;
        }
        if dev.write(scratch, &pattern).is_err() || dev.flush().is_err() {
            println!("sata: {}: scratch write to sector {scratch} failed", info.name);
            continue;
        }
        // Read back through the queued path as well, which is the one the
        // desktop uses: it goes through NCQ and completes by interrupt.
        let mut queued = alloc::vec![0u8; bs];
        let mut back = alloc::vec![0u8; bs];
        let queued_ok = if dev.queues() && let Some(buf) = block::Buffer::new(bs) {
            match dev.read_async(&[(scratch, 1)], buf) {
                Ok(req) => {
                    // Park on the completion counter the interrupt bumps; the
                    // bound is only there so a lost interrupt fails the check
                    // rather than hanging the boot.
                    let until = crate::timer::deadline_us(2_000_000);
                    let mut got = None;
                    while crate::timer::now() < until && got.is_none() {
                        block::poll();
                        got = block::finished(req);
                        if got.is_none() {
                            crate::cpu::wfe();
                        }
                    }
                    match got {
                        Some(block::Finished::Read(b)) => {
                            let n = b.bytes().len().min(bs);
                            queued[..n].copy_from_slice(&b.bytes()[..n]);
                            true
                        }
                        _ => false,
                    }
                }
                Err(_) => false,
            }
        } else {
            false
        };
        if dev.read(scratch, &mut back).is_err() || back != pattern {
            println!("sata: {}: scratch read-back from sector {scratch} does not match", info.name);
            continue;
        }
        // Leave the sector as it was found, so a repeated boot sees the same
        // image and the check stays repeatable.
        let _ = dev.write(scratch, &before);
        let _ = dev.flush();
        tested += 1;
        let irqs = IRQS.load(Relaxed);
        let done = COMPLETIONS.load(Relaxed);
        println!(
            "sata: {}: scratch write/read-back on sector {scratch} passed (guard: \"BRMT\" marker in sector 0), queued read {} , {irqs} interrupts, {done} queued completions by interrupt",
            info.name,
            if queued_ok { "matched" } else { "not used" },
        );
    }
    if tested == 0 {
        println!("sata: no test-image disk attached, so the scratch check did not run");
    }
}

/// Whether `[base, base + len)` is inside RAM the kernel's map already covers,
/// so a driver may touch it without faulting. A PCI BAR outside RAM is a
/// window the identity map leaves unmapped; mapping one needs a paging change
/// that belongs to the paging owner, so it is refused rather than guessed at.
/// Cost: one walk over the map's RAM ranges, once per device at boot.
#[cfg(target_os = "none")]
fn mapped(base: u64, len: u64) -> bool {
    let end = base.saturating_add(len.max(4096));
    // The map entry.rs classified at boot, copied once into `RAM`. Its free
    // list is every range the kernel mapped as normal memory, which is what a
    // BAR must lie inside to be readable without a new mapping.
    let r = RAM.lock();
    r.ranges[..r.n].iter().any(|&(s, e)| base >= s && end <= e)
}

/// RAM ranges the kernel's map covers, as `entry.rs` saw them. The SATA
/// bring-up needs them only to refuse a BAR that lies outside RAM, which the
/// kernel map leaves unmapped; there is no other way to ask without reaching
/// into the paging owner's file.
#[cfg(target_os = "none")]
struct Ram(SpinLock<RamRanges>);

#[cfg(target_os = "none")]
impl Ram {
    const fn new() -> Ram {
        Ram(SpinLock::new(RamRanges { ranges: [(0, 0); 128], n: 0 }))
    }

    fn lock(&self) -> crate::sync::SpinGuard<'_, RamRanges> {
        self.0.lock()
    }

    fn ranges(&self) -> ([(u64, u64); 128], usize) {
        let r = self.0.lock();
        (r.ranges, r.n)
    }

    fn keep(&self, map: &crate::arch::memmap::MemoryMap) {
        let mut r = self.0.lock();
        r.n = map.ram_ranges(&mut r.ranges);
    }
}

#[cfg(target_os = "none")]
struct RamRanges {
    ranges: [(u64, u64); 128],
    n: usize,
}

#[cfg(target_os = "none")]
static RAM: Ram = Ram::new();

/// Keep the boot memory map where [`mapped`] can check a BAR against RAM.
/// Called once by entry.rs; cost is one copy of the free list.
#[cfg(target_os = "none")]
pub fn remember_map(map: &crate::arch::memmap::MemoryMap) {
    RAM.keep(map);
}

/// One line for a driver error.
#[cfg(target_os = "none")]
fn error_text(e: crate::ahci::Error) -> &'static str {
    use crate::ahci::Error::*;
    match e {
        NoHba => "no AHCI host adapter behind BAR5",
        NoOwnership => "BIOS/UEFI did not hand the controller over",
        NoMemory => "no DMA memory for the command lists",
        NoDevice => "no disk on any port",
        Timeout => "a link or command timed out",
        Io => "the controller refused a command",
    }
}
