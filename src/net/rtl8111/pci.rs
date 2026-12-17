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

/// How many RTL8111s the PCI scan found, whether or not any of them was usable.
///
/// `attach_all` counts the cards that came up, so zero means two quite different
/// things, and a board run needs to know which: no Realtek chip on the bus at all,
/// or a chip that was there and refused. The first says look at the wrong machine;
/// the second says read the line the driver already printed. The count is taken
/// from the table after attaching, so a function the driver claimed and then
/// released on a failed bring-up is still counted - it was on the bus.
#[cfg(target_os = "none")]
pub fn present() -> usize {
    functions(pci::table()).count()
}

/// The Ethernet functions the bus *does* have, as `vendor:device`, most
/// scan-order first. Say what is there, not only what is missing.
///
/// The reason for this is a QEMU run that read as a failure while working
/// correctly: the machine boots with an implicit `rtl8139` on the bus, which is a
/// Realtek and an Ethernet controller and is not one this driver can use, so
/// "no RTL8111" and "a Realtek is sitting right there" are both true at once and
/// the first one alone sends someone to look at the wrong chip. The same line on a
/// board answers the first question the board run exists to ask - is the socketed
/// chip the one the schematic says it is - without anyone having to go and list
/// the bus by hand.
#[cfg(target_os = "none")]
pub fn other_ethernet() -> Vec<(u16, u16)> {
    let mut seen: Vec<(u16, u16)> = Vec::new();
    for f in pci::table().iter().filter(|f| f.class == CLASS_NETWORK && f.subclass == SUBCLASS_ETHERNET) {
        let id = (f.vendor, f.device);
        if id != (VENDOR_REALTEK, DEVICE_RTL8111) && !seen.contains(&id) {
            seen.push(id);
        }
    }
    seen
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

    fn write32(&mut self, virt: usize, v: u32) {
        unsafe { core::ptr::write_volatile(virt as *mut u32, v) }
    }

    fn fence(&mut self) {
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    }
}

// ---------------------------------------------------------------------------
// The kernel side: what `net::init_pci` calls.
//
// Above, a function of its arguments; below, the part that needs a machine.
// Costs, named. One vector per controller - the RTL8111 has a single interrupt
// line and a single pair of rings, so there is nothing to spread. It goes to
// `irq::x86::pick_core`, which weights core 0 at two messages against any other
// core. The handler acknowledges the chip, masks its interrupt mask register and
// records what fired: three MMIO writes and four atomics, no allocation, no
// stack entry. The rings are drained by the core that runs the stack's poll,
// which the handler's kick wakes; unmasking is `Nic::poll`'s, once the rings are
// empty, so a burst costs one interrupt rather than one per frame.
//
// `CONFIG` is left as the driver's init pipeline set it: the pipeline is stepped
// from `poll`, never waited on, and every one of its own waits is bounded
// (10 ms reset, 2.5 ms per PHY access, 20 BMSR polls).
// ---------------------------------------------------------------------------

#[cfg(target_os = "none")]
use alloc::boxed::Box;
#[cfg(target_os = "none")]
use alloc::format;
#[cfg(target_os = "none")]
use alloc::vec::Vec;
#[cfg(target_os = "none")]
use crate::irq::x86::Handler;
#[cfg(target_os = "none")]
use crate::net::rtl8111::{self, Nic};
#[cfg(target_os = "none")]
use crate::pci::Claim;
#[cfg(target_os = "none")]
use crate::sync::SpinLock;

/// What the handler reaches: the driver, its register window and its DMA pool,
/// behind a lock the interrupt takes only to acknowledge the chip. A controller
/// still busy in `poll` is not waited for: the interrupt leaves a note that it
/// was not acknowledged, and the next `poll` does that.
#[cfg(target_os = "none")]
struct Owner {
    nic: Nic,
    regs: Window,
    dma: PoolDma,
}

