// xHCI host controller driver.
//
// Register offsets and bit positions are from the xHCI specification 1.2:
// section 5.3 (host controller capability registers), 5.4 (operational
// registers), 5.5 (host controller runtime registers, one interrupter block
// per interrupter at RTSOFF + 0x20 + 32 * n), 6.4.1 (TRB flags, Interrupter
// Target in bits 23:22), 6.5 (event TRB layouts), 6.6 (device slot context,
// Interrupter Target in dword 2 bits 23:16) and 4.17 (interrupters, event
// rings, IMOD).
//
// Where memory is reached. The driver takes its DMA from this trait rather than
// from `crate::dma` directly, so the host tests can run it against a byte array
// and so a board can say what its bus wants. `Kernel` is what the kernel uses:
// the shared pool, with the cache maintenance the Pi needs.
pub trait Dma {
    /// A zeroed, aligned block of DMA memory, or None when the pool is full.
    fn alloc(&mut self, size: usize, align: usize) -> Option<usize>;
    fn zero(&mut self, addr: usize, len: usize);
    fn read32(&self, addr: usize) -> u32;
    fn write32(&mut self, addr: usize, value: u32);
    fn read64(&self, addr: usize) -> u64 {
        self.read32(addr) as u64 | (self.read32(addr + 4) as u64) << 32
    }
    fn write64(&mut self, addr: usize, value: u64) {
        self.write32(addr, value as u32);
        self.write32(addr + 4, (value >> 32) as u32);
    }
    fn copy_in(&mut self, addr: usize, data: &[u8]);
    fn copy_out(&mut self, addr: usize, out: &mut [u8]);
    /// Make the stores before this call visible to the device.
    fn publish(&mut self);
}

/// The kernel's DMA pool.
///
/// On x86 (the Wyse build) every allocation here is a no-op for cache
/// maintenance: `src/dma.rs` calls `cpu::dsb_sy()`, which the x86 processor
/// layer implements as nothing, because x86 main memory is cache-coherent for
/// bus masters and the driver's register accesses are volatile MMIO writes that
/// already order against the TRB stores (`src/arch/x86_64/cache.rs`,
/// `src/arch/x86_64/cpu.rs`). On the Pi the same calls are the `dsb`s the ARM
/// cores need. Nothing here differs between the two boards.
pub struct Kernel;

/// The largest bus address a controller on this machine may be given, as the
/// narrowest `HCCPARAMS1.AC64` seen so far demands: 4 GiB for a controller that
/// reads 32-bit pointers only, and everything for one that reads 64.
///
/// It lives here rather than in the `Dma` call because the seam is a unit struct
/// with nowhere to carry it, and because it is a property of the machine: a
/// second controller that could read more does not widen what the first one can
/// be given, and the heap does not know which controller is asking. Set by
/// `Xhci::open` before it allocates a single ring, so no allocation can happen
/// against an unchecked ceiling.
///
/// This is the Wyse's problem and not the Pi's: the Pi's DMA pool is placed by
/// the board file at an address the hardware is known to reach, while the x86
/// build takes its rings out of the general heap, which on an 8 GiB 5070 can be
/// anywhere.
#[cfg(feature = "wyse")]
static DMA_LIMIT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(u64::MAX);

/// Whether this machine's rings must stay below 4 GiB, for the one line the
/// front end prints. The ceiling is the narrowest controller's, which is why it
/// is a fact about the machine rather than about one controller.
#[cfg(feature = "wyse")]
pub fn dma_narrow() -> bool {
    DMA_LIMIT.load(Ordering::Relaxed) != u64::MAX
}

/// Interrupters with an interrupt the bus layer has not served yet, one bit per
/// interrupter, shared by every controller: two controllers that happen to number
/// an interrupter alike make each other's poll run, which costs a pass and loses
/// nothing.
///
/// It lives outside the controller struct because the question it answers has to
/// be answerable without taking the lock the controller's state machine is held
/// on, and an atomic behind that lock is no use for that. The handler sets a bit
/// before it tries anything; `usb::poll` takes the whole mask.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub static WORK: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Say that interrupter `n` has an interrupt the bus layer has not seen. The
/// handler calls it before it tries for the controller, so a bit stands for "an
/// interrupt arrived", not for "an event was taken": an interrupt that found the
/// controller locked on another core is exactly the case where the next pass must
/// not be skipped. One atomic or, no lock, no allocation, no waiting.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub fn note_work(n: u8) {
    WORK.fetch_or(1u64 << (n % 64), Ordering::Relaxed);
}

/// Take the work mask. Taking rather than reading is what makes a poll that runs
/// beside an interrupt honest: the event set its bit either before the take, and
/// this pass covers it, or after, and the next one does.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub fn take_work() -> u64 {
    WORK.swap(0, Ordering::Relaxed)
}

/// RAM for a USB master's data buffers, in one call and from wherever the
/// controller in this build takes its rings: the kernel heap on a board whose
/// controllers are PCI devices, the DMA pool on the Pi.
///
/// Why this is not just `dma::alloc`: on the Wyse the pool is 2 MiB that the
/// network driver has already carved for its own rings, and a USB mass storage
/// bounce buffer of 128 KiB aligned to 64 KiB does not belong in an argument with
/// it. The heap is identity-mapped and the RAM is coherent, so what the allocator
/// returns is what the host controller must be given - and `Kernel`'s own refusal
/// above the master's DMA limit applies here too, which the pool cannot say.
#[cfg(feature = "wyse")]
pub(crate) fn buffer(size: usize, align: usize) -> Option<usize> {
    Kernel.alloc(size, align)
}

impl Dma for Kernel {
    /// Where the rings and buffers come from. The Pi boards use the DMA pool,
    /// which the kernel carves below its heap and owns outright.
    ///
    /// The Wyse build takes them from the kernel heap instead. Its pool would
    /// sit at `mmu::kernel_block() + KERNEL_SPAN`, and `kernel_block()` answers
    /// 0 for an identity-mapped kernel, so the pool would be 2 MiB at 0xC000000
    /// of ordinary RAM that `heap::add` has already handed to the allocator -
    /// two owners of one memory. Heap memory is the right answer here rather
    /// than a workaround: the identity map makes the address the allocator
    /// returns the physical address the controller must be given, and main
    /// memory is coherent, so nothing else is needed. The blocks are never
    /// freed, because the controller holds the rings for as long as it is up.
    ///
    /// Cost: `size + align` bytes out of the heap and one zeroing, once per ring
    /// at bring-up. Nothing on an interrupt or transfer path.
    #[cfg(feature = "wyse")]
    fn alloc(&mut self, size: usize, align: usize) -> Option<usize> {
        let align = align.max(16);
        let layout = core::alloc::Layout::from_size_align(size.checked_add(align)?, align).ok()?;
        let p = unsafe { alloc::alloc::alloc_zeroed(layout) };
        if p.is_null() {
            return None;
        }
        let at = (p as usize).next_multiple_of(align);
        // Refusing is the right answer rather than a retry: the heap has no idea
        // where the next page comes from, and a ring the controller can only read
        // half of is not a thing worth handing it. `Xhci::open` turns a refusal
        // seen with AC64 clear into a line that says which of the two it was.
        let limit = DMA_LIMIT.load(Ordering::Relaxed);
        if at as u64 + size as u64 > limit {
            unsafe { alloc::alloc::dealloc(p, layout) };
            return None;
        }
        Some(at)
    }

    #[cfg(not(feature = "wyse"))]
    fn alloc(&mut self, size: usize, align: usize) -> Option<usize> {
        crate::dma::alloc(size, align)
    }
    fn zero(&mut self, addr: usize, len: usize) {
        crate::dma::zero(addr, len)
    }
    fn read32(&self, addr: usize) -> u32 {
        crate::dma::read32(addr)
    }
    fn write32(&mut self, addr: usize, value: u32) {
        crate::dma::write32(addr, value)
    }
    fn read64(&self, addr: usize) -> u64 {
        crate::dma::read64(addr)
    }
    fn write64(&mut self, addr: usize, value: u64) {
        crate::dma::write64(addr, value)
    }
    fn copy_in(&mut self, addr: usize, data: &[u8]) {
        crate::dma::copy_in(addr, data)
    }
    fn copy_out(&mut self, addr: usize, out: &mut [u8]) {
        crate::dma::copy_out(addr, out)
    }
    fn publish(&mut self) {
        crate::dma::publish()
    }
}

/// How the controller sees memory: the value a TRB carries in its parameter
/// field for a CPU address. The Pi's RP1 window is at a different bus address
/// from the CPU's, so the two differ there; on a PC they are the same and the
/// offset is zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bus(pub u64);

impl Bus {
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    pub const DIRECT: Bus = Bus(0);

    #[inline]
    pub fn at(&self, addr: usize) -> u64 {
        addr as u64 + self.0
    }
}

/// One interrupter's registers, as offsets from the runtime base. xHCI 1.2
/// section 5.5: table 5-27 (IMAN, IMOD, ERSTSZ, ERSTBA, ERDP) and the 32-byte
/// stride between interrupter sets in table 5-28.
pub mod ir {
    #![cfg_attr(not(feature = "wyse"), allow(dead_code))]
    pub const STRIDE: usize = 0x20;
    pub const IMAN: usize = 0x00;
    pub const IMOD: usize = 0x04;
    pub const ERSTSZ: usize = 0x08;
    /// 64-bit, so it occupies 0x10 and 0x14.
    pub const ERSTBA: usize = 0x10;
    /// 64-bit, so it occupies 0x18 and 0x1C.
    pub const ERDP: usize = 0x18;
}

/// USBSR: port-change and host-error status, operational offset 0x20 (xHCI 1.2
/// section 5.4.3). Bit 0 is the port-status-change bit that stays set while an
/// interrupter is enabled and nobody has taken the change events yet.
#[cfg(feature = "wyse")]
pub const OP_USBSR: usize = 0x20;
#[cfg(feature = "wyse")]
pub const STS_PORT_CHANGE: u32 = 1 << 0;

/// Interrupter n's block in the runtime register space: RTSOFF + 0x20 + 32 * n
/// (xHCI 1.2 section 5.5, "Host Controller Runtime Register Space").
pub const fn interrupter(n: usize) -> usize {
    0x20 + n * ir::STRIDE
}

/// IMAN: bit 0 is the Interrupt Pending bit, which the driver writes 1 to when it
/// has emptied the event ring, and bit 1 is the Interrupt Enable bit (xHCI 1.2
/// section 5.5.2.1). The enable bit is a plain read/write, not a set-only one, so
/// an acknowledge that writes only the pending bit switches the interrupter off:
/// every write to this register that means "acknowledge" has to say which of the
/// two states it wants the enable bit left in, which is what `IMAN_ACK` and
/// `IMAN_ACK_MASKED` are for.
pub const IMAN_PENDING: u32 = 1 << 0;
pub const IMAN_INTERRUPT: u32 = 1 << 1;
/// Acknowledge, leaving the interrupter enabled.
pub const IMAN_ACK: u32 = IMAN_PENDING | IMAN_INTERRUPT;
/// Acknowledge a masked interrupter: the pending bit goes, and it stays masked.
#[cfg(feature = "wyse")]
pub const IMAN_ACK_MASKED: u32 = IMAN_PENDING;

/// USBCMD bit 2, Interrupt Event Enable (xHCI 1.2 section 5.4.1). With this and
/// an interrupter's IMAN.IE on, the controller signals through its MSI or MSI-X
/// message instead of waiting for somebody to look.
const CMD_INTERRUPT: u32 = 1 << 2;

/// IMOD: bits 15:0 are the interrupt moderation interval in microseconds and
/// bits 31:16 the interrupt moderation counter, which fires an interrupt once
/// that many events have arrived even inside the interval (xHCI 1.2 section
/// 5.5.2.2). Zero on both means every event interrupts.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub const fn imod(interval_us: u16, counter: u16) -> u32 {
    interval_us as u32 | (counter as u32) << 16
}

/// HCCPARAMS1 bit 1, AC64: the controller reads 64-bit pointers. Without it
/// every address written into a TRB, a ring base or a context pointer has to fit
/// in 32 bits (xHCI 1.2 section 5.3.4), which a machine with more than 4 GiB of
/// RAM cannot assume about its own heap.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub const HCC_AC64: u32 = 1 << 1;

/// The largest bus address a controller with this HCCPARAMS1 may be handed.
///
/// This matters on the Wyse and not at all on a 1 GiB Pi 3: the 5070 takes 4 GiB
/// or 8 GiB of RAM, the kernel's rings come from its own heap, and a heap page
/// above 4 GiB is a pointer a 32-bit-only controller reads as a truncation and
/// answers with a bad-address event, or with nothing. Refusing the controller is
/// the right answer to that, because a driver that carried on would stall every
/// transfer on the bus and say nothing.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub const fn dma_limit(hccparams1: u32) -> u64 {
    if hccparams1 & HCC_AC64 != 0 { u64::MAX } else { 1 << 32 }
}

/// Interrupt moderation for an interrupter carrying bulk traffic: one interrupt
/// per 40 us, or sooner if 8 events are waiting.
///
/// The trade-off, named: 40 us costs at most 40 us of extra latency on a bulk
/// completion (a storage read that finishes now is reported up to 40 us later,
/// about 0.1% of a 40 ms frame), and in exchange the core takes one interrupt
/// per 40 us instead of one per transfer, which on a 200 MB/s disk at 4 KiB per
/// transfer is 50 000 interrupts a second down to 25 000. The counter keeps a
/// deep queue from being delayed by the full interval. HID interrupters use
/// zero: a keystroke must not wait.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub const MODERATE_BULK: u32 = imod(40, 8);

/// A slot's events go to interrupter `slot_hash(slot) % interrupters`, so the
/// slots of one controller spread over the cores without a table: keyboard and
/// mouse on one core, storage on another, network on a third. Stable, because
/// the same slot always lands on the same interrupter, which is what lets a
/// per-slot lock be taken without knowing which core is asking.
///
/// One multiply and a shift. A linear hash keeps consecutive slot numbers (which
/// is what the controller hands out) apart modulo every count from 1 to 4, so
/// eight slots fill four interrupters instead of piling onto two.
pub const fn slot_hash(slot: u8) -> u32 {
    (slot as u32).wrapping_mul(0x9E37_79B1) >> 8
}

/// The interrupter a slot's transfer events are routed to. Interrupter 0 is
/// left to command completions and port status changes.
pub const fn slot_interrupter(slot: u8, interrupters: u8) -> u8 {
    if interrupters <= 1 { 0 } else { 1 + (slot_hash(slot) % (interrupters as u32 - 1)) as u8 }
}

/// Interrupters to use: one per core, no more than the controller has
/// (HCSPARAMS1.MaxIntrs, xHCI 1.2 section 5.3.2), no more than the MSI-X table
/// has entries, and never zero.
pub const fn interrupter_count(max_intrs: u8, table: usize, cores: usize) -> u8 {
    let n = max_intrs as usize;
    let n = if table < n { table } else { n };
    let n = if cores < n { cores } else { n };
    if n == 0 { 1 } else { n as u8 }
}

/// The Interrupter Field of a Transfer or Command TRB, which is the third dword's
/// bits 31:22 - the same field, at the same place, in the slot context's third
/// dword (xHCI 1.2 section 6.4.1 and tables 6-11 through 6-14; table 6-3). Note
/// which dword: it is the one that carries the transfer buffer length, not the one
/// that carries the type and the flags. The controller takes the target for the
/// completion event from here, and a device's transfers on a controller with more
/// than one interrupter follow it.
pub const fn trb_interrupter(status: u32, target: u8) -> u32 {
    status & !(0x3FF << 22) | (target as u32 & 0x3FF) << 22
}

/// The same field in the slot context's dword 2, where bits 15:0 hold the hub's
/// transaction translator address and port, and bits 27:16 the hub's think time.
pub const fn slot_context_interrupter(d2: u32, target: u8) -> u32 {
    d2 & !(0x3FF << 22) | (target as u32 & 0x3FF) << 22
}