#[cfg(target_os = "none")]
impl Owner {
    /// Read what the chip wants, say so back and mask it.
    fn acknowledge(&mut self) -> u16 {
        let isr = self.regs.read16(rtl8111::regs::ISR);
        self.nic.irq(&mut self.regs, isr);
        isr
    }
}

#[cfg(target_os = "none")]
mod controller {
    use super::*;
    use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

    pub const CARDS: usize = 4;

    static NIC: [SpinLock<Option<Owner>>; CARDS] =
        [const { SpinLock::new(None) }; CARDS];
    static IRQ: [AtomicU64; CARDS] = [const { AtomicU64::new(0) }; CARDS];
    static SKIP: [AtomicU64; CARDS] = [const { AtomicU64::new(0) }; CARDS];
    static CORES: [AtomicU32; CARDS] = [const { AtomicU32::new(0) }; CARDS];
    /// Every status bit seen so far, and above them the ones of the last interrupt.
    static STATUS: [AtomicU32; CARDS] = [const { AtomicU32::new(0) }; CARDS];
    /// Cards with an interrupt that found the lock taken.
    static MISSED: AtomicU64 = AtomicU64::new(0);
    static PENDING: AtomicU64 = AtomicU64::new(0);
    static COUNT: AtomicUsize = AtomicUsize::new(0);

    pub fn slot() -> Option<usize> {
        let n = COUNT.load(Ordering::Acquire);
        (n < CARDS).then(|| {
            COUNT.store(n + 1, Ordering::Release);
            n
        })
    }

    pub fn install(slot: usize, owner: Owner) {
        if let Some(cell) = NIC.get(slot) {
            *cell.lock() = Some(owner);
        }
    }

    /// The interrupt: acknowledge the chip, record that it has work, and say
    /// whether the run loop has to be told about it. `Nic::irq` is the driver's
    /// own entry - it writes the ISR bits back and zeroes the IMR, so a burst costs
    /// one interrupt, and unmasking is `Nic::poll`'s once the rings are empty.
    ///
    /// A controller whose lock is held elsewhere is not waited for. Its ISR bits
    /// stay set then, and a chip with bits standing sends no further message: the
    /// note in `MISSED` is what makes the next `poll` acknowledge them. Without it
    /// that one interrupt was the last, and frames waited for the next timer.
    pub fn interrupt(slot: usize, core: usize) -> bool {
        let first = || PENDING.fetch_or(1u64 << slot.min(63), Ordering::Relaxed) & (1u64 << slot.min(63)) == 0;
        let Some(cell) = NIC.get(slot) else { return false };
        let Some(mut held) = cell.try_lock() else {
            if let Some(s) = SKIP.get(slot) {
                s.fetch_add(1, Ordering::Relaxed);
            }
            MISSED.fetch_or(1u64 << slot.min(63), Ordering::Release);
            return first();
        };
        let Some(owner) = held.as_mut() else { return false };
        let isr = owner.acknowledge();
        drop(held);
        if let Some(s) = STATUS.get(slot) {
            s.store(s.load(Ordering::Relaxed) & 0xFFFF | isr as u32 | (isr as u32) << 16, Ordering::Relaxed);
        }
        if let (Some(irq), Some(c)) = (IRQ.get(slot), CORES.get(slot)) {
            irq.fetch_add(1, Ordering::Relaxed);
            c.fetch_or(1u32 << core.min(31), Ordering::Relaxed);
        }
        first()
    }

    pub fn pending(slot: usize) -> bool {
        PENDING.load(Ordering::Relaxed) >> slot.min(63) & 1 != 0
    }

    pub fn clear(slot: usize) {
        PENDING.fetch_and(!(1u64 << slot.min(63)), Ordering::Relaxed);
    }

    /// Whether an interrupt came by while the controller was taken, and forget it.
    /// One load when there was none.
    pub fn missed(slot: usize) -> bool {
        let bit = 1u64 << slot.min(63);
        MISSED.load(Ordering::Relaxed) & bit != 0 && MISSED.fetch_and(!bit, Ordering::Acquire) & bit != 0
    }