// In the kernel `super` is the `usb` module. The host tests mount this file as a
// module of its own, where `super` is the crate root, and put the same names
// there (see the test crate's `lib.rs`).
use super::rootwatch::{self, Action};
use super::{
    Data, DeviceInfo, EpKind, Endpoint, Error, Host, HubParams, MAX_DEVICES, MAX_ENDPOINTS, Poll, RootPort, Setup, Speed,
};
use core::sync::atomic::Ordering;

use crate::timer;
use alloc::collections::VecDeque;
#[cfg(feature = "wyse")]
use alloc::string::String;

const PIPES: usize = 16;
const EVENT_TRBS: usize = 256;
const COMMAND_TRBS: usize = 64;
const EP0_TRBS: usize = 32;
const PIPE_TRBS: usize = 16;
const CONTROL_BUF: usize = 1024;
const PIPE_BUF: usize = 1024;
const TRB: usize = 16;
const TD_TRBS: usize = 4;
const TRB_SPAN: usize = 64 << 10;
const BULK_AVG_TRB: u32 = 3072;
const ISO_TRBS: usize = 512;
const ISO_BUF: usize = 64 << 10;
const ISO_SPARE: usize = 4;
const FB_QUEUE: usize = 8;
const FB_SLOT: usize = 64;

const CAP_HCSPARAMS1: usize = 0x04; // MaxIntrs in bits 15:8, xHCI 1.2 section 5.3.2
const CAP_HCSPARAMS2: usize = 0x08;
const CAP_HCCPARAMS1: usize = 0x10;
const CAP_DBOFF: usize = 0x14;
const CAP_RTSOFF: usize = 0x18;

const OP_USBCMD: usize = 0x00; // xHCI 1.2 section 5.4.1
const HCSPARAMS1_MAX_INTRS: u32 = 0xFF << 8;
const OP_USBSTS: usize = 0x04;
const OP_PAGESIZE: usize = 0x08;
const OP_CRCR: usize = 0x18;
const OP_DCBAAP: usize = 0x30;
const OP_CONFIG: usize = 0x38;
const OP_PORTSC: usize = 0x400;

// xHCI 1.2 section 5.4.1, Linux's `USBCMD_RUNSTOP`/`USBCMD_HCRST` and QEMU's
// model all agree: bit 0 is Run/Stop, bit 1 the reset request, bit 2 the global
// interrupt enable. Swapping the first two is a quiet failure in both
// directions - the "reset" below then starts the controller, and the "start" at
// the end of open resets one that was just configured, so the ports still
// answer doorbells and the event rings never get a message.
const CMD_RUN: u32 = 1 << 0;
const CMD_RESET: u32 = 1 << 1;
const STS_HALTED: u32 = 1 << 0;
const STS_NOT_READY: u32 = 1 << 11;

const ERDP_BUSY: u64 = 1 << 3;
/// Interrupters this driver keeps: one per core of the 5070.
pub const MAX_INTERRUPTERS: usize = 4;
const INTERRUPTER_TRBS: usize = EVENT_TRBS / MAX_INTERRUPTERS;

const PORT_CCS: u32 = 1 << 0;
const PORT_PED: u32 = 1 << 1;
const PORT_PR: u32 = 1 << 4;
const PORT_PP: u32 = 1 << 9;
const PORT_CSC: u32 = 1 << 17;
const PORT_PRC: u32 = 1 << 21;
const PORT_CHANGES: u32 = 0x7F << 17;
const PORT_KEEP: u32 = PORT_PP | (3 << 14) | (7 << 25);
const PORT_WRC: u32 = 1 << 19;
const PORT_WPR: u32 = 1 << 31;
const PORTPMSC: usize = 4;
const PM_U1_U2_FLA: u32 = 0x1_FFFF;
const DWC3_GCTL: usize = 0xC110;
const DWC3_GUCTL1: usize = 0xC11C;
const DWC3_GSNPSID: usize = 0xC120;
const DWC3_GUSB2PHYCFG: usize = 0xC200;
const DWC3_GUSB3PIPECTL: usize = 0xC2C0;
#[cfg(feature = "pi5")]
const PIPE_DISRXDETINP3: u32 = 1 << 28;
#[cfg(feature = "pi5")]
const GUCTL1_PARKMODE_OFF: u32 = 7 << 15;

const TRB_NORMAL: u32 = 1;
const TRB_ISOCH: u32 = 5;
const TRB_SETUP: u32 = 2;
const TRB_DATA: u32 = 3;
const TRB_STATUS: u32 = 4;
const TRB_LINK: u32 = 6;
const TRB_ENABLE_SLOT: u32 = 9;
const TRB_DISABLE_SLOT: u32 = 10;
const TRB_ADDRESS_DEVICE: u32 = 11;
const TRB_CONFIGURE_ENDPOINT: u32 = 12;
const TRB_EVALUATE_CONTEXT: u32 = 13;
const TRB_RESET_ENDPOINT: u32 = 14;
const TRB_STOP_ENDPOINT: u32 = 15;
const TRB_SET_DEQUEUE: u32 = 16;
const TRB_NOOP_COMMAND: u32 = 23;
const EVENT_TRANSFER: u32 = 32;
const EVENT_COMMAND: u32 = 33;
const EVENT_PORT: u32 = 34;

const TRB_CYCLE: u32 = 1 << 0;
const TRB_TOGGLE: u32 = 1 << 1;
const TRB_ISP: u32 = 1 << 2;
const TRB_CHAIN: u32 = 1 << 4;
const TRB_IOC: u32 = 1 << 5;
const TRB_IDT: u32 = 1 << 6;
const TRB_IN: u32 = 1 << 16;
const TRB_SIA: u32 = 1 << 31;

const CODE_SUCCESS: u8 = 1;
const CODE_STALL: u8 = 6;
const CODE_SHORT: u8 = 13;
const CODE_RING_UNDERRUN: u8 = 14;
const CODE_RING_OVERRUN: u8 = 15;
const CODE_MISSED_SERVICE: u8 = 23;
const CODE_STOPPED: u8 = 26;
const CODE_STOPPED_SHORT: u8 = 28;

const EP_ISOCH_OUT: u32 = 1;
const EP_ISOCH_IN: u32 = 5;
const EP_BULK_OUT: u32 = 2;
const EP_CONTROL: u32 = 4;
const EP_BULK_IN: u32 = 6;
const EP_INTERRUPT_IN: u32 = 7;

const COMMAND_TIMEOUT_US: u64 = 2_000_000;
/// A control transfer's deadline. On a board whose controller interrupts, the
/// completion is already on the ring by the time this is reached and the wait
/// finds it on the first pass, so what this really bounds is how long a device
/// that answers nothing can hold the core that is enumerating it - which during
/// the boot scan is the boot core. A hundred milliseconds is twenty times the
/// command timeout the USB spec allows a device (USB 2.0 section 9.2.6) and a
/// third of what the scan is given; anything slower than that is not answering,
/// and `Bus` frees it and tries the port again from the run loop. The Pi keeps the
/// second it has always had: its class requests go to audio devices that answer
/// them slowly, and none of them sits on a boot path.
#[cfg(feature = "wyse")]
const CONTROL_TIMEOUT_US: u64 = 100_000;
#[cfg(not(feature = "wyse"))]
const CONTROL_TIMEOUT_US: u64 = 1_000_000;
const POLL_INTERVAL_US: u64 = 4_000;

/// How often a controller whose interrupts are live is looked at with no event
/// to prompt it: the net under a lost interrupt. Longer and a swallowed message
/// looks like a dead keyboard; shorter and the wake load creeps back toward the
/// polled cadence the interrupt path exists to replace.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
const SAFETY_POLL_US: u64 = 250_000;

#[derive(Clone, Copy)]
struct Ring {
    base: usize,
    trbs: usize,
    enqueue: usize,
    cycle: bool,
}

impl Ring {
    const EMPTY: Self = Self { base: 0, trbs: 0, enqueue: 0, cycle: true };

    fn alloc(trbs: usize, bus: Bus, dma: &mut dyn Dma) -> Option<Self> {
        let bytes = trbs * TRB;
        let mut ring = Self { base: dma.alloc(bytes, bytes)?, trbs, enqueue: 0, cycle: true };
        ring.reset(bus, dma);
        Some(ring)
    }

    fn reset(&mut self, bus: Bus, dma: &mut dyn Dma) {
        dma.zero(self.base, self.trbs * TRB);
        let link = self.base + (self.trbs - 1) * TRB;
        dma.write64(link, bus.at(self.base));
        dma.write32(link + 12, TRB_LINK << 10 | TRB_TOGGLE);
        self.enqueue = 0;
        self.cycle = true;
    }

    fn push(&mut self, param: u64, status: u32, control: u32, dma: &mut dyn Dma) -> usize {
        let at = self.base + self.enqueue * TRB;
        dma.write64(at, param);
        dma.write32(at + 8, status);
        dma.publish();
        dma.write32(at + 12, control | self.cycle as u32);
        self.enqueue += 1;
        if self.enqueue == self.trbs - 1 {
            let link = self.base + self.enqueue * TRB;
            let control = (dma.read32(link + 12) & !(TRB_CYCLE | TRB_CHAIN)) | (control & TRB_CHAIN);
            dma.publish();
            dma.write32(link + 12, control | self.cycle as u32);
            self.cycle = !self.cycle;
            self.enqueue = 0;
        }
        at
    }

    fn dequeue(&self, bus: Bus) -> u64 {
        bus.at(self.base + self.enqueue * TRB) | self.cycle as u64
    }
}

#[derive(Clone, Copy)]
struct Event {
    param: u64,
    status: u32,
    control: u32,
}

impl Event {
    fn kind(&self) -> u32 {
        (self.control >> 10) & 0x3F
    }
    fn code(&self) -> u8 {
        (self.status >> 24) as u8
    }
    fn residual(&self) -> usize {
        (self.status & 0xFF_FFFF) as usize
    }
    fn slot(&self) -> u8 {
        (self.control >> 24) as u8
    }
    fn endpoint(&self) -> u8 {
        ((self.control >> 16) & 0x1F) as u8
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PipeState {
    Idle,
    Pending,
    Done(u8, usize),
}

#[derive(Clone, Copy)]
struct Pipe {
    used: bool,
    kind: EpKind,
    slot: u8,
    dci: u8,
    ring: Ring,
    buf: usize,
    len: usize,
    ctx: [u32; 3],
    td: [u64; TD_TRBS],
    ends: [u32; TD_TRBS],
    trbs: u8,
    state: PipeState,
    /// Report taken out of the DMA buffer by the completion, and how much of it
    /// is report. An endpoint that polls has to be back on the bus the moment its
    /// report is safe, because the device keeps one report only and the next one -
    /// the key release - overwrites nothing if the driver has not asked for it.
    /// One transfer buffer and one outstanding descriptor, which is what an
    /// endpoint that polls gets: measured against the emulator's keyboard, a
    /// second token on the ring brings back a second copy of the state the device
    /// is in - it reports its state on every token, not an event queue - and the
    /// pair can come back the wrong way round, which the input layer reads as a
    /// key pressed, let go and pressed again. The window a second token was to
    /// close is closed at the completion instead, which re-arms the endpoint as it
    /// copies the report out. See `complete_input`.
    stash: [u8; STASH * STASH_DEPTH],
    /// Report waiting in each stash slot, `NOTHING` when the slot is empty.
    stashed: [u32; STASH_DEPTH],
    /// Stash slot the next report goes into, and how many hold a report. Two
    /// because a key press and its release arrive tens of microseconds apart and
    /// a one-place stash lets the release overwrite the press unread, which leaves
    /// the key held down in the input layer and repeating.
    stash_head: u8,
    stash_count: u8,
}

/// Longest report the completion copies out itself. Keyboard, mouse and hub
/// status are 8 bytes or less; anything longer keeps the old path.
const STASH: usize = 64;
/// Reports a polled endpoint holds ready for the reader. Four, because a device
/// that is being typed on answers a press and a release forty microseconds
/// apart and a full stash means the endpoint stays off the bus until the reader
/// comes back, which is how a key gets thrown away.
const STASH_DEPTH: usize = 4;

/// The place in the queue of the report `nth` after the oldest. With `nth` the
/// number held it is where the next one goes: behind the newest, or over the
/// oldest when the queue is full.
pub const fn stash_slot(head: u8, nth: u8) -> usize {
    (head as usize + nth as usize) % STASH_DEPTH
}
/// `stashed` with nothing in the stash.
const NOTHING: u32 = u32::MAX;

impl Pipe {
    fn finish(&mut self, event: &Event) {
        let n = self.trbs as usize;
        let Some(i) = self.td[..n].iter().position(|&t| t == event.param) else { return };
        let code = event.code();
        if code == CODE_SUCCESS && i + 1 < n {
            return;
        }
        let start = if i == 0 { 0 } else { self.ends[i - 1] as usize };
        let len = self.ends[i] as usize - start;
        self.state = PipeState::Done(code, start + len.saturating_sub(event.residual()));
    }
}

struct Iso {
    pipe: usize,
    ring: Ring,
    buf: usize,
    head: usize,
    flight: VecDeque<(u64, usize, usize)>,
    underruns: u32,
    missed: u32,
    errors: u32,
    ioc_every: usize,
    sent: usize,
}

struct Feedback {
    pipe: usize,
    value: [u8; 4],
    len: usize,
    count: u32,
    done: usize,
    running: bool,
}

impl Iso {
    fn used(&self) -> usize {
        match (self.flight.front(), self.flight.back()) {
            (Some(&(_, first, _)), Some(&(_, last, len))) => {
                let end = last + len;
                if end >= first { end - first } else { ISO_BUF - first + end }
            }
            _ => 0,
        }
    }

    fn room(&self, mps: usize) -> usize {
        let trbs = (ISO_TRBS - 1).saturating_sub(self.flight.len() + ISO_SPARE);
        let bytes = ISO_BUF.saturating_sub(self.used() + 2 * mps.max(1));
        trbs.min(bytes / mps.max(1))
    }

    fn place(&mut self, len: usize) -> usize {
        let at = if self.head + len > ISO_BUF { 0 } else { self.head };
        self.head = at + len;
        at
    }

    fn complete(&mut self, event: &Event) {
        let code = event.code();
        match code {
            CODE_RING_UNDERRUN => {
                self.underruns += 1;
                return;
            }
            CODE_MISSED_SERVICE => self.missed += 1,
            CODE_SUCCESS | CODE_SHORT | CODE_STOPPED..=CODE_STOPPED_SHORT => {}
            _ => self.errors += 1,
        }
        if let Some(i) = self.flight.iter().position(|t| t.0 == event.param) {
            self.flight.drain(..=i);
        }
        if self.flight.is_empty() {
            self.head = 0;
        }
    }
}

#[derive(Clone, Copy)]
struct Slot {
    id: u8,
    context: usize,
    ep0: Ring,
    entries: u8,
    hub: Option<HubParams>,
    /// The interrupter this slot's transfers report to, chosen by slot number.
    interrupter: u8,
}

/// One interrupter's event ring: its own TRB array, its own Event Ring Segment
/// Table and its own dequeue pointer. xHCI 1.2 section 4.17 gives every
/// interrupter its own ring; section 5.5.2 says where its registers live.
#[derive(Clone, Copy)]
struct Interrupter {
    ring: usize,
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    erst: usize,
    index: usize,
    cycle: bool,
}

impl Interrupter {
    const EMPTY: Self = Self { ring: 0, erst: 0, index: 0, cycle: true };
}

pub struct Xhci {
    op: usize,
    rt: usize,
    db: usize,
    bus: Bus,
    ports: u8,
    max_slots: u8,
    ctx: usize,
    dcbaa: usize,
    commands: Ring,
    interrupters: [Interrupter; MAX_INTERRUPTERS],
    /// Interrupters in use: min(MaxIntrs, MSI-X table entries, cores).
    intr_count: u8,
    input: usize,
    control_buf: usize,
    slots: [Slot; MAX_DEVICES],
    pipes: [Pipe; PIPES],
    port_event: bool,
    /// Whether this controller's messages are live: cached by
    /// `enable_interrupts` rather than read back, because the two places that ask
    /// are a poll's idle return and the deadline it hands the shell, and neither
    /// should pay a posted read of uncached MMIO to find out that nothing
    /// happened.
    interrupt_live: bool,
    /// HCCPARAMS1 as read at bring-up. Only AC64 (bit 1) is acted on: it says
    /// whether the addresses below may be anywhere in memory or only in the low
    /// 4 GiB, and `usb io` prints it because it is the first thing to look at
    /// when a controller accepts a driver and then answers nothing.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    hccparams1: u32,
    /// Reports that arrived with the queue full, and so pushed the oldest one out.
    /// A number that only grows under load or under a fast typist.
    stash_full: u64,
    /// The MSI-X table as the controller has it, handed over by the front end at
    /// bring-up. See `set_vector_table`, which says why it is kept rather than
    /// printed.
    #[cfg(feature = "wyse")]
    vectors: alloc::string::String,
    /// Transfer events taken for endpoints that poll (HID, hub status). The
    /// interrupt handler compares this before and after it drains a ring, which
    /// is how it knows the event is something the bus layer must act on now
    /// rather than something bulk that can wait for the next poll.
    input_events: u64,
    usb3: u32,
    watch: [rootwatch::Port; 32],
    /// Root ports with an asynchronous reset in flight. While the bit stands,
    /// the port's change bits are left for the pass that finishes the reset:
    /// a scan read in between would otherwise clear PRC and lose the
    /// completion to the timeout.
    reset_pending: u32,
    /// Asynchronous set-up completions, by device index: whether a control
    /// transfer or a command is in flight for the device, the bus addresses
    /// the answer's TRBs carry, and the recorded answer itself.
    ctl_wait: [bool; MAX_DEVICES],
    ctl_status: [u64; MAX_DEVICES],
    ctl_data: [u64; MAX_DEVICES],
    ctl_setup: [u64; MAX_DEVICES],
    ctl_len: [usize; MAX_DEVICES],
    ctl_actual: [usize; MAX_DEVICES],
    ctl_code: [u8; MAX_DEVICES],
    ctl_done: [bool; MAX_DEVICES],
    /// DMA buffer of device `i`'s own set-up control answers: setup_bufs +
    /// i * CONTROL_BUF.
    setup_bufs: usize,
    cmd_wait: [bool; MAX_DEVICES],
    cmd_param: [u64; MAX_DEVICES],
    cmd_code: [u8; MAX_DEVICES],
    cmd_slot: [u8; MAX_DEVICES],
    cmd_done: [bool; MAX_DEVICES],
    iso: Option<Iso>,
    iso_mem: Option<(Ring, usize)>,
    feedback: Option<Feedback>,
    dma: Kernel,
}

fn wait(timeout_us: u64, mut done: impl FnMut() -> bool) -> bool {
    let deadline = timer::deadline_us(timeout_us);
    loop {
        if done() {
            return true;
        }
        if timer::now() > deadline {
            return false;
        }
        core::hint::spin_loop();
    }
}

fn speed_id(speed: Speed) -> u32 {
    match speed {
        Speed::Full => 1,
        Speed::Low => 2,
        Speed::High => 3,
        Speed::Super => 4,
    }
}

/// The port's own idea of its speed, from the Port Speed field of PORTSC
/// (xHCI 1.2 section 7.4.4). One reading for the synchronous reset and the
/// asynchronous one, so the two cannot drift apart. A speed the spec does
/// not name is the protocol error the synchronous reset always gave.
fn speed_from_portsc(sc: u32) -> Result<Speed, Error> {
    match (sc >> 10) & 0xF {
        1 => Ok(Speed::Full),
        2 => Ok(Speed::Low),
        3 => Ok(Speed::High),
        4 | 5 => Ok(Speed::Super),
        _ => Err(Error::Protocol),
    }
}

fn interval(speed: Speed, b_interval: u8) -> u32 {
    match speed {
        Speed::Low | Speed::Full => {
            let microframes = b_interval.max(1) as u32 * 8;
            (31 - microframes.leading_zeros()).clamp(3, 10)
        }
        Speed::High | Speed::Super => b_interval.clamp(1, 16) as u32 - 1,
    }
}

fn iso_interval(speed: Speed, b_interval: u8) -> u32 {
    match speed {
        Speed::Low | Speed::Full => b_interval.clamp(1, 16) as u32 + 2,
        Speed::High | Speed::Super => b_interval.clamp(1, 16) as u32 - 1,
    }
}

impl Xhci {
    /// Bring up the controller whose registers are at CPU address `base`, with
    /// `bus` saying how it sees memory and `dma` where its rings come from.
    ///
    /// The Pi paths use `Bus::DIRECT`/`Bus::new(offset)` and `Kernel`; a PCI
    /// front end on x86 uses `Bus::DIRECT` too, because the identity map puts
    /// the BAR and the DMA pool at their own physical addresses.
    ///
    /// Interrupts are configured but not enabled here: `program_interrupters`
    /// sets the per-interrupter moderation, and the front end that owns the
    /// MSI-X table switches the messages on.
    pub fn open(base: usize, bus: Bus, dma: Kernel, intr_limit: usize) -> Result<Self, &'static str> {
        if crate::exception::probe_faults(base as u64, false) {
            return Err("xHCI registers do not answer");
        }
        let mut io = dma;
        let cap0 = io.read32(base);
        let caplength = (cap0 & 0xFF) as usize;
        let version = cap0 >> 16;
        if !(0x20..=0x80).contains(&caplength) || !(0x0090..=0x0200).contains(&version) {
            return Err("no xHCI registers at the expected address");
        }
        let hcs1 = io.read32(base + CAP_HCSPARAMS1);
        let hcs2 = io.read32(base + CAP_HCSPARAMS2);
        let hcc1 = io.read32(base + CAP_HCCPARAMS1);
        // Before anything is allocated, so a controller that can read only the
        // low 4 GiB never sees a ring the allocator put above it. Once 32-bit,
        // always 32-bit for the machine's other controllers: the ceiling is the
        // narrowest one, and a controller that could read more will not be given
        // an address it cannot read.
        #[cfg(feature = "wyse")]
        {
            let limit = dma_limit(hcc1);
            // Narrow it, never widen it: a machine with one 32-bit controller and
            // one 64-bit one must keep both sets of rings low, and the order the
            // drivers come up must not decide which ceiling wins.
            let mut current = DMA_LIMIT.load(Ordering::Relaxed);
            while limit < current {
                match DMA_LIMIT.compare_exchange(current, limit, Ordering::Relaxed, Ordering::Relaxed) {
                    Ok(_) => break,
                    Err(seen) => current = seen,
                }
            }
        }
        // The width is said in the front end's one summary line and in `usb io`,
        // not on a line of its own: 102 characters of serial at 86.8 us each is
        // 9 ms of boot, and a controller that is 32-bit only has not yet done
        // anything worth a line.
        let op = base + caplength;
        let rt = base + (io.read32(base + CAP_RTSOFF) & !0x1F) as usize;
        let db = base + (io.read32(base + CAP_DBOFF) & !0x3) as usize;
        let ports = (hcs1 >> 24) as u8;
        let max_slots = ((hcs1 & 0xFF) as usize).min(MAX_DEVICES) as u8;
        let ctx = if hcc1 & (1 << 2) != 0 { 64 } else { 32 };
        let scratchpads = (((hcs2 >> 21) & 0x1F) << 5 | (hcs2 >> 27)) as usize;
        let intr_count = interrupter_count(((hcs1 & HCSPARAMS1_MAX_INTRS) >> 8) as u8, intr_limit, MAX_INTERRUPTERS);

        legacy_handoff(base, hcc1, &mut io);
        let (usb2, usb3) = protocols(base, hcc1, &mut io);

        if !wait(1_000_000, || io.read32(op + OP_USBSTS) & STS_NOT_READY == 0) {
            return Err("controller not ready");
        }
        if io.read32(op + OP_USBSTS) & STS_HALTED == 0 {
            io.write32(op + OP_USBCMD, io.read32(op + OP_USBCMD) & !CMD_RUN);
            if !wait(100_000, || io.read32(op + OP_USBSTS) & STS_HALTED != 0) {
                return Err("controller did not halt");
            }
        }
        io.write32(op + OP_USBCMD, CMD_RESET);
        timer::delay_ms(1);
        #[cfg(feature = "pi5")]
        if matches!(io.read32(base + DWC3_GSNPSID) >> 16, 0x5533 | 0x3331 | 0x3332) {
            io.write32(base + DWC3_GUSB3PIPECTL, io.read32(base + DWC3_GUSB3PIPECTL) | PIPE_DISRXDETINP3);
            io.write32(base + DWC3_GUCTL1, io.read32(base + DWC3_GUCTL1) | GUCTL1_PARKMODE_OFF);
        }
        if !wait(1_000_000, || {
            io.read32(op + OP_USBCMD) & CMD_RESET == 0 && io.read32(op + OP_USBSTS) & STS_NOT_READY == 0
        }) {
            return Err("controller reset timed out");
        }

        let page = 4096 << (io.read32(op + OP_PAGESIZE) & 0xFFFF).trailing_zeros().min(4);
        let nomem = "out of DMA memory";
        let dcbaa = io.alloc(2048, 2048).ok_or(nomem)?;
        if scratchpads > 0 {
            let array = io.alloc(scratchpads * 8, 64).ok_or(nomem)?;
            for i in 0..scratchpads {
                let buf = io.alloc(page, page).ok_or(nomem)?;
                io.write64(array + i * 8, bus.at(buf));
            }
            io.write64(dcbaa, bus.at(array));
        }
        let commands = Ring::alloc(COMMAND_TRBS, bus, &mut io).ok_or(nomem)?;
        let mut interrupters = [Interrupter::EMPTY; MAX_INTERRUPTERS];
        for (n, intr) in interrupters.iter_mut().take(intr_count as usize).enumerate() {
            let ring = io.alloc(INTERRUPTER_TRBS * TRB, INTERRUPTER_TRBS * TRB).ok_or(nomem)?;
            let erst = io.alloc(64, 64).ok_or(nomem)?;
            io.write64(erst, bus.at(ring));
            io.write32(erst + 8, INTERRUPTER_TRBS as u32);
            // One segment, and `ERSTSZ` counts segments, not transfer
            // descriptors: the depth lives in the ERST entry at `erst + 8`. A
            // bigger number here makes the controller walk off the end of the
            // table into whatever the allocator handed out next, and its next
            // No-Op command stops coming back.
            io.write32(rt + interrupter(n) + ir::ERSTSZ, 1);
            io.write64(rt + interrupter(n) + ir::ERDP, bus.at(ring));
            io.write64(rt + interrupter(n) + ir::ERSTBA, bus.at(erst));
            io.write32(rt + interrupter(n) + ir::IMAN, IMAN_INTERRUPT);
            *intr = Interrupter { ring, erst, index: 0, cycle: true };
        }
        let input = io.alloc(ctx * 33, 4096).ok_or(nomem)?;
        let control_buf = io.alloc(CONTROL_BUF, CONTROL_BUF).ok_or(nomem)?;
        // One control buffer per device slot for the asynchronous set-up: two
        // devices' descriptor answers in flight at once must not land in the
        // same memory, or the second clobbers the first before the bus layer
        // copies it out. The synchronous path keeps the shared one it always
        // had.
        let setup_bufs = io.alloc(CONTROL_BUF * MAX_DEVICES, CONTROL_BUF).ok_or(nomem)?;
        let mut slots = [Slot { id: 0, context: 0, ep0: Ring::EMPTY, entries: 1, hub: None, interrupter: 0 }; MAX_DEVICES];
        for s in slots.iter_mut() {
            s.context = io.alloc(ctx * 32, 2048).ok_or(nomem)?;
            s.ep0 = Ring::alloc(EP0_TRBS, bus, &mut io).ok_or(nomem)?;
        }
        let mut pipes = [Pipe {
            used: false,
            kind: EpKind::Interrupt,
            slot: 0,
            dci: 0,
            ring: Ring::EMPTY,
            buf: 0,
            len: 0,
            ctx: [0; 3],
            td: [0; TD_TRBS],
            ends: [0; TD_TRBS],
            trbs: 0,
            state: PipeState::Idle,
            stash: [0; STASH * STASH_DEPTH],
            stashed: [NOTHING; STASH_DEPTH],
            stash_head: 0,
            stash_count: 0,
        }; PIPES];
        for p in pipes.iter_mut() {
            p.ring = Ring::alloc(PIPE_TRBS, bus, &mut io).ok_or(nomem)?;
            p.buf = io.alloc(PIPE_BUF, PIPE_BUF).ok_or(nomem)?;
        }

        io.publish();
        io.write32(op + OP_CONFIG, max_slots as u32);
        io.write64(op + OP_DCBAAP, bus.at(dcbaa));
        io.write64(op + OP_CRCR, bus.at(commands.base) | 1);
        io.write32(op + OP_USBCMD, CMD_RUN);
        if !wait(100_000, || io.read32(op + OP_USBSTS) & STS_HALTED == 0) {
            return Err("controller did not start");
        }

        let mut hc = Self {
            op,
            rt,
            db,
            bus,
            ports,
            max_slots,
            ctx,
            dcbaa,
            commands,
            interrupters,
            intr_count,
            input,
            control_buf,
            slots,
            pipes,
            port_event: false,
            interrupt_live: false,
            hccparams1: hcc1,
            #[cfg(feature = "wyse")]
            vectors: alloc::string::String::new(),
            stash_full: 0,
            input_events: 0,
            usb3,
            watch: [rootwatch::Port::default(); 32],
            reset_pending: 0,
            setup_bufs,
            ctl_wait: [false; MAX_DEVICES],
            ctl_status: [0; MAX_DEVICES],
            ctl_data: [0; MAX_DEVICES],
            ctl_setup: [0; MAX_DEVICES],
            ctl_len: [0; MAX_DEVICES],
            ctl_actual: [0; MAX_DEVICES],
            ctl_code: [0; MAX_DEVICES],
            ctl_done: [false; MAX_DEVICES],
            cmd_wait: [false; MAX_DEVICES],
            cmd_param: [0; MAX_DEVICES],
            cmd_code: [0; MAX_DEVICES],
            cmd_slot: [0; MAX_DEVICES],
            cmd_done: [false; MAX_DEVICES],
            iso: None,
            iso_mem: None,
            feedback: None,
            dma: io,
        };
        if hc.command(0, TRB_NOOP_COMMAND << 10).is_err() {
            hc.dma.write32(op + OP_USBCMD, 0);
            return Err("no answer to a No-Op command: DMA does not reach memory");
        }
        for port in 1..=ports {
            let reg = hc.portsc(port);
            let sc = hc.dma.read32(reg);
            if sc & PORT_PP == 0 {
                hc.dma.write32(reg, (sc & PORT_KEEP) | PORT_PP);
            }
            let pm = hc.dma.read32(reg + PORTPMSC);
            if usb3 & (1 << port.min(31)) != 0 && pm & PM_U1_U2_FLA != 0 {
                hc.dma.write32(reg + PORTPMSC, pm & !PM_U1_U2_FLA);
                crate::println!("usb: port {port}: U1/U2 link power management was on (portpmsc {pm:08x}); turned it off");
            }
        }
        timer::delay_ms(20);
        let mut line = alloc::format!(
            "usb: xHCI at {base:#x}: {ports} ports, USB 2 on {}, USB 3 on {}, port power switching {}, {intr_count} interrupter(s)",
            port_list(usb2),
            port_list(usb3),
            if hcc1 & (1 << 3) != 0 { "yes" } else { "no" }
        );
        // DWC3's ID register is a Synopsys one at 0xC120, past the end of a
        // 16 KiB xHCI BAR (QEMU's qemu-xhci) and vendor space on Intel: read
        // it only where the controller is a DWC3, as the reset quirk does.
        let id = if cfg!(feature = "pi5") { hc.dma.read32(base + DWC3_GSNPSID) } else { 0 };
        if matches!(id >> 16, 0x5533 | 0x3331 | 0x3332) {
            line += &alloc::format!(
                ", DWC3 {id:08x} GCTL {:08x} GUCTL1 {:08x} PHY2 {:08x} PIPE3 {:08x}",
                hc.dma.read32(base + DWC3_GCTL),
                hc.dma.read32(base + DWC3_GUCTL1),
                hc.dma.read32(base + DWC3_GUSB2PHYCFG),
                hc.dma.read32(base + DWC3_GUSB3PIPECTL)
            );
        }
        // The same arithmetic as above: this line is 113 characters, and on the
        // Wyse the whole of it is a fact about the machine rather than about this
        // boot, so it goes where the reader of `usb` will find it and the two
        // numbers that decide whether the controller can work at all - how many
        // ports, how wide an address - go in the front end's one line. The Pi's
        // boot log keeps it exactly as it was, because nothing there pays for a
        // 16550 at 115200.
        if cfg!(not(feature = "wyse")) {
            crate::println!("{line}");
        }
        #[cfg(feature = "wyse")]
        {
            let _ = &line;
        }
        Ok(hc)
    }

    /// The Pi's constructor: no bus offset, the kernel's DMA pool, one
    /// interrupter. The front ends that want more interrupters call `open`.
    pub fn new(base: usize, offset: u64) -> Result<Self, &'static str> {
        Self::open(base, Bus(offset), Kernel, 1)
    }