    pub fn status(slot: usize) -> u32 {
        STATUS.get(slot).map_or(0, |s| s.load(Ordering::Relaxed))
    }

    pub fn count() -> usize {
        COUNT.load(Ordering::Relaxed).min(CARDS)
    }

    /// Take the controller for one pass of the stack's poll.
    pub fn with<T>(slot: usize, f: impl FnOnce(&mut Owner) -> T) -> Option<T> {
        NIC.get(slot)?.lock().as_mut().map(f)
    }

    pub fn read(slot: usize) -> (u64, u64, u32) {
        match (IRQ.get(slot), SKIP.get(slot), CORES.get(slot)) {
            (Some(a), Some(b), Some(c)) => (a.load(Ordering::Relaxed), b.load(Ordering::Relaxed), c.load(Ordering::Relaxed)),
            _ => (0, 0, 0),
        }
    }
}

/// The station address registers: six bytes at 0x00, loaded from the EEPROM at
/// reset (8169 1.21 §6.1). Local because the driver proper reads none of them -
/// it is handed the address, which is what lets its tests inject one.
#[cfg(target_os = "none")]
const ERID0: u16 = 0x0000;

/// The handler every card's vector points at. The cookie is the slot, and it is the
/// whole argument: the card's state is in `controller::NIC`, which is also what the
/// run loop reaches, so no pointer from here has to outlive anything.
#[cfg(target_os = "none")]
pub fn on_interrupt(cookie: usize) {
    if controller::interrupt(cookie, crate::cpu::core_id()) {
        // The core that drains this card is the one that ran its poll; until the
        // first poll there is no such core, and core 0 takes the message.
        match KICK.load(core::sync::atomic::Ordering::Relaxed) {
            usize::MAX => crate::irq::wake_main(),
            core => {
                let _ = crate::irq::x86::wake(core);
            }
        }
    }
}

/// Which core to kick when a frame arrives: the one that ran `poll` last. See the
/// note on the handler: waking a core that is not idle costs one IPI it ignores,
/// waking the wrong one costs the frames a trip across the machine.
#[cfg(target_os = "none")]
static KICK: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(usize::MAX);

/// One line per card for /proc/bramble/speed: interrupts taken, those that found
/// the controller taken, the cores that answered, every status bit seen and those
/// of the last interrupt, frames the chip has not sent yet, and bad ones received.
#[cfg(target_os = "none")]
pub fn report(out: &mut alloc::string::String) {
    use core::fmt::Write;
    for slot in 0..controller::count() {
        let (taken, busy, cores) = controller::read(slot);
        let status = controller::status(slot);
        let (name, waiting, errors, (dropped, held)) = controller::with(slot, |o| (o.nic.name, o.nic.tx.outstanding(), o.nic.rx.errors, (o.nic.irq.dropped(), o.nic.irq.held))).unwrap_or(("?", 0, 0, (0, 0)));
        let _ = writeln!(
            out,
            "net_card {name} interrupts {taken} while_busy {busy} cores {cores:#x} status_seen {:#06x} status_last {:#06x} unsent {waiting} rx_errors {errors} not_listened {dropped:#06x} held {held}",
            status & 0xFFFF,
            status >> 16
        );
    }
}

/// The card as the network stack sees it: which controller slot holds it, where its
/// interrupt went, and whether the driver has finished its init pipeline - the last
/// of these is what makes `next_wake` ask to be called again promptly before ready
/// and lazily after, instead of on a polling interval.
#[cfg(target_os = "none")]
pub struct Card {
    slot: usize,
    /// Vector numbers and the cores they name, for the boot line and `net` in the
    /// shell.
    pub vectors: Vec<(u16, usize)>,
    pub kind: &'static str,
    ready: bool,
    /// When a card that interrupts for nothing is listened to again.
    opens: Option<u64>,
}