    /// The MSI-X table as the controller has it, for `usb`. Bring-up reads the
    /// table back to tell "the message was never written" from "it was written and
    /// nothing delivered it", and that distinction is worth the read; five lines
    /// of boot log it is not, at 86.8 us a character on the box.
    #[cfg(feature = "wyse")]
    pub fn set_vector_table(&mut self, table: alloc::string::String) {
        self.vectors = table;
    }

    /// Interrupters in use.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    pub fn interrupters(&self) -> u8 {
        self.intr_count
    }

    /// Use `n` interrupters, no more. The rings of the interrupters this drops
    /// stay allocated and idle: the controller has them, the driver routes no
    /// slot to them, and a slot context's Interrupter Target is only ever
    /// written from `slot_interrupter`, so a smaller count cannot point a device
    /// at a ring nobody drains. One interrupter is what a function with MSI and
    /// no MSI-X gets, because one message carries every source.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    pub fn limit_interrupters(&mut self, n: u8) {
        if n != 0 && n < self.intr_count {
            self.intr_count = n;
        }
    }

    /// Clear IMOD on every interrupter (xHCI 1.2 section 5.5.2.2), so each event
    /// answers with a message.
    ///
    /// Batching looked free here and was not. Every ring that can carry a polled
    /// endpoint has to answer at once, and which ring that is is not known when
    /// the rings are set up: the slots hash across them, and a device that polls
    /// can land on any of them. The per-device override that tried to fix it up
    /// afterwards left the other rings batched, and on QEMU's xHCI a batched ring
    /// lost keyboard reports often enough that a typed command came back with
    /// characters missing and the last key held down; with IMOD zero on all four
    /// rings the same command came back exact. The cost of the unbatched rings is
    /// one message per event - on this controller an event is a transfer
    /// completion, so a bulk read of a megabyte is 128 messages, each handled on
    /// the core its vector names. A ring later proved to carry nothing but bulk
    /// can still be batched with `set_moderation`, and that is the way to win the
    /// traffic back.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    pub fn program_interrupters(&mut self) {
        // Every ring the front end took a message for gets its own moderation,
        // because the slots hash across them: a ring that is never programmed
        // still receives its slots' events, and moderates them at whatever the
        // reset left there. Wyse only: `xhci_pci` is the Wyse's PCI front end and
        // does not exist in the Pi builds (the ungated reference broke
        // `make BOARD=pi5`).
        for n in 0..self.intr_count as usize {
            self.set_moderation(n as u8, 0);
        }
    }

    /// IMOD for one interrupter, from `imod`.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    pub fn set_moderation(&mut self, n: u8, value: u32) {
        if n < self.intr_count {
            self.dma.write32(self.rt + interrupter(n as usize) + ir::IMOD, value);
        }
    }

    /// Stop the controller.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    pub fn halt(&mut self) {
        self.dma.write32(self.op + OP_USBCMD, 0);
    }

    /// Switch the controller's own interrupt output on (USBCMD bit 2, xHCI 1.2
    /// section 5.4.1). Every interrupter already has IMAN.IE set by `open`, so
    /// this one bit is what turns the driver from polled to interrupted; the
    /// front end that programmed the messages calls it, and a board that never
    /// calls it keeps the polled behaviour it has always had.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    pub fn enable_interrupts(&mut self) {
        // Every interrupter this driver has event rings for, and only those:
        // xHCI 1.2 section 5.5.3, one bit per interrupter, and a bit set for an
        // interrupter with no ring behind it is a controller waiting for an
        // event handler that will never come.
        let cmd = self.dma.read32(self.op + OP_USBCMD);
        self.dma.write32(self.op + OP_USBCMD, (cmd & !CMD_RESET) | CMD_RUN | CMD_INTERRUPT);
        self.interrupt_live = true;
    }

    /// Whether the controller has been told to interrupt, as `enable_interrupts`
    /// left it. A front end that never armed the messages leaves the driver
    /// polled, and everything that depends on the difference - the cadence, the
    /// idle return - follows from this one flag.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    pub fn interrupts_enabled(&self) -> bool {
        self.interrupt_live
    }

    /// Acknowledge interrupter `n` whether or not anything was taken: write 1
    /// to IMAN.Interrupt Pending (xHCI 1.2 section 5.5.2.1), which lets the
    /// controller raise the message again if events are still on the ring. The
    /// interrupt handler calls it after a drain that found the ring empty,
    /// because that happens whenever another core took the event first, and
    /// leaving the pending bit set would stop the interrupter for good.
    pub fn ack_interrupt(&mut self, n: u8) {
        if n < self.intr_count {
            self.dma.write32(self.rt + interrupter(n as usize) + ir::IMAN, IMAN_ACK);
        }
    }

    /// Transfer events taken for polling endpoints since this was last read.
    /// One atomic-free swap of a counter the dispatch path already touches.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    pub fn take_input_events(&mut self) -> u64 {
        core::mem::take(&mut self.input_events)
    }

    fn portsc(&self, port: u8) -> usize {
        self.op + OP_PORTSC + 0x10 * (port as usize - 1)
    }

    fn ring_doorbell(&mut self, slot: u8, target: u8) {
        self.dma.publish();
        self.dma.write32(self.db + 4 * slot as usize, target as u32);
    }

    /// The next event on interrupter `n`'s ring, or None when the ring is
    /// empty. Each interrupter has its own ring, its own consumer pointer and
    /// its own cycle state (xHCI 1.2 sections 4.17.1 and 5.5.2.3.1), so this
    /// reads one ring and touches nothing else.
    fn next_event(&mut self, n: usize) -> Option<Event> {
        let intr = &mut self.interrupters[n];
        let at = intr.ring + intr.index * TRB;
        let control = self.dma.read32(at + 12);
        if (control & TRB_CYCLE != 0) != intr.cycle {
            return None;
        }
        if control >> 10 & 0x3F == TRB_LINK {
            // The last TRB of the ring is the link the driver wrote there, and it
            // is not an event: taking it for one hands the dispatcher a "transfer
            // event" made of an address and a length. What the controller does at a
            // link is stop writing there and invert the bit it stamps from the next
            // slot on, so that is what the consumer does too - and it only counts
            // as a link when the type field says so, because a controller that
            // filled the last slot with a real event must have that event.
            intr.index = 0;
            intr.cycle = !intr.cycle;
            return self.next_event(n);
        }
        self.dma.publish();
        let event = Event { param: self.dma.read64(at), status: self.dma.read32(at + 8), control };
        intr.index += 1;
        if intr.index == INTERRUPTER_TRBS {
            intr.index = 0;
            intr.cycle = !intr.cycle;
        }
        Some(event)
    }

    /// What sits at an interrupter's dequeue pointer, without taking it. For the
    /// timeout diagnostic only: past a wrap it reads an event the driver has
    /// already consumed, which is why it is not the way transfers are read.
    #[cfg(feature = "wyse")]
    fn peek_event(&self, n: usize) -> Option<Event> {
        let intr = &self.interrupters[n];
        let at = intr.ring + intr.index * TRB;
        let control = self.dma.read32(at + 12);
        ((control & TRB_CYCLE != 0) == intr.cycle).then(|| Event {
            param: self.dma.read64(at),
            status: self.dma.read32(at + 8),
            control,
        })
    }

    /// Hand the consumer pointer back to the controller for interrupter `n`.
    ///
    /// Event Handler Busy (xHCI 1.2 section 5.5.2.3.3) is read/one-write-to-
    /// clear: the controller sets it when it raises the interrupt, and software
    /// clears it by writing a 1 alongside the dequeue pointer. Every pointer
    /// write therefore carries the bit. Leaving the latch set is the one thing
    /// that must not happen - while it stands the controller raises no further
    /// interrupt for this interrupter, so a driver that writes the pointer
    /// without the bit hears about its first event and never about another.
    fn ack_events(&mut self, n: usize) {
        let intr = self.interrupters[n];
        let at = intr.ring + intr.index * TRB;
        self.dma.write64(self.rt + interrupter(n) + ir::ERDP, self.bus.at(at) | ERDP_BUSY);
    }

    /// Drain interrupter `n` and say whether anything was there. The caller
    /// takes the lock that guards the controller before calling it.
    pub fn service_interrupter(&mut self, n: u8) -> bool {
        let n = n as usize;
        if n >= self.intr_count as usize {
            return false;
        }
        self.service_ring(n) > 0
    }

    /// Take everything off interrupter `n` and say how many events came off.
    ///
    /// The consumer pointer and the pending bit are given back whether or not
    /// anything came off, because the Event Handler Busy latch has to be cleared
    /// every time the interrupter is visited: an event posted between the ring
    /// read and the pointer write is held back by that latch, and with it every
    /// event behind it. A pass that skipped the write on an empty-looking ring
    /// therefore left the controller holding a keyboard report it had already
    /// written to memory - which is what this driver did until the boot finished
    /// and the console went quiet.
    fn service_ring(&mut self, n: usize) -> u64 {
        // The pending bit goes *first*. Clearing it is what lets the interrupter
        // raise again, and the dequeue-pointer write at the end can itself raise -
        // a controller with events still on the ring answers an ERDP write with a
        // fresh interrupt (xHCI 1.2 Table 133, and QEMU's ERDP write path does
        // exactly that). Acknowledge after that write and the bit the controller
        // just set for the events still waiting is cleared again, the message is
        // swallowed, and the latch behind it stays up: the ring then answers only
        // whatever else happens to look at it, which for a keyboard means every
        // report after the first arrives late enough to be merged with the next.
        self.ack_interrupt(n as u8);
        let mut events = 0u64;
        // Bounded by the ring's own depth, which is all a single drain can hold:
        // the controller cannot post more events than there are segments without
        // wrapping over the ones not yet read, and a driver that kept going on a
        // ring like that would be spinning on its own tail. This loop runs on the
        // core the message named and, for the pass, on the core the run loop is
        // on, so a bound here is also the guarantee that neither of them can be
        // held by a controller that has lost its head.
        while events < INTERRUPTER_TRBS as u64 {
            let Some(event) = self.next_event(n) else { break };
            events += 1;
            self.dispatch(event);
        }
        self.ack_events(n);
        events
    }

    /// Drain interrupter `n` from the interrupt that names it, and report what
    /// the interrupt was for: how many events came off the ring, and whether one
    /// of them completed an endpoint that polls - a keyboard, a mouse, a hub
    /// status pipe - which is the only kind the bus layer must see at once.
    ///
    /// IMAN.Interrupt Pending is cleared whether or not anything was on the
    /// ring: this is the only acknowledgement the interrupter gets, and leaving
    /// it set would stop that interrupter interrupting for good (xHCI 1.2
    /// section 5.5.2.1). One volatile write, so an empty ring costs a write and
    /// nothing else.
    #[cfg_attr(not(feature = "wyse"), allow(dead_code))]
    pub fn service_from_irq(&mut self, n: u8) -> (u64, bool) {
        if n >= self.intr_count {
            return (0, false);
        }
        let before = self.input_events;
        let events = self.service_ring(n as usize);
        (events, self.input_events != before)
    }

    fn dispatch(&mut self, event: Event) {
        match event.kind() {
            EVENT_TRANSFER => {
                let (slot, dci) = (event.slot(), event.endpoint());
                if let Some(iso) = self.iso.as_mut()
                    && self.pipes[iso.pipe].used
                    && self.pipes[iso.pipe].slot == slot
                    && self.pipes[iso.pipe].dci == dci
                {
                    iso.complete(&event);
                } else if let Some(fb) = self.feedback.as_ref()
                    && self.pipes[fb.pipe].used
                    && self.pipes[fb.pipe].slot == slot
                    && self.pipes[fb.pipe].dci == dci
                {
                    self.feedback_event(&event);
                } else if let Some(i) = self.pipes.iter().position(|p| p.used && p.slot == slot && p.dci == dci) {
                    let (kind, state) = (self.pipes[i].kind, self.pipes[i].state);
                    if kind == EpKind::Interrupt {
                        self.complete_input(i, &event);
                    } else if state == PipeState::Pending {
                        self.pipes[i].finish(&event);
                    }
                } else if dci == 1
                    && let Some(i) = self.slots.iter().position(|st| st.id != 0 && st.id == slot)
                    && self.ctl_wait[i]
                {
                    // A set-up control transfer's ep0 events: the data stage
                    // says how much arrived, the status stage ends it. An
                    // error on any stage ends it too: the endpoint halts on a
                    // stall, babble or transaction error (xHCI 1.2 section
                    // 4.10.2), so no status event follows, and waiting for one
                    // turns every such answer into a timeout. Only this
                    // transfer's own TRBs count: a Stopped event left by the
                    // recovery of an earlier, abandoned transfer must not end
                    // the one now in flight.
                    let ours = event.param == self.ctl_setup[i] || event.param == self.ctl_data[i] || event.param == self.ctl_status[i];
                    let failed = ours && !matches!(event.code(), CODE_SUCCESS | CODE_SHORT);
                    if event.param == self.ctl_data[i] && !failed {
                        self.ctl_actual[i] = self.ctl_len[i].saturating_sub(event.residual());
                    } else if event.param == self.ctl_status[i] || failed {
                        self.ctl_wait[i] = false;
                        self.ctl_code[i] = event.code();
                        self.ctl_done[i] = true;
                    }
                }
            }
            EVENT_PORT => self.port_event = true,
            EVENT_COMMAND => {
                // A set-up command's completion, matched by the TRB address
                // the waiter registered, the way the synchronous wait matched
                // it. Commands that nobody awaited fall through, as before.
                for i in 0..MAX_DEVICES {
                    if self.cmd_wait[i] && event.param == self.cmd_param[i] {
                        self.cmd_wait[i] = false;
                        self.cmd_code[i] = event.code();
                        self.cmd_slot[i] = event.slot();
                        self.cmd_done[i] = true;
                    }
                }
            }
            _ => {}
        }
    }

    /// A report came in on an endpoint that polls. Copy it out of the DMA buffer
    /// and put the endpoint straight back on the bus, here, on the core that took
    /// the event.
    ///
    /// The order is the whole point. A HID device holds one report and the next
    /// key state replaces it, so a driver that leaves the endpoint unarmed while
    /// the bytes wait for somebody else to read them loses whatever the device
    /// sends in that gap - typically the release of the last key typed, which
    /// leaves that key held down and the input layer repeating it forever. Taking
    /// the copy here costs one 8-byte read from memory that is already in cache,
    /// and the endpoint is back on the bus before this event is even finished
    /// with, so the gap closes to the copy.
    ///
    /// A failed transfer is left as it was: the recovery resets the ring, and
    /// that is not something to do from an interrupt.
    fn complete_input(&mut self, i: usize, event: &Event) {
        let (code, residual) = (event.code(), event.residual());
        self.pipes[i].state = PipeState::Done(code, residual);
        if code != CODE_SUCCESS && code != CODE_SHORT {
            return;
        }
        let asked = self.pipes[i].len;
        let got = asked.saturating_sub(residual).min(STASH);
        let at = self.pipes[i].buf;
        let room = self.pipes[i].stash_count < STASH_DEPTH as u8;
        // Oldest first: `stash_head` is the oldest report in the queue and
        // `stash_count` how many are in it, so the next one written goes in after
        // the newest. Reading the newest instead would hand the reader the key
        // release before the key press, and the input layer would see a key let go
        // that it was never told about and then keep the one it is still holding.
        // Nothing but `stash_slot` may turn these counts into a place: `stash_head`
        // counts on past the depth.
        let slot = stash_slot(self.pipes[i].stash_head, self.pipes[i].stash_count);
        if !room {
            // Nowhere to put it without taking something out. What goes is the
            // oldest report, not this one: a queue this deep means the reader is
            // behind, and the reports at the front of it are the ones the person
            // has already moved on from. The alternative - holding the endpoint off
            // the bus until the reader catches up - was what this driver did, and it
            // is worse than it sounds, because an HID keyboard's data endpoint holds
            // one report, not a queue: with no token in front of it, the next change
            // overwrites the one waiting, and what is lost is a press the host was
            // never told about. That is a dropped key with the driver's own signature
            // on it, and it is the reason the endpoint is never left waiting.
            self.stash_full += 1;
        }
        let base = slot * STASH;
        self.dma.copy_out(at, &mut self.pipes[i].stash[base..base + got]);
        self.pipes[i].stashed[slot] = got as u32;
        if room {
            self.pipes[i].stash_count += 1;
        } else {
            // The oldest slot just became the newest, so the queue starts one on.
            self.pipes[i].stash_head = self.pipes[i].stash_head.wrapping_add(1);
        }
        self.input_events += 1;
        // The endpoint goes back on the bus here, not when the reader shows up, and
        // whatever the queue looks like. Queueing sets the pipe pending again, which
        // is the truth about the hardware but would hide the report from the reader,
        // so the completed state is put back afterwards.
        // `queue` leaves the pipe pending, which is now the truth in both directions:
        // a token is in front of the endpoint, and what the last one brought back is
        // in the queue, not in the state. The state used to carry the report's
        // presence, and that is what made the endpoint unarmed while a report waited
        // to be read.
        self.queue(i);
    }

    /// Wait for an event on interrupter 0 that `wanted` accepts, dispatching
    /// everything else. Bounded by `timeout_us`: the loop reads its deadline
    /// before it spins, so a controller that never answers costs one timeout and
    /// nothing more.
    ///
    /// Interrupter 0 is where command completions and port status changes land
    /// (xHCI 1.2 section 4.17.2), and both are raised by the core that owns the
    /// controller, so this wait is on that core only. Transfer events on the
    /// other interrupters are taken by `service_interrupter` on whichever core
    /// their MSI-X entry names.
    fn wait_event(&mut self, timeout_us: u64, mut wanted: impl FnMut(&Event) -> bool) -> Option<Event> {
        let deadline = timer::deadline_us(timeout_us);
        #[cfg(feature = "wyse")]
        let mut seen = 0usize;
        #[cfg(feature = "wyse")]
        let mut last: Option<Event> = None;
        loop {
            let mut consumed = false;
            while let Some(event) = self.next_event(0) {
                consumed = true;
                if wanted(&event) {
                    self.ack_events(0);
                    return Some(event);
                }
                #[cfg(feature = "wyse")]
                {
                    seen += 1;
                    last = Some(event);
                }
                self.dispatch(event);
            }
            if consumed {
                self.ack_events(0);
            }
            if timer::now() > deadline {
                #[cfg(feature = "wyse")]
                crate::println!(
                    "usb: command wait timed out after {} us: {seen} other event(s), last kind {} param {:#x} code {:#x}, ring index {}, USBCMD {:#x}, CRR {}",
                    timeout_us,
                    last.map_or(-1, |e| e.kind() as i32),
                    last.map_or(0, |e| e.param),
                    last.map_or(0, |e| e.code()),
                    self.interrupters[0].index,
                    self.dma.read32(self.op + OP_USBCMD),
                    self.dma.read64(self.op + OP_CRCR) & 8 != 0
                );
                return None;
            }
            core::hint::spin_loop();
        }
    }

    /// Wait for one transfer event of `slot`/`dci` on interrupter `target`'s
    /// ring, dispatching anything else that arrives there. Bounded by
    /// `timeout_us`.
    ///
    /// This is the path a control transfer takes: the core that owns the slot's
    /// interrupter polls only that interrupter, so the wait costs that core
    /// alone and leaves the others' rings untouched. On the Wyse build the core
    /// is woken by the slot's MSI-X message, so in practice the event is already
    /// on the ring when this is called.
    fn wait_transfer(&mut self, timeout_us: u64, target: u8, slot: u8, dci: u8) -> Option<Event> {
        let n = target.min(self.intr_count - 1) as usize;
        let deadline = timer::deadline_us(timeout_us);
        #[cfg(feature = "wyse")]
        let mut seen = 0usize;
        #[cfg(feature = "wyse")]
        let mut last: Option<Event> = None;
        loop {
            let mut consumed = false;
            while let Some(event) = self.next_event(n) {
                consumed = true;
                if event.kind() == EVENT_TRANSFER && event.slot() == slot && event.endpoint() == dci {
                    self.ack_events(n);
                    return Some(event);
                }
                #[cfg(feature = "wyse")]
                {
                    seen += 1;
                    last = Some(event);
                }
                self.dispatch(event);
            }
            if consumed {
                self.ack_events(n);
            }
            if timer::now() > deadline {
                // Nothing matched on the ring this transfer was routed to. Before
                // giving the transfer up, look at the other rings: an event that
                // arrived on an interrupter the driver did not name is the one
                // failure mode of this path that a reboot can actually see, and it
                // is worth one pass over four rings to say so out loud.
                #[cfg(feature = "wyse")]
                {
                    // Nothing matched on the ring this transfer was routed to.
                    // Say what every other ring holds at its dequeue pointer, so a
                    // reboot answers the only question that matters here: was the
                    // event posted somewhere else, or not posted at all.
                    let mut where_ = String::from(" | rings:");
                    for m in 0..self.intr_count as usize {
                        let ev = self.peek_event(m);
                        let mine = ev.is_some_and(|e| e.kind() == EVENT_TRANSFER && e.slot() == slot && e.endpoint() == dci);
                        where_ += &alloc::format!(
                            " {m}: deq {} kind {} slot {} ep {}{}",
                            self.interrupters[m].index,
                            ev.map_or(-1, |e| e.kind() as i32),
                            ev.map_or(0, |e| e.slot()),
                            ev.map_or(0, |e| e.endpoint()),
                            if mine { " <= HERE" } else if ev.is_some() { " <something>" } else { "" }
                        );
                    }
                    crate::println!(
                        "usb: wait for slot {slot} ep {dci} on interrupter {n} timed out after {} us, {seen} other event(s), last kind {} param {:#x} code {:#x}{where_}",
                        timeout_us,
                        last.map_or(-1, |e| e.kind() as i32),
                        last.map_or(0, |e| e.param),
                        last.map_or(0, |e| e.code())
                    );
                }
                return None;
            }
            core::hint::spin_loop();
        }
    }

    /// A command, answered on interrupter 0: command completion events are
    /// raised there (xHCI 1.2 section 4.17.2), so slot 0's context leaves its
    /// Interrupter Target at zero.
    fn command(&mut self, param: u64, control: u32) -> Result<Event, Error> {
        let trb = self.commands.push(param, 0, control, &mut self.dma);
        let target = self.bus.at(trb);
        self.ring_doorbell(0, 0);
        let event = self
            .wait_event(COMMAND_TIMEOUT_US, |e| e.kind() == EVENT_COMMAND && e.param == target)
            .ok_or(Error::Timeout)?;
        match event.code() {
            CODE_SUCCESS => Ok(event),
            code => Err(Error::Transfer(code)),
        }
    }

    fn recover(&mut self, slot: u8, dci: u8, ring: Ring) {
        let ep = (slot as u32) << 24 | (dci as u32) << 16;
        // Stop, clear the halt, then move the dequeue pointer. Set TR Dequeue is
        // only taken on a stopped (or errored) endpoint (xHCI 1.2 section
        // 4.6.10), and the endpoint may be in either of two states here: running
        // (a transfer that never finished), which Stop answers and Reset then
        // refuses, or halted (a stall), which Stop refuses and Reset answers.
        // Either way it is stopped by the third command, and the doorbell starts
        // it at the new pointer. With the pointer moved before the reset, a
        // halted endpoint kept its old one: the next transfer ran the stalled
        // one again and never got its own answer.
        let _ = self.command(0, TRB_STOP_ENDPOINT << 10 | ep);
        let _ = self.command(0, TRB_RESET_ENDPOINT << 10 | ep);
        let _ = self.command(ring.dequeue(self.bus), TRB_SET_DEQUEUE << 10 | ep);
    }

    /// Slot context, dword 0 to 3 (xHCI 1.2 section 6.2.2). Dword 2 carries the
    /// hub/transaction-translator fields in bits 15:0 and the Interrupter Target in
    /// bits 31:22 (table 6-3), so the slot's own transfers report to the interrupter
    /// its slot number hashed to. This is the field the controller uses for the
    /// default control endpoint, so getting it wrong is not visible: the device is
    /// addressed, its answers arrive on interrupter 0, and the transfer the driver
    /// waits for on the target's ring never turns up.
    fn write_slot_context(&mut self, at: usize, dev: &DeviceInfo, entries: u8, hub: Option<HubParams>, target: u8) {
        let mut d0 = (dev.route & 0xF_FFFF) | speed_id(dev.speed) << 20 | (entries as u32) << 27;
        let mut d1 = (dev.root_port as u32) << 16;
        let mut d2 = 0;
        if let Some(tt) = dev.tt {
            d2 |= tt.hub as u32 | (tt.port as u32) << 8;
        }
        if let Some(h) = hub {
            d0 |= 1 << 26;
            d1 |= (h.ports as u32) << 24;
            if dev.speed == Speed::High {
                d2 |= (h.think_time as u32) << 16;
            }
        }
        d2 = slot_context_interrupter(d2, target);
        self.dma.write32(at, d0);
        self.dma.write32(at + 4, d1);
        self.dma.write32(at + 8, d2);
        self.dma.write32(at + 12, 0);
    }

    fn write_ep0_context(&mut self, at: usize, mps: u16, ring: &Ring) {
        self.dma.write32(at, 0);
        self.dma.write32(at + 4, 3 << 1 | EP_CONTROL << 3 | (mps as u32) << 16);
        self.dma.write64(at + 8, ring.dequeue(self.bus));
        self.dma.write32(at + 16, 8);
    }

    fn slot_of(&self, dev: &DeviceInfo) -> Result<Slot, Error> {
        let s = self.slots[dev.index as usize];
        if s.id == 0 || s.id != dev.address { Err(Error::Gone) } else { Ok(s) }
    }
}

fn protocols(base: usize, hcc1: u32, dma: &mut dyn Dma) -> (u32, u32) {
    let (mut usb2, mut usb3) = (0u32, 0u32);
    let mut offset = ((hcc1 >> 16) as usize) << 2;
    let mut guard = 0;
    while offset != 0 && guard < 64 {
        let at = base + offset;
        let cap = dma.read32(at);
        if cap & 0xFF == 2 {
            let ports = dma.read32(at + 8);
            let (first, count) = (ports & 0xFF, (ports >> 8) & 0xFF);
            let mask = (first..first + count).filter(|&p| (1..32).contains(&p)).fold(0u32, |m, p| m | 1 << p);
            match cap >> 24 {
                3 => usb3 |= mask,
                2 => usb2 |= mask,
                _ => {}
            }
        }
        let next = ((cap >> 8) & 0xFF) as usize;
        if next == 0 {
            break;
        }
        offset += next << 2;
        guard += 1;
    }
    (usb2, usb3)
}

fn port_list(mask: u32) -> alloc::string::String {
    let ports: alloc::vec::Vec<alloc::string::String> = (1..32).filter(|p| mask & 1 << p != 0).map(|p: u32| alloc::format!("{p}")).collect();
    if ports.is_empty() { alloc::string::String::from("none") } else { ports.join(",") }
}

/// Give the firmware's xHCI driver up before the reset (xHCI 1.2 section 7.1,
/// the Supported Protocol capability's legacy-support flag in bit 16 and the
/// BIOS/SMI ownership bits 24 and 17). Without it the firmware's SMI handler
/// keeps the controller and the reset lands on a controller it is still using.
fn legacy_handoff(base: usize, hcc1: u32, dma: &mut dyn Dma) {
    let mut offset = ((hcc1 >> 16) as usize) << 2;
    let mut guard = 0;
    while offset != 0 && guard < 64 {
        let at = base + offset;
        let cap = dma.read32(at);
        if cap & 0xFF == 1 {
            if cap & (1 << 16) != 0 {
                dma.write32(at, cap | 1 << 24);
                wait(1_000_000, || dma.read32(at) & (1 << 16) == 0);
            }
            dma.write32(at + 4, dma.read32(at + 4) & 0x000E_1FEE);
            return;
        }
        let next = ((cap >> 8) & 0xFF) as usize;
        if next == 0 {
            return;
        }
        offset += next << 2;
        guard += 1;
    }
}

impl Host for Xhci {
    fn root_ports(&self) -> u8 {
        self.ports
    }

    fn root_port(&mut self, port: u8) -> RootPort {
        let reg = self.portsc(port);
        let sc = self.dma.read32(reg);
        let resetting = self.reset_pending & 1 << port.min(31) != 0;
        // A port with a reset in flight keeps its change bits: the pass that
        // finishes the reset clears the bits it consumes, and a scan read in
        // between would otherwise swallow PRC and lose the completion to the
        // timeout.
        if sc & PORT_CHANGES != 0 && !resetting {
            self.dma.write32(reg, (sc & PORT_KEEP) | (sc & PORT_CHANGES));
        }
        let usb3 = self.usb3 & (1u32 << port.min(31)) != 0;
        let now = timer::ticks_to_us(timer::now());
        // The warm-reset watchdog also stands down while a reset is in flight:
        // its own warm reset is what the bit is tracking, and a second write
        // under the first would restart the wait from nothing. Notes an
        // in-flight reset would have raised are dropped with it.
        let (notes, action) = if resetting {
            (rootwatch::Notes::default(), rootwatch::Action::None)
        } else {
            self.watch[port.min(31) as usize].step(sc, usb3, now)
        };
        match action {
            Action::WarmReset => self.dma.write32(reg, (sc & PORT_KEEP) | PORT_WPR),
            Action::PowerOn => self.dma.write32(reg, (sc & PORT_KEEP) | PORT_PP),
            Action::None => {}
        }
        RootPort { connected: sc & PORT_CCS != 0, changed: sc & PORT_CSC != 0, sc: Some(sc), notes }
    }

    fn port_info(&self, port: u8) -> Option<(u8, u32)> {
        let sc = self.dma.read32(self.portsc(port));
        Some((if self.usb3 & 1 << port.min(31) != 0 { 3 } else { 2 }, sc))
    }