#[cfg(target_os = "none")]
impl super::super::Device for Card {
    fn name(&self) -> &str {
        controller::with(self.slot, |o| o.nic.name).unwrap_or("eth?")
    }

    fn mac(&self) -> [u8; 6] {
        controller::with(self.slot, |o| o.nic.mac).unwrap_or([0; 6])
    }

    fn link_up(&self) -> bool {
        controller::with(self.slot, |o| o.nic.link_up).unwrap_or(false)
    }

    fn transmit(&mut self, frame: &[u8]) -> bool {
        controller::with(self.slot, |o| o.nic.transmit(&mut o.dma, frame)).unwrap_or(false)
    }

    /// The batch boundary. The stack has posted every frame it means to send in
    /// this burst; this writes TPPoll once, and the chip sends them all. A posted
    /// descriptor without that is invisible to it, however healthy the driver's
    /// own counts look.
    fn kick(&mut self) {
        controller::with(self.slot, |o| {
            o.nic.flush(&mut o.regs);
        });
    }

    /// One frame out of the RX ring, copied into a fresh buffer for the stack's
    /// own type. The copy is 1.5 KB at most and happens once per inbound packet,
    /// on the core running the run loop; the alternative - the stack taking a
    /// borrow out of the ring - would keep the descriptor owned by the driver
    /// unusable until it let go, which is how you lose a ring slot per packet.
    fn receive(&mut self) -> Option<Vec<u8>> {
        let frame = controller::with(self.slot, |o| {
            let mut buf = alloc::vec![0u8; rtl8111::BUF];
            o.nic.receive(&mut o.dma, &mut buf).map(|n| {
                buf.truncate(n);
                buf
            })
        });
        match frame.flatten() {
            Some(frame) => Some(frame),
            None => {
                controller::clear(self.slot);
                None
            }
        }
    }

    /// One step of the driver's pipeline plus the ring accounting. Every wait in it
    /// is bounded and none of it sleeps, so this is safe at whatever cadence
    /// `next_wake` asks for.
    fn poll(&mut self, now: u64) {
        KICK.store(crate::cpu::core_id(), core::sync::atomic::Ordering::Relaxed);
        let missed = controller::missed(self.slot);
        let step = |o: &mut Owner| {
            if missed {
                o.acknowledge();
            }
            (o.nic.poll(&mut o.regs, &mut o.dma, now), o.nic.irq.opens_at())
        };
        if let Some((ready, opens)) = controller::with(self.slot, step) {
            self.ready |= ready;
            self.opens = opens;
        }
    }

    fn next_wake(&self, now: u64) -> u64 {
        let wake = super::next_wake(self.ready, self.link_up(), controller::pending(self.slot), now);
        self.opens.map_or(wake, |t| wake.min(t))
    }

    fn quiet(&self, now: u64) -> bool {
        !controller::pending(self.slot) && self.ready && self.opens.is_none_or(|t| now < t)
    }

    fn speed(&self) -> Option<crate::net::mii::Link> {
        controller::with(self.slot, |o| o.nic.speed()).flatten()
    }
}

/// `n` page-aligned pages from the kernel allocator, zeroed, or None. Called for
/// the two rings at attach and never again.
#[cfg(target_os = "none")]
fn pages(n: usize) -> Option<u64> {
    let layout = core::alloc::Layout::from_size_align(n.max(1) * 4096, 4096).ok()?;
    let p = unsafe { alloc::alloc::alloc_zeroed(layout) };
    (!p.is_null()).then_some(p as u64)
}

/// Names for the cards, in attach order: the stack wants a stable per-interface
/// name and the plan calls the wired one `eth0`.
#[cfg(target_os = "none")]
const NAMES: [&str; controller::CARDS] = ["eth0", "eth1", "eth2", "eth3"];