    fn reset_root_port(&mut self, port: u8) -> Result<Speed, Error> {
        let reg = self.portsc(port);
        let sc = self.dma.read32(reg);
        if sc & PORT_CCS == 0 {
            return Err(Error::Gone);
        }
        let usb3 = self.usb3 & 1 << port.min(31) != 0;
        if !(usb3 && sc & PORT_PED != 0) {
            let (go, done) = if usb3 { (PORT_WPR, PORT_PRC | PORT_WRC) } else { (PORT_PR, PORT_PRC) };
            self.dma.write32(reg, (sc & PORT_KEEP) | go);
            if !wait(500_000, || self.dma.read32(reg) & done != 0) {
                crate::println!("usb: port {port}: reset did not finish (portsc {:08x})", self.dma.read32(reg));
                return Err(Error::Timeout);
            }
            self.dma.write32(reg, (self.dma.read32(reg) & PORT_KEEP) | done);
        }
        timer::delay_ms(10);
        let sc = self.dma.read32(reg);
        if sc & PORT_PED == 0 {
            crate::println!("usb: port {port}: not enabled after reset (portsc {sc:08x}, link {})", rootwatch::link(sc));
            return Err(Error::Protocol);
        }
        speed_from_portsc(sc)
    }

    fn async_reset(&self) -> bool {
        // The asynchronous path is the Wyse's: the Pis keep the reset they
        // have always had, one port at a time on the calling core.
        cfg!(feature = "wyse")
    }

    fn reset_root_port_start(&mut self, port: u8) -> Result<Option<Speed>, Error> {
        let reg = self.portsc(port);
        let sc = self.dma.read32(reg);
        if sc & PORT_CCS == 0 {
            return Err(Error::Gone);
        }
        let usb3 = self.usb3 & 1 << port.min(31) != 0;
        // A USB 3 port a warm reset has already enabled needs no reset: the
        // speed comes straight off the port and nothing is written.
        if usb3 && sc & PORT_PED != 0 {
            return Ok(Some(speed_from_portsc(sc)?));
        }
        let go = if usb3 { PORT_WPR } else { PORT_PR };
        self.dma.write32(reg, (sc & PORT_KEEP) | go);
        self.reset_pending |= 1 << port.min(31);
        Ok(None)
    }

    fn reset_root_port_poll(&mut self, port: u8) -> Option<Result<Speed, Error>> {
        let reg = self.portsc(port);
        let sc = self.dma.read32(reg);
        let usb3 = self.usb3 & 1 << port.min(31) != 0;
        let done = if usb3 { PORT_PRC | PORT_WRC } else { PORT_PRC };
        if sc & done == 0 {
            return None;
        }
        self.reset_pending &= !(1 << port.min(31));
        self.dma.write32(reg, (sc & PORT_KEEP) | (sc & done));
        if sc & PORT_PED == 0 {
            crate::println!("usb: port {port}: not enabled after reset (portsc {sc:08x}, link {})", rootwatch::link(sc));
            return Some(Err(Error::Protocol));
        }
        Some(speed_from_portsc(sc))
    }

    // ---- asynchronous device set-up --------------------------------------
    //
    // The submit halves of `address`, `control` and `configure`, and the
    // answers the dispatch loop records for them. One command in flight per
    // device (the bus layer serialises the input-context commands anyway),
    // one ep0 control transfer per device, several devices at once.

    fn async_setup(&self) -> bool {
        // The asynchronous path is the Wyse's, as with the resets: the Pis
        // keep the set-up they have always had, one device at a time on the
        // calling core.
        cfg!(feature = "wyse")
    }

    fn slot_start(&mut self, dev: &mut DeviceInfo) -> Result<(), Error> {
        let index = dev.index as usize;
        if self.cmd_wait[index] {
            return Err(Error::NoResources);
        }
        let trb = self.commands.push(0, 0, TRB_ENABLE_SLOT << 10, &mut self.dma);
        self.take_command(index, self.bus.at(trb));
        self.ring_doorbell(0, 0);
        Ok(())
    }

    fn slot_result(&mut self, dev: &mut DeviceInfo) -> Option<Result<(), Error>> {
        let index = dev.index as usize;
        let (code, id) = self.command_answer(index)?;
        if code != CODE_SUCCESS {
            return Some(Err(Error::Transfer(code)));
        }
        if id == 0 || id > self.max_slots {
            return Some(Err(Error::NoResources));
        }
        dev.address = id;
        let mut slot = self.slots[index];
        slot.id = id;
        slot.entries = 1;
        slot.hub = None;
        slot.interrupter = slot_interrupter(id, self.intr_count);
        self.dma.zero(slot.context, self.ctx * 32);
        slot.ep0.reset(self.bus, &mut self.dma);
        self.slots[index] = slot;
        self.dma.write64(self.dcbaa + 8 * id as usize, self.bus.at(slot.context));
        Some(Ok(()))
    }

    fn slot_abort(&mut self, dev: &DeviceInfo) {
        self.cmd_wait[dev.index as usize] = false;
    }

    fn address_start(&mut self, dev: &mut DeviceInfo) -> Result<(), Error> {
        let index = dev.index as usize;
        if self.cmd_wait[index] {
            return Err(Error::NoResources);
        }
        let id = dev.address;
        let slot = self.slots[index];
        self.dma.zero(self.input, self.ctx * 33);
        self.dma.write32(self.input + 4, 0b11);
        self.write_slot_context(self.input + self.ctx, dev, 1, None, slot.interrupter);
        self.write_ep0_context(self.input + 2 * self.ctx, dev.mps0, &slot.ep0);
        let trb = self.commands.push(self.bus.at(self.input), 0, TRB_ADDRESS_DEVICE << 10 | (id as u32) << 24, &mut self.dma);
        self.take_command(index, self.bus.at(trb));
        self.ring_doorbell(0, 0);
        Ok(())
    }

    fn address_result(&mut self, dev: &mut DeviceInfo) -> Option<Result<(), Error>> {
        let index = dev.index as usize;
        if self.cmd_wait[index] {
            return None;
        }
        if !self.cmd_done[index] {
            return None;
        }
        self.cmd_done[index] = false;
        match self.cmd_code[index] {
            CODE_SUCCESS => Some(Ok(())),
            code => Some(Err(Error::Transfer(code))),
        }
    }

    fn address_abort(&mut self, dev: &DeviceInfo) {
        self.cmd_wait[dev.index as usize] = false;
    }

    fn setup_control_start(&mut self, dev: &DeviceInfo, setup: Setup, in_len: usize) -> Result<(), Error> {
        let index = dev.index as usize;
        let slot = self.slot_of(dev)?;
        if self.ctl_wait[index] {
            return Err(Error::NoResources);
        }
        let len = in_len;
        let transfer_type = if len == 0 { 0 } else { 3 };
        let target = slot_interrupter(slot.id, self.intr_count);
        let mut ring = slot.ep0;
        let setup_trb = ring.push(u64::from_le_bytes(setup.bytes()), trb_interrupter(8, target), TRB_SETUP << 10 | TRB_IDT | transfer_type << 16, &mut self.dma);
        let data_trb = (len > 0).then(|| {
            ring.push(self.bus.at(self.setup_bufs + index * CONTROL_BUF), trb_interrupter(len as u32, target), TRB_DATA << 10 | TRB_IN | TRB_ISP | TRB_IOC, &mut self.dma)
        });
        let status_dir = if len == 0 { TRB_IN } else { 0 };
        let status_trb = ring.push(0, trb_interrupter(0, target), TRB_STATUS << 10 | status_dir | TRB_IOC, &mut self.dma);
        self.slots[index].ep0 = ring;
        self.ctl_wait[index] = true;
        self.ctl_done[index] = false;
        self.ctl_len[index] = len;
        self.ctl_actual[index] = len;
        self.ctl_data[index] = data_trb.map(|t| self.bus.at(t)).unwrap_or(0);
        self.ctl_setup[index] = self.bus.at(setup_trb);
        self.ctl_status[index] = self.bus.at(status_trb);
        self.ring_doorbell(slot.id, 1);
        Ok(())
    }

    fn setup_control_result(&mut self, dev: &DeviceInfo, buf: &mut [u8]) -> Option<Result<usize, Error>> {
        let index = dev.index as usize;
        if !self.ctl_done[index] {
            return None;
        }
        self.ctl_done[index] = false;
        let actual = self.ctl_actual[index].min(buf.len());
        match self.ctl_code[index] {
            CODE_SUCCESS | CODE_SHORT => {
                if actual > 0 {
                    self.dma.copy_out(self.setup_bufs + index * CONTROL_BUF, &mut buf[..actual]);
                }
                Some(Ok(actual))
            }
            CODE_STALL => {
                let slot = self.slots[index];
                self.recover(slot.id, 1, slot.ep0);
                Some(Err(Error::Stall))
            }
            code => {
                let slot = self.slots[index];
                self.recover(slot.id, 1, slot.ep0);
                Some(Err(Error::Transfer(code)))
            }
        }
    }

    fn setup_control_abort(&mut self, dev: &DeviceInfo) {
        let index = dev.index as usize;
        if self.ctl_wait[index] {
            let slot = self.slots[index];
            self.recover(slot.id, 1, slot.ep0);
            self.ctl_wait[index] = false;
        }
    }

    fn config_ep_start(&mut self, dev: &DeviceInfo, endpoints: &[Endpoint]) -> Result<[u8; MAX_ENDPOINTS], Error> {
        let index = dev.index as usize;
        let mut slot = self.slot_of(dev)?;
        if self.cmd_wait[index] {
            return Err(Error::NoResources);
        }
        let mut pipes = [super::NONE; MAX_ENDPOINTS];
        self.dma.zero(self.input, self.ctx * 33);
        let mut add = 1u32;
        for (i, ep) in endpoints.iter().enumerate().take(MAX_ENDPOINTS) {
            let Some(p) = self.pipes.iter().position(|p| !p.used) else {
                self.free_pipes(slot.id);
                return Err(Error::NoResources);
            };
            let (ep_type, dci) = match ep.kind {
                EpKind::Interrupt => (EP_INTERRUPT_IN, ep.number * 2 + 1),
                EpKind::BulkIn => (EP_BULK_IN, ep.number * 2 + 1),
                EpKind::BulkOut => (EP_BULK_OUT, ep.number * 2),
                EpKind::IsochOut => (EP_ISOCH_OUT, ep.number * 2),
                EpKind::IsochIn => (EP_ISOCH_IN, ep.number * 2 + 1),
            };
            let mps = ep.mps.clamp(1, PIPE_BUF as u16) as u32;
            let ctx = match ep.kind {
                EpKind::Interrupt => [interval(dev.speed, ep.interval) << 16, 3 << 1 | ep_type << 3 | mps << 16, mps | mps << 16],
                EpKind::IsochOut | EpKind::IsochIn => [iso_interval(dev.speed, ep.interval) << 16, ep_type << 3 | mps << 16, mps | mps << 16],
                _ => [0, 3 << 1 | ep_type << 3 | (ep.burst as u32) << 8 | mps << 16, BULK_AVG_TRB],
            };
            let mut ring = self.pipes[p].ring;
            ring.reset(self.bus, &mut self.dma);
            if ep.kind == EpKind::IsochOut {
                if self.iso_mem.is_none() {
                    let (Some(r), Some(b)) = (Ring::alloc(ISO_TRBS, self.bus, &mut self.dma), self.dma.alloc(ISO_BUF, 4096)) else {
                        self.free_pipes(slot.id);
                        return Err(Error::NoResources);
                    };
                    self.iso_mem = Some((r, b));
                }
                let Some((mut r, b)) = self.iso_mem else { return Err(Error::NoResources) };
                r.reset(self.bus, &mut self.dma);
                let ioc_every = match dev.speed {
                    Speed::High | Speed::Super => (8usize >> (ep.interval.clamp(1, 4) - 1)).max(1),
                    _ => 1,
                };
                self.iso = Some(Iso { pipe: p, ring: r, buf: b, head: 0, flight: VecDeque::new(), underruns: 0, missed: 0, errors: 0, ioc_every, sent: 0 });
                self.write_ep_context(dci, ctx, &r);
            }
            self.pipes[p] = Pipe {
                used: true,
                kind: ep.kind,
                slot: slot.id,
                dci,
                ring,
                buf: self.pipes[p].buf,
                len: mps as usize,
                ctx,
                td: [0; TD_TRBS],
                ends: [0; TD_TRBS],
                trbs: 0,
                state: PipeState::Idle,
                stash: [0; STASH * STASH_DEPTH],
                stashed: [NOTHING; STASH_DEPTH],
                stash_head: 0,
                stash_count: 0,
            };
            if ep.kind == EpKind::IsochIn {
                self.feedback = Some(Feedback { pipe: p, value: [0; 4], len: 0, count: 0, done: 0, running: false });
            }
            pipes[i] = p as u8;
            add |= 1 << dci;
            slot.entries = slot.entries.max(dci);
            if ep.kind != EpKind::IsochOut {
                self.write_ep_context(dci, ctx, &ring);
            }
        }
        self.dma.write32(self.input + 4, add);
        // A device with an endpoint that polls answers a person, so its
        // interrupter must not sit on the bulk moderation interval: IMOD 0
        // there (xHCI 1.2 section 5.5.2.2), which costs one interrupt per
        // report - a keyboard at 8 ms reports is 125 interrupts a second on a
        // core that has nothing else to do, against a 40 us delay on every
        // keystroke. Bulk-only devices keep the moderation
        // `program_interrupters` wrote. Only when there is more than one
        // interrupter: with one, moderating it would delay command
        // completions, which is what the Pi has always done by leaving IMOD
        // at zero.
        if self.intr_count > 1 && endpoints.iter().any(|e| e.kind == EpKind::Interrupt) {
            self.set_moderation(slot.interrupter, 0);
        }
        self.write_slot_context(self.input + self.ctx, dev, slot.entries, slot.hub, slot.interrupter);
        let trb = self.commands.push(self.bus.at(self.input), 0, TRB_CONFIGURE_ENDPOINT << 10 | (slot.id as u32) << 24, &mut self.dma);
        self.take_command(index, self.bus.at(trb));
        self.ring_doorbell(0, 0);
        self.slots[index] = slot;
        Ok(pipes)
    }

    fn config_ep_result(&mut self, dev: &DeviceInfo) -> Option<Result<(), Error>> {
        let index = dev.index as usize;
        if self.cmd_wait[index] || !self.cmd_done[index] {
            return None;
        }
        self.cmd_done[index] = false;
        match self.cmd_code[index] {
            CODE_SUCCESS => Some(Ok(())),
            code => {
                // The failure path of the synchronous configure freed the
                // pipes it had opened; so does this, and a later release
                // finding them free costs nothing.
                self.free_pipes(self.slots[index].id);
                Some(Err(Error::Transfer(code)))
            }
        }
    }

    fn config_ep_abort(&mut self, dev: &DeviceInfo) {
        let index = dev.index as usize;
        self.cmd_wait[index] = false;
        self.free_pipes(self.slots[index].id);
    }

    fn set_hub_start(&mut self, dev: &DeviceInfo, hub: HubParams) -> Result<(), Error> {
        let index = dev.index as usize;
        let slot = self.slot_of(dev)?;
        if self.cmd_wait[index] {
            return Err(Error::NoResources);
        }
        self.dma.zero(self.input, self.ctx * 33);
        self.dma.write32(self.input + 4, 1);
        self.write_slot_context(self.input + self.ctx, dev, slot.entries, Some(hub), slot.interrupter);
        let trb = self.commands.push(self.bus.at(self.input), 0, TRB_CONFIGURE_ENDPOINT << 10 | (slot.id as u32) << 24, &mut self.dma);
        self.take_command(index, self.bus.at(trb));
        self.ring_doorbell(0, 0);
        self.slots[index].hub = Some(hub);
        Ok(())
    }

    fn set_hub_result(&mut self, dev: &DeviceInfo) -> Option<Result<(), Error>> {
        let index = dev.index as usize;
        if self.cmd_wait[index] || !self.cmd_done[index] {
            return None;
        }
        self.cmd_done[index] = false;
        match self.cmd_code[index] {
            CODE_SUCCESS => Some(Ok(())),
            code => Some(Err(Error::Transfer(code))),
        }
    }

    fn set_hub_abort(&mut self, dev: &DeviceInfo) {
        self.cmd_wait[dev.index as usize] = false;
    }

    fn mps0_start(&mut self, dev: &DeviceInfo, mps: u16) -> Result<(), Error> {
        let index = dev.index as usize;
        let slot = self.slot_of(dev)?;
        if self.cmd_wait[index] {
            return Err(Error::NoResources);
        }
        // The same input context the synchronous `address` builds: only ep0's
        // context is flagged, and of it the controller evaluates the maximum
        // packet size (xHCI 1.2 section 6.2.3.3).
        self.dma.zero(self.input, self.ctx * 33);
        self.dma.write32(self.input + 4, 0b10);
        self.write_ep0_context(self.input + 2 * self.ctx, mps, &slot.ep0);
        let trb = self.commands.push(self.bus.at(self.input), 0, TRB_EVALUATE_CONTEXT << 10 | (slot.id as u32) << 24, &mut self.dma);
        self.take_command(index, self.bus.at(trb));
        self.ring_doorbell(0, 0);
        Ok(())
    }

    fn mps0_result(&mut self, dev: &DeviceInfo) -> Option<Result<(), Error>> {
        let index = dev.index as usize;
        if self.cmd_wait[index] || !self.cmd_done[index] {
            return None;
        }
        self.cmd_done[index] = false;
        match self.cmd_code[index] {
            CODE_SUCCESS => Some(Ok(())),
            code => Some(Err(Error::Transfer(code))),
        }
    }

    fn mps0_abort(&mut self, dev: &DeviceInfo) {
        self.cmd_wait[dev.index as usize] = false;
    }

    fn address(&mut self, dev: &mut DeviceInfo) -> Result<(), Error> {
        let event = self.command(0, TRB_ENABLE_SLOT << 10)?;
        let id = event.slot();
        if id == 0 || id > self.max_slots {
            return Err(Error::NoResources);
        }
        dev.address = id;
        let index = dev.index as usize;
        let mut slot = self.slots[index];
        slot.id = id;
        slot.entries = 1;
        slot.hub = None;
        slot.interrupter = slot_interrupter(id, self.intr_count);
        self.dma.zero(slot.context, self.ctx * 32);
        slot.ep0.reset(self.bus, &mut self.dma);
        self.slots[index] = slot;
        self.dma.write64(self.dcbaa + 8 * id as usize, self.bus.at(slot.context));

        self.dma.zero(self.input, self.ctx * 33);
        self.dma.write32(self.input + 4, 0b11);
        self.write_slot_context(self.input + self.ctx, dev, 1, None, slot.interrupter);
        self.write_ep0_context(self.input + 2 * self.ctx, dev.mps0, &slot.ep0);
        self.command(self.bus.at(self.input), TRB_ADDRESS_DEVICE << 10 | (id as u32) << 24)?;
        timer::delay_ms(2);

        let mut head = [0u8; 8];
        if self.control(dev, Setup::get_descriptor(super::DESC_DEVICE, 0, 8), Data::In(&mut head))? < 8 {
            return Err(Error::Protocol);
        }
        let mps = if dev.speed == Speed::Super { 1u16 << head[7].min(9) } else { head[7] as u16 };
        if !matches!(mps, 8 | 16 | 32 | 64 | 512) {
            return Err(Error::Protocol);
        }
        if mps != dev.mps0 {
            dev.mps0 = mps;
            let slot = self.slots[index];
            self.dma.zero(self.input, self.ctx * 33);
            self.dma.write32(self.input + 4, 0b10);
            self.write_ep0_context(self.input + 2 * self.ctx, mps, &slot.ep0);
            self.command(self.bus.at(self.input), TRB_EVALUATE_CONTEXT << 10 | (id as u32) << 24)?;
        }
        Ok(())
    }

    fn control(&mut self, dev: &DeviceInfo, setup: Setup, mut data: Data) -> Result<usize, Error> {
        let index = dev.index as usize;
        let slot = self.slot_of(dev)?;
        let len = data.len();
        if len > CONTROL_BUF {
            return Err(Error::NoResources);
        }
        if let Data::Out(bytes) = &data {
            self.dma.copy_in(self.control_buf, bytes);
        }
        let is_in = data.is_in();
        let transfer_type = if len == 0 {
            0
        } else if is_in {
            3
        } else {
            2
        };
        // The control transfer's TRBs carry the slot's interrupter, so its
        // completion is raised on the core that owns the slot's interrupt (xHCI
        // 1.2 section 6.4.1), and the wait below reads that ring.
        let target = slot_interrupter(slot.id, self.intr_count);
        let mut ring = slot.ep0;
        ring.push(u64::from_le_bytes(setup.bytes()), trb_interrupter(8, target), TRB_SETUP << 10 | TRB_IDT | transfer_type << 16, &mut self.dma);
        let data_trb = (len > 0).then(|| {
            let dir = if is_in { TRB_IN } else { 0 };
            ring.push(self.bus.at(self.control_buf), trb_interrupter(len as u32, target), TRB_DATA << 10 | dir | TRB_ISP | TRB_IOC, &mut self.dma)
        });
        let status_dir = if len == 0 || !is_in { TRB_IN } else { 0 };
        let status_trb = ring.push(0, trb_interrupter(0, target), TRB_STATUS << 10 | status_dir | TRB_IOC, &mut self.dma);
        self.slots[index].ep0 = ring;
        let (data_bus, status_bus) = (data_trb.map(|t| self.bus.at(t)), self.bus.at(status_trb));
        self.ring_doorbell(slot.id, 1);

        let mut actual = len;
        loop {
            let event = self.wait_transfer(CONTROL_TIMEOUT_US, slot.interrupter, slot.id, 1);
            let Some(event) = event else {
                self.recover(slot.id, 1, ring);
                return Err(Error::Timeout);
            };
            match event.code() {
                CODE_SUCCESS | CODE_SHORT => {}
                CODE_STALL => {
                    self.recover(slot.id, 1, ring);
                    return Err(Error::Stall);
                }
                code => {
                    self.recover(slot.id, 1, ring);
                    return Err(Error::Transfer(code));
                }
            }
            if Some(event.param) == data_bus {
                actual = len.saturating_sub(event.residual());
            } else if event.param == status_bus {
                break;
            }
        }
        if let Data::In(buf) = &mut data {
            self.dma.copy_out(self.control_buf, &mut buf[..actual]);
        }
        Ok(actual)
    }

    fn configure(&mut self, dev: &DeviceInfo, endpoints: &[Endpoint]) -> Result<[u8; MAX_ENDPOINTS], Error> {
        let index = dev.index as usize;
        let mut slot = self.slot_of(dev)?;
        let mut pipes = [super::NONE; MAX_ENDPOINTS];
        self.dma.zero(self.input, self.ctx * 33);
        let mut add = 1u32;
        for (i, ep) in endpoints.iter().enumerate().take(MAX_ENDPOINTS) {
            let Some(p) = self.pipes.iter().position(|p| !p.used) else {
                self.free_pipes(slot.id);
                return Err(Error::NoResources);
            };
            let (ep_type, dci) = match ep.kind {
                EpKind::Interrupt => (EP_INTERRUPT_IN, ep.number * 2 + 1),
                EpKind::BulkIn => (EP_BULK_IN, ep.number * 2 + 1),
                EpKind::BulkOut => (EP_BULK_OUT, ep.number * 2),
                EpKind::IsochOut => (EP_ISOCH_OUT, ep.number * 2),
                EpKind::IsochIn => (EP_ISOCH_IN, ep.number * 2 + 1),
            };
            let mps = ep.mps.clamp(1, PIPE_BUF as u16) as u32;
            let ctx = match ep.kind {
                EpKind::Interrupt => [interval(dev.speed, ep.interval) << 16, 3 << 1 | ep_type << 3 | mps << 16, mps | mps << 16],
                EpKind::IsochOut | EpKind::IsochIn => [iso_interval(dev.speed, ep.interval) << 16, ep_type << 3 | mps << 16, mps | mps << 16],
                _ => [0, 3 << 1 | ep_type << 3 | (ep.burst as u32) << 8 | mps << 16, BULK_AVG_TRB],
            };
            let mut ring = self.pipes[p].ring;
            ring.reset(self.bus, &mut self.dma);
            if ep.kind == EpKind::IsochOut {
                if self.iso_mem.is_none() {
                    let (Some(r), Some(b)) = (Ring::alloc(ISO_TRBS, self.bus, &mut self.dma), self.dma.alloc(ISO_BUF, 4096)) else {
                        self.free_pipes(slot.id);
                        return Err(Error::NoResources);
                    };
                    self.iso_mem = Some((r, b));
                }
                let Some((mut r, b)) = self.iso_mem else { return Err(Error::NoResources) };
                r.reset(self.bus, &mut self.dma);
                let ioc_every = match dev.speed {
                    Speed::High | Speed::Super => (8usize >> (ep.interval.clamp(1, 4) - 1)).max(1),
                    _ => 1,
                };
                self.iso = Some(Iso { pipe: p, ring: r, buf: b, head: 0, flight: VecDeque::new(), underruns: 0, missed: 0, errors: 0, ioc_every, sent: 0 });
                self.write_ep_context(dci, ctx, &r);
            }
            self.pipes[p] = Pipe {
                used: true,
                kind: ep.kind,
                slot: slot.id,
                dci,
                ring,
                buf: self.pipes[p].buf,
                len: mps as usize,
                ctx,
                td: [0; TD_TRBS],
                ends: [0; TD_TRBS],
                trbs: 0,
                state: PipeState::Idle,
                stash: [0; STASH * STASH_DEPTH],
                stashed: [NOTHING; STASH_DEPTH],
                stash_head: 0,
                stash_count: 0,
            };
            if ep.kind == EpKind::IsochIn {
                self.feedback = Some(Feedback { pipe: p, value: [0; 4], len: 0, count: 0, done: 0, running: false });
            }
            pipes[i] = p as u8;
            add |= 1 << dci;
            slot.entries = slot.entries.max(dci);
            if ep.kind != EpKind::IsochOut {
                self.write_ep_context(dci, ctx, &ring);
            }
        }
        self.dma.write32(self.input + 4, add);
        // A device with an endpoint that polls answers a person, so its
        // interrupter must not sit on the bulk moderation interval: IMOD 0 there
        // (xHCI 1.2 section 5.5.2.2), which costs one interrupt per report - and
        // a keyboard at 8 ms reports is 125 interrupts a second on a core that
        // has nothing else to do, against a 40 us delay on every keystroke.
        // Bulk-only devices keep the moderation `program_interrupters` wrote.
        // Only when there is more than one interrupter: with one, moderating it
        // would delay command completions, which is what the Pi has always done
        // by leaving IMOD at zero.
        if self.intr_count > 1 && endpoints.iter().any(|e| e.kind == EpKind::Interrupt) {
            self.set_moderation(slot.interrupter, 0);
        }
        self.write_slot_context(self.input + self.ctx, dev, slot.entries, slot.hub, slot.interrupter);
        if let Err(e) = self.command(self.bus.at(self.input), TRB_CONFIGURE_ENDPOINT << 10 | (slot.id as u32) << 24) {
            self.free_pipes(slot.id);
            return Err(e);
        }
        self.slots[index] = slot;
        Ok(pipes)
    }

    fn set_hub(&mut self, dev: &DeviceInfo, hub: HubParams) -> Result<(), Error> {
        let index = dev.index as usize;
        let slot = self.slot_of(dev)?;
        self.dma.zero(self.input, self.ctx * 33);
        self.dma.write32(self.input + 4, 1);
        self.write_slot_context(self.input + self.ctx, dev, slot.entries, Some(hub), slot.interrupter);
        self.command(self.bus.at(self.input), TRB_CONFIGURE_ENDPOINT << 10 | (slot.id as u32) << 24)?;
        self.slots[index].hub = Some(hub);
        Ok(())
    }

    fn poll_pipe(&mut self, pipe: u8, buf: &mut [u8], _now: u64) -> Poll {
        let Some(&p) = self.pipes.get(pipe as usize) else { return Poll::Failed(Error::Gone) };
        if !p.used || p.kind != EpKind::Interrupt {
            return Poll::Failed(Error::Gone);
        }
        // The state of an interrupt pipe says whether a token is in front of the
        // endpoint; the reports it has brought back are in the queue, and a report
        // is read from there whether or not the state changed since last time. That
        // is the whole handover, and it is why nothing here queues on the way out:
        // a second token on a ring with room for one overwrites the first, and the
        // endpoint is only ever unarmed by a failure.
        // The imitation of the 5070 has a reader that is late for 60 ms of every
        // second, as behind a busy core 0: the queue overflows while the mouse moves.
        #[cfg(all(feature = "wyse-likedell", target_os = "none"))]
        if p.stash_count > 0 && crate::timer::ticks_to_us(_now) % 1_000_000 < 60_000 {
            return Poll::Pending;
        }
        if p.stash_count > 0 {
            let slot = stash_slot(p.stash_head, 0);
            let base = slot * STASH;
            // The length is the one the completion recorded for THIS report.
            // Truncating it by the residual of whichever completion last set the
            // pipe's state would cut an older report down to a newer one's size,
            // and a keyboard report cut short is a key missed.
            let n = (p.stashed[slot] as usize).min(buf.len()).min(STASH);
            buf[..n].copy_from_slice(&p.stash[base..base + n]);
            let p = &mut self.pipes[pipe as usize];
            p.stashed[slot] = NOTHING;
            p.stash_head = p.stash_head.wrapping_add(1);
            p.stash_count -= 1;
            return Poll::Data(n);
        }
        match p.state {
            PipeState::Pending => Poll::Pending,
            PipeState::Idle => {
                // Nothing outstanding and nothing waiting: the endpoint goes back on
                // the bus here. One descriptor, not two - a second token in front of
                // an endpoint that reports state rather than events brings back a
                // duplicate of a state already seen, out of order with the first, and
                // that reads to the input layer as a key pressed twice. Measured: with
                // two the repeated-character floods got longer, not shorter.
                self.queue(pipe as usize);
                Poll::Pending
            }
            // What is left is a completion that came back with an error, the only
            // way an interrupt pipe ends up with nothing in front of it.
            PipeState::Done(code, _) => {
                self.recover(p.slot, p.dci, p.ring);
                self.pipes[pipe as usize].state = PipeState::Idle;
                Poll::Failed(if code == CODE_STALL { Error::Stall } else { Error::Transfer(code) })
            }
        }
    }

    fn bulk_start(&mut self, pipe: u8, addr: usize, len: usize) -> Result<(), Error> {
        let i = pipe as usize;
        let Some(mut p) = self.pipes.get(i).copied().filter(|p| p.used && matches!(p.kind, EpKind::BulkIn | EpKind::BulkOut)) else {
            return Err(Error::Gone);
        };
        let mut parts = [(0usize, 0usize); TD_TRBS];
        let (mut n, mut at) = (0, 0);
        loop {
            let a = addr + at;
            let take = (len - at).min(TRB_SPAN - (a & (TRB_SPAN - 1)));
            if n == TD_TRBS {
                return Err(Error::NoResources);
            }
            parts[n] = (a, take);
            n += 1;
            at += take;
            if at >= len {
                break;
            }
        }
        let mps = p.len.max(1);
        let mut end = 0;
        for (k, &(a, take)) in parts[..n].iter().enumerate() {
            end += take;
            let last = k + 1 == n;
            let td_size = if last { 0 } else { (len - end).div_ceil(mps).min(31) as u32 };
            let control = TRB_NORMAL << 10 | TRB_ISP | if last { TRB_IOC } else { TRB_CHAIN };
            let status = trb_interrupter(take as u32 | td_size << 17, slot_interrupter(p.slot, self.intr_count));
            let trb = p.ring.push(self.bus.at(a), status, control, &mut self.dma);
            p.td[k] = self.bus.at(trb);
            p.ends[k] = end as u32;
        }
        p.trbs = n as u8;
        p.state = PipeState::Pending;
        self.pipes[i] = p;
        self.ring_doorbell(p.slot, p.dci);
        Ok(())
    }