/// Attach every RTL8111 the PCI scan found. One line per card that came up, with
/// its MAC and where its interrupt went, and one per refusal, because a board with
/// a controller nobody attached is the failure worth seeing at boot.
#[cfg(target_os = "none")]
pub fn attach_all() -> usize {
    let mut up = 0;
    for (index, f) in functions(pci::table()).enumerate() {
        let Some(claim) = pci::claim(f) else {
            crate::println!("net: rtl8111 {:02x}:{:02x}.{} claimed by another driver", f.bus, f.dev, f.func);
            continue;
        };
        match bring_up(&claim, index) {
            Ok(card) => {
                crate::net::register(Box::new(card));
                up += 1;
            }
            Err(why) => {
                crate::println!("net: rtl8111 {:02x}:{:02x}.{} not used: {}", f.bus, f.dev, f.func, why);
                pci::release(&claim);
            }
        }
    }
    up
}

/// Bring one claimed card up: the window, the MAC out of the chip's own registers,
/// one vector with its handler installed first, then the driver over the rings.
#[cfg(target_os = "none")]
fn bring_up(claim: &Claim, index: usize) -> Result<Card, &'static str> {
    let f = claim.function;
    let slot = controller::slot().ok_or("no controller slot left")?;
    // The BAR comes from the claim, not the scan record, because the claim is what
    // proved the window is mapped and live: `bar` is None for an unassigned BAR, an
    // absent one, and one the PCI step could not map, and says so in the line below.
    let (base, size) = claim.bar(BAR_SLOT).ok_or("register window absent, unassigned or unmapped")?;
    if size < 256 {
        return Err("register window shorter than 256 bytes");
    }
    let regs = Window(base as usize);
    let mut mac = [0u8; 6];
    for (n, byte) in mac.iter_mut().enumerate() {
        *byte = regs.read8(ERID0 + n as u16);
    }
    if mac == [0; 6] || mac == [0xFF; 6] {
        return Err("no station address in the chip or its EEPROM");
    }
    // The vector first: the handler exists before the message does, so a chip that
    // came out of reset mid-attach has nowhere to raise to but a bound slot. The
    // RTL8111 has one line, so one entry is the whole of it, and the core is
    // `pick_core`'s answer, which is never core 0 while another core is free.
    let handler = Handler::Entry(on_interrupt, slot);
    let (kind, vectors) = match claim.msix_entries() {
        0 => pci::enable_msi_any(f, handler)
            .map(|(core, message)| ("msi", alloc::vec::Vec::from([(message.vector() as u16, core)])))
            .ok_or("no usable interrupt: no MSI-X, no MSI")?,
        _ => pci::enable_msix_any(f, 0, handler)
            .map(|(core, message)| ("msi-x", alloc::vec::Vec::from([(message.vector() as u16, core)])))
            .ok_or("MSI-X entry 0 refused")?,
    };
    let name = NAMES[index % NAMES.len()];
    let dma = PoolDma { alloc_pages: pages };
    let Some(nic) = Nic::new(&regs, &mut PoolDma { alloc_pages: pages }, mac, name) else {
        free_vectors(&vectors);
        return Err("ring allocation failed");
    };
    let xid = nic.xid;
    controller::install(slot, Owner { nic, regs, dma });
    let mac = format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]);
    crate::println!(
        "net: {name} {mac} {:04x}:{:04x} at {:02x}:{:02x}.{}, rev {xid:#x}, registers {base:#x} {} KiB, {kind} on core(s) {cores}",
        f.vendor,
        f.device,
        f.bus,
        f.dev,
        f.func,
        size >> 10,
        cores = vectors.iter().map(|(_, c)| alloc::format!("{c}")).collect::<Vec<_>>().join(","),
    );
    Ok(Card { slot, vectors, kind, ready: false, opens: None })
}

/// Give back every vector taken, on the way out of a failed attach: a bound handler
/// that will never be called is a leak that can still be pointed at.
#[cfg(target_os = "none")]
fn free_vectors(vectors: &[(u16, usize)]) {
    for (vector, core) in vectors {
        crate::irq::x86::free(*core, *vector as u8);
    }
}