    fn bulk_poll(&mut self, pipe: u8) -> Poll {
        self.drain();
        let i = pipe as usize;
        let Some(p) = self.pipes.get(i).copied().filter(|p| p.used) else { return Poll::Failed(Error::Gone) };
        match p.state {
            PipeState::Pending => Poll::Pending,
            PipeState::Idle => Poll::Failed(Error::Protocol),
            PipeState::Done(code, actual) => {
                self.pipes[i].state = PipeState::Idle;
                match code {
                    CODE_SUCCESS | CODE_SHORT => Poll::Data(actual),
                    CODE_STALL => Poll::Failed(Error::Stall),
                    code => Poll::Failed(Error::Transfer(code)),
                }
            }
        }
    }

    fn bulk_cancel(&mut self, pipe: u8) {
        let i = pipe as usize;
        let Some(p) = self.pipes.get(i).copied().filter(|p| p.used && matches!(p.kind, EpKind::BulkIn | EpKind::BulkOut)) else { return };
        if p.state == PipeState::Pending {
            self.pipes[i].state = PipeState::Idle;
            self.recover(p.slot, p.dci, p.ring);
        }
        self.pipes[i].state = PipeState::Idle;
    }

    fn bulk_reset(&mut self, pipe: u8) {
        let i = pipe as usize;
        let Some(p) = self.pipes.get(i).copied().filter(|p| p.used && matches!(p.kind, EpKind::BulkIn | EpKind::BulkOut)) else { return };
        self.pipes[i].state = PipeState::Idle;
        let ep = (p.slot as u32) << 24 | (p.dci as u32) << 16;
        let _ = self.command(0, TRB_RESET_ENDPOINT << 10 | ep);
        let _ = self.command(0, TRB_STOP_ENDPOINT << 10 | ep);
        let mut ring = p.ring;
        ring.reset(self.bus, &mut self.dma);
        self.pipes[i].ring = ring;
        let Some(index) = self.slots.iter().position(|s| s.id == p.slot) else { return };
        let context = self.slots[index].context;
        self.dma.zero(self.input, self.ctx * 33);
        self.dma.write32(self.input, 1 << p.dci);
        self.dma.write32(self.input + 4, 1 | 1 << p.dci);
        for k in 0..4 {
            self.dma.write32(self.input + self.ctx + 4 * k, self.dma.read32(context + 4 * k));
        }
        self.write_ep_context(p.dci, p.ctx, &ring);
        if self.command(self.bus.at(self.input), TRB_CONFIGURE_ENDPOINT << 10 | (p.slot as u32) << 24).is_err() {
            let _ = self.command(ring.dequeue(self.bus), TRB_SET_DEQUEUE << 10 | ep);
        }
    }

    fn port_present(&self, port: u8) -> bool {
        let sc = self.dma.read32(self.portsc(port));
        sc & (PORT_CCS | PORT_PED) == PORT_CCS | PORT_PED && sc & PORT_CSC == 0
    }

    fn release(&mut self, dev: &DeviceInfo) {
        let index = dev.index as usize;
        let slot = self.slots[index];
        if slot.id == 0 || slot.id != dev.address {
            return;
        }
        self.free_pipes(slot.id);
        let _ = self.command(0, TRB_DISABLE_SLOT << 10 | (slot.id as u32) << 24);
        self.dma.write64(self.dcbaa + 8 * slot.id as usize, 0);
        self.slots[index].id = 0;
    }

    fn service(&mut self) -> bool {
        self.drain();
        core::mem::take(&mut self.port_event)
    }

    /// Drain the interrupter the message named, which is the whole reason the
    /// interrupt happened. Everything else a poll does - walking the root ports,
    /// reading pipes, enumerating - belongs to the core that runs the bus layer,
    /// because that is the core the lock protecting it is held on.
    fn irq_service(&mut self, n: u8) -> Option<(u64, bool)> {
        Some(self.service_from_irq(n))
    }

    fn interrupts_live(&self) -> bool {
        self.interrupts_enabled()
    }

    /// The interrupt path's registers, as a boot report: which interrupters are
    /// enabled, which the controller says are pending, where each event ring's
    /// dequeue pointer stands. The shortest way to tell "the controller never
    /// raised" from "the message never arrived".
    #[cfg(feature = "wyse")]
    fn interrupt_debug(&mut self) -> alloc::string::String {
        use alloc::string::String;
        use core::fmt::Write;
        let mut out = String::new();
        // What the caps line used to say at boot, in the one place a reader goes
        // to ask about a controller: the port split is recomputed from the masks
        // the driver keeps, so nothing had to be stored to say it again.
        let hcc1 = self.hccparams1;
        let mut usb2 = 0u32;
        for port in 1..=self.ports.min(32) {
            if self.usb3 & (1 << port.min(31)) == 0 {
                usb2 |= 1 << port.min(31);
            }
        }
        let _ = write!(
            out,
            "  {} ports, USB 2 on {}, USB 3 on {}, port power switching {}, HCCPARAMS1 {hcc1:#x}, rings {}",
            self.ports,
            port_list(usb2),
            port_list(self.usb3),
            if hcc1 & (1 << 3) != 0 { "yes" } else { "no" },
            if dma_limit(hcc1) == u64::MAX { "anywhere in memory" } else { "below 4 GiB" }
        );
        out.push('\n');
        for n in 0..self.interrupters() as usize {
            let at = self.rt + interrupter(n);
            let iman = self.dma.read32(at + ir::IMAN);
            let imod = self.dma.read32(at + ir::IMOD);
            let erstsz = self.dma.read32(at + ir::ERSTSZ);
            let erdp = self.dma.read64(at + ir::ERDP);
            let frames = (imod & 0xFFFF) * 32 / 1000;
            let _ = writeln!(
                out,
                "  interrupter {n}: MAN {iman:08x} enabled {} pending {} IMOD {imod:08x} (~{frames} ms) ERSTSZ {erstsz} ERDP {erdp:x}",
                iman & 2 != 0,
                iman & 1 != 0
            );
        }
        let _ = write!(
            out,
            "  USBCMD {:08x} USBSTS {:08x} CRCR {:x} DCBAAP {:x} CONFIG {:08x} {} report(s) taken, {} pushed the oldest out, live {} port 1 {:08x}",
            self.dma.read32(self.op + OP_USBCMD),
            self.dma.read32(self.op + OP_USBSTS),
            self.dma.read64(self.op + OP_CRCR) & !0xF,
            self.dma.read64(self.op + OP_DCBAAP),
            self.dma.read32(self.op + OP_CONFIG),
            self.input_events,
            self.stash_full,
            self.interrupt_live,
            self.dma.read32(self.op + OP_PORTSC)
        );
        if !self.vectors.is_empty() {
            // The register dump's last line carries no newline of its own.
            out.push('\n');
            out.push_str(&self.vectors);
        }
        out
    }

    fn next_wake(&self, now: u64) -> Option<u64> {
        let polled = self.pipes.iter().any(|p| p.used && p.kind == EpKind::Interrupt);
        match (polled, self.interrupts_enabled()) {
            // Interrupts live: the event is the wake, including the report this
            // driver has asked for and not yet got. Polling an armed endpoint at
            // its own cadence was measured at every single idle wake of the
            // bootstrap core, which is the work the interrupt path exists to
            // remove. What is left is the net under a lost interrupt - a masked
            // entry, a message swallowed while a core was not ready for it -
            // which costs one pass a quarter second and turns a stall that would
            // be permanent into one that is at least visible.
            (true, true) => Some(now + timer::us_to_ticks(SAFETY_POLL_US)),
            // Polled: the cadence this driver has always used.
            (true, false) => Some(now + timer::us_to_ticks(POLL_INTERVAL_US)),
            (false, _) => None,
        }
    }

    fn iso_space(&mut self, pipe: u8) -> Option<(usize, usize)> {
        self.drain();
        let mps = self.pipes.get(pipe as usize).filter(|p| p.used && p.kind == EpKind::IsochOut)?.len;
        let iso = self.iso.as_ref().filter(|i| i.pipe == pipe as usize)?;
        Some((iso.room(mps), iso.flight.len()))
    }

    fn iso_send(&mut self, pipe: u8, data: &[u8]) -> Result<(), Error> {
        let p = self.pipes.get(pipe as usize).copied().filter(|p| p.used && p.kind == EpKind::IsochOut).ok_or(Error::Gone)?;
        let bus = self.bus;
        let iso = self.iso.as_mut().filter(|i| i.pipe == pipe as usize).ok_or(Error::Gone)?;
        if data.len() > p.len || iso.room(p.len) == 0 {
            return Err(Error::NoResources);
        }
        let at = iso.place(data.len());
        self.dma.copy_in(iso.buf + at, data);
        iso.sent = iso.sent.wrapping_add(1);
        let ioc = if iso.sent.is_multiple_of(iso.ioc_every) { TRB_IOC } else { 0 };
        let trb = iso.ring.push(bus.at(iso.buf + at), data.len() as u32, TRB_ISOCH << 10 | TRB_SIA | ioc, &mut self.dma);
        iso.flight.push_back((bus.at(trb), at, data.len()));
        self.ring_doorbell(p.slot, p.dci);
        Ok(())
    }

    fn iso_stop(&mut self, pipe: u8) {
        let Some(p) = self.pipes.get(pipe as usize).copied().filter(|p| p.used && p.kind == EpKind::IsochOut) else { return };
        let ep = (p.slot as u32) << 24 | (p.dci as u32) << 16;
        let _ = self.command(0, TRB_STOP_ENDPOINT << 10 | ep);
        let bus = self.bus;
        let Some(iso) = self.iso.as_mut().filter(|i| i.pipe == pipe as usize) else { return };
        iso.ring.reset(bus, &mut self.dma);
        iso.flight.clear();
        iso.head = 0;
        iso.sent = 0;
        let dequeue = iso.ring.dequeue(bus);
        let _ = self.command(dequeue, TRB_SET_DEQUEUE << 10 | ep);
    }

    fn iso_report(&self, pipe: u8) -> Option<(u32, u32, u32)> {
        self.iso.as_ref().filter(|i| i.pipe == pipe as usize).map(|i| (i.underruns, i.missed, i.errors))
    }

    fn audio_class2(&self) -> bool {
        true
    }

    fn feedback_start(&mut self, pipe: u8) -> bool {
        let Some(fb) = self.feedback.as_mut().filter(|f| f.pipe == pipe as usize && self.pipes[f.pipe].used) else { return false };
        fb.running = true;
        fb.done = self.pipes[fb.pipe].ring.enqueue;
        fb.count = 0;
        fb.len = 0;
        self.feedback_fill();
        true
    }

    fn feedback_value(&mut self, pipe: u8) -> Option<([u8; 4], usize, u32)> {
        self.drain();
        self.feedback.as_ref().filter(|f| f.pipe == pipe as usize && f.count > 0).map(|f| (f.value, f.len, f.count))
    }

    fn feedback_stop(&mut self, pipe: u8) {
        let Some(fb) = self.feedback.as_mut().filter(|f| f.pipe == pipe as usize) else { return };
        fb.running = false;
        fb.done = 0;
        let p = self.pipes[pipe as usize];
        if !p.used {
            return;
        }
        let ep = (p.slot as u32) << 24 | (p.dci as u32) << 16;
        let _ = self.command(0, TRB_STOP_ENDPOINT << 10 | ep);
        let mut ring = p.ring;
        ring.reset(self.bus, &mut self.dma);
        self.pipes[pipe as usize].ring = ring;
        let _ = self.command(ring.dequeue(self.bus), TRB_SET_DEQUEUE << 10 | ep);
    }
}

impl Xhci {
    /// Register an async command for device `index`: the dispatch loop
    /// matches its completion by the TRB address recorded here.
    fn take_command(&mut self, index: usize, trb_param: u64) {
        self.cmd_wait[index] = true;
        self.cmd_param[index] = trb_param;
        self.cmd_code[index] = 0;
        self.cmd_slot[index] = 0;
        self.cmd_done[index] = false;
    }

    /// The command registered for this device: `Some` is its answer, code and
    /// slot.
    fn command_answer(&mut self, index: usize) -> Option<(u8, u8)> {
        if !self.cmd_done[index] {
            return None;
        }
        self.cmd_done[index] = false;
        Some((self.cmd_code[index], self.cmd_slot[index]))
    }

    /// Take everything waiting, without waiting for it. Interrupter 0 carries
    /// the command completions and port changes of whoever is holding the
    /// controller, so it is always drained here. The other interrupters belong
    /// to the cores their messages name and are drained there first; doing it
    /// here as well is what makes a skipped interrupt - one that arrived while
    /// this core held the lock - cost a poll instead of the event, and every
    /// drain runs under the same lock, so taking an event twice over is
    /// impossible. A Pi has one interrupter, so this is the one call it made
    /// before.
    fn drain(&mut self) {
        for n in 0..self.intr_count {
            self.service_interrupter(n);
        }
    }

    fn write_ep_context(&mut self, dci: u8, ctx: [u32; 3], ring: &Ring) {
        let at = self.input + (dci as usize + 1) * self.ctx;
        self.dma.write32(at, ctx[0]);
        self.dma.write32(at + 4, ctx[1]);
        self.dma.write64(at + 8, ring.dequeue(self.bus));
        self.dma.write32(at + 16, ctx[2]);
    }

    fn queue(&mut self, pipe: usize) {
        let mut p = self.pipes[pipe];
        let target = slot_interrupter(p.slot, self.intr_count);
        p.ring.push(self.bus.at(p.buf), trb_interrupter(p.len as u32, target), TRB_NORMAL << 10 | TRB_ISP | TRB_IOC, &mut self.dma);
        p.state = PipeState::Pending;
        self.pipes[pipe] = p;
        self.ring_doorbell(p.slot, p.dci);
    }

    fn feedback_event(&mut self, event: &Event) {
        let Some(mut fb) = self.feedback.take() else { return };
        let p = self.pipes[fb.pipe];
        if fb.running {
            let base = self.bus.at(p.ring.base);
            let index = event.param.checked_sub(base).map(|d| d as usize / TRB).filter(|&i| i + 1 < p.ring.trbs);
            match (event.code(), index) {
                (CODE_RING_UNDERRUN | CODE_RING_OVERRUN, _) => fb.done = p.ring.enqueue,
                (code, Some(i)) => {
                    fb.done = (i + 1) % (p.ring.trbs - 1);
                    let asked = p.len.min(FB_SLOT);
                    let got = asked.saturating_sub(event.residual()).min(4);
                    if matches!(code, CODE_SUCCESS | CODE_SHORT) && got >= 3 {
                        let mut v = [0u8; 4];
                        self.dma.copy_out(p.buf + i * FB_SLOT, &mut v[..got]);
                        fb.value = v;
                        fb.len = got;
                        fb.count = fb.count.wrapping_add(1).max(1);
                    }
                }
                _ => {}
            }
        }
        self.feedback = Some(fb);
        self.feedback_fill();
    }

    fn feedback_fill(&mut self) {
        let Some(fb) = self.feedback.take() else { return };
        let mut p = self.pipes[fb.pipe];
        let mut queued = false;
        let usable = p.ring.trbs.saturating_sub(1).max(1);
        while fb.running && p.used && (p.ring.enqueue + usable - fb.done) % usable < FB_QUEUE.min(usable - 1) {
            let at = p.buf + p.ring.enqueue * FB_SLOT;
            p.ring.push(self.bus.at(at), p.len.min(FB_SLOT) as u32, TRB_ISOCH << 10 | TRB_SIA | TRB_IOC, &mut self.dma);
            queued = true;
        }
        self.pipes[fb.pipe] = p;
        self.feedback = Some(fb);
        if queued {
            self.ring_doorbell(p.slot, p.dci);
        }
    }

    fn free_pipes(&mut self, slot: u8) {
        if self.iso.as_ref().is_some_and(|i| self.pipes[i.pipe].used && self.pipes[i.pipe].slot == slot) {
            self.iso = None;
        }
        if self.feedback.as_ref().is_some_and(|f| self.pipes[f.pipe].used && self.pipes[f.pipe].slot == slot) {
            self.feedback = None;
        }
        for p in self.pipes.iter_mut().filter(|p| p.used && p.slot == slot) {
            p.used = false;
            p.state = PipeState::Idle;
        }
    }
}

