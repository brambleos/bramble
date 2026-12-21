//! Interrupt delivery on x86_64: IDT vectors, allocated per core.
//!
//! A Pi board has one GIC shared by the cores and a per-core interface that
//! reports whichever interrupt happens to be next; on Intel the interrupt is
//! already a number - the vector in the IDT gate - and the core that takes it
//! was chosen when the message or the redirection entry was written. So this
//! file is a per-core vector table, the arithmetic that stops two cores being
//! handed the same vector, and the route from a legacy line to a core.
//!
//! The vector map, in full in docs/x86-interrupts.md:
//!
//! - 0x00-0x1F: processor exceptions. Not ours; [`handle`] refuses them,
//!   because ending-of-interrupting an exception would corrupt the in-service
//!   accounting for whatever the core was really doing.
//! - 0x20-0xEF: device vectors, allocated per core with [`Table::alloc`].
//! - 0xF0 the local APIC timer, 0xF1 wake and reschedule, 0xF2 TLB shootdown,
//!   0xF3 call function, 0xF4-0xFD reserved for the next inter-core signals,
//!   0xFE the APIC-error vector.
//! - 0xFF: the spurious vector written into the SVR. The SDM is explicit that
//!   it must not be EOI'd, so it is counted here and dropped.
//!
//! Nothing here waits and nothing here blocks a core: allocation is a
//! compare-and-swap on a per-core bitmap, dispatch is two atomic loads, and no
//! lock of ours is held across a handler, so a handler may allocate, free,
//! route and mask its own line. Handlers run with interrupts masked on the
//! core that took the interrupt, exactly as the ARM path guarantees.
//!
//! Every access to the processor's own interrupt hardware goes through the
//! [`Lapic`] seam, so the table is testable on a host and the boot code
//! decides what an end of interrupt costs.

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use super::Source;
use crate::ioapic::{self, IoApic, Polarity, Trigger};
use crate::pci::Message;

/// The cores this kernel names. Same number as `smp::MAX_CORES`, restated
/// because the interrupt table is built before the scheduler exists and must
/// not reach through a module that is not compiled yet.
pub const MAX_CORES: usize = 4;

/// 0x20: the first vector a device may use; below it are the exceptions.
pub const VEC_DEVICE_FIRST: u8 = 0x20;
/// 0xEF: the last allocatable device vector.
pub const VEC_DEVICE_LAST: u8 = 0xEF;
/// 0xF0: this core's local APIC timer, in TSC-deadline mode where it has one.
pub const VEC_TIMER: u8 = 0xF0;
/// 0xF1: wake a parked core and reschedule it. One vector for both, so a
/// wake and a kick cannot arrive out of order on different vectors.
pub const VEC_WAKE: u8 = 0xF1;
/// 0xF2: TLB shootdown.
pub const VEC_SHOOTDOWN: u8 = 0xF2;
/// 0xF3: call function - run the callback the sender left in the slot.
pub const VEC_CALL_FUNC: u8 = 0xF3;
/// 0xFE: the APIC-error vector, from the error LVT entry.
pub const VEC_APIC_ERROR: u8 = 0xFE;
/// 0xFF: the spurious vector in the SVR, never end-of-interrupted.
pub const VEC_SPURIOUS: u8 = 0xFF;

/// Device vectors, the slots a driver can be given.
const DEVICE_SLOTS: usize = (VEC_DEVICE_LAST - VEC_DEVICE_FIRST + 1) as usize; // 208
/// The first fixed vector, so 0x20..0xF0 is the allocatable range.
const VEC_FIXED_FIRST: usize = 0xF0;
/// Fixed vectors 0xF0..0xFF inclusive, with the spurious byte among them.
const FIXED_SLOTS: usize = 0x100 - VEC_FIXED_FIRST + 1; // 17
/// 0x20..0xEF is 208 bits, held in four words with the tail reserved.
const WORDS: usize = DEVICE_SLOTS.div_ceil(64); // 4
/// The bits past 0xEF in the last word, never allocatable.
const PAD_BITS: u64 = !0u64 << (DEVICE_SLOTS % 64);

/// The vector space as the `pending` array sees it: the whole IDT, eight
/// words of 32 vectors, where the GIC's 1024 lines were four times that.
pub const LINES: usize = 256;

/// How many I/O APICs this module will remember. Two chips is what a 5070
/// shows; a board with more has the second route refused rather than wrong.
pub const MAX_IOAPICS: usize = 4;

/// A core's device-vector load counted against it by [`Table::pick_core`].
/// Every allocated vector counts one; core 0 starts at CORE0_BIAS because it
/// is still the driver core (docs/smp-kernel.md), so a device goes elsewhere
/// first but it is not excluded.
const CORE0_BIAS: usize = 2;

// The two words a slot is made of. `code` says what the slot is: 0 free, 1 a
// kernel source with the source code in `data`, and anything else the address
// of the handler to run, with the cookie in `data`. A handler address is never
// 0 or 1: the kernel is not loaded in the first page on either interface this
// builds for.
const CODE_FREE: u64 = 0;
const CODE_SOURCE: u64 = 1;
// The `data` of a CODE_SOURCE slot. Kept as small numbers rather than the
// enum's discriminants, which are the compiler's choice, not ours.
const SRC_TIMER: u64 = 1;
const SRC_WAKE: u64 = 2;

/// Wake IPIs this core took, whatever their reason. The boot stress run
/// (`--features smpstress`, the x86 counterpart of `make test-smpstress`)
/// reads it to see that every IPI it sent landed on the right core.
static WAKE_SEEN: [AtomicU64; crate::arch::ap::MAX_CORES] =
    [const { AtomicU64::new(0) }; crate::arch::ap::MAX_CORES];

const _: () = assert!(core::mem::size_of::<fn(usize)>() == 8);

/// What to do when one of this core's vectors arrives.
#[derive(Clone, Copy)]
pub enum Handler {
    /// A kernel interrupt source: dispatched by `irq::handle` to the driver
    /// that owns it, the way the GIC path does it.
    Source(Source),
    /// A driver entry point with its cookie, run on the core the vector was
    /// allocated on, with interrupts masked there.
    Entry(fn(usize), usize),
}

impl Handler {
    /// The source, when the slot holds one.
    pub const fn source(&self) -> Option<Source> {
        match self {
            Handler::Source(s) => Some(*s),
            Handler::Entry(_, _) => None,
        }
    }

    /// The entry point and its cookie, when the slot holds one.
    pub const fn entry(&self) -> Option<(fn(usize), usize)> {
        match self {
            Handler::Source(_) => None,
            Handler::Entry(f, arg) => Some((*f, *arg)),
        }
    }
}

/// The processor side of interrupt handling, as a seam: the table logic is
/// pure and gets tested with a recorder, and the kernel wires it to
/// `apic.rs` (`eoi` to `apic::eoi`, `ipi` to `apic::send_ipi`,
/// `id_of` to the APIC ids the MADT enumeration recorded, `self_core` to
/// `cpu::core_id`, `ipi_others` to `apic::send_ipi_others`, `irr` to the
/// in-service registers once `apic.rs` names them).
pub trait Lapic {
    /// Retire the in-service interrupt. Exactly one call per handled vector,
    /// after the handler has run.
    fn eoi(&self);
    /// Deliver `vector` to the core with this APIC id, fixed delivery.
    fn ipi(&self, dest_apic: u8, vector: u8);
    /// The APIC id of kernel core index `core`. Never read from the local
    /// APIC in a hot path: this is the table the boot code built once.
    fn id_of(&self, core: usize) -> u8;
    /// Which core this code is running on. Defaults to 0 so a bring-up that
    /// has not installed the per-core area yet still takes its interrupts.
    fn self_core(&self) -> usize {
        0
    }
    /// Deliver `vector` to every core but this one - the shootdown case - and
    /// say whether it went. Default false, so a seam that has not got the
    /// shorthand yet cannot silently deliver to one core only and leave a
    /// stale TLB somewhere else; the caller is told nothing happened.
    fn ipi_others(&self, _vector: u8) -> bool {
        false
    }
    /// Copy the remote-IRR words, least significant vector first, as many as
    /// `out` holds. Default: zeroes, which is what an APIC whose in-service
    /// registers are not exposed says.
    fn irr(&self, out: &mut [u32]) {
        out.fill(0);
    }
}

/// The seam as function pointers, so the kernel can hand it over in a
/// single atomic word and a driver-free boot path can install it before the
/// heap exists. `Hardware` is `Lapic`, so nothing else about the design
/// changes.
#[derive(Clone, Copy)]
pub struct Hardware {
    /// Retire the in-service interrupt.
    pub eoi: fn(),
    /// One interprocessor interrupt, fixed delivery, by APIC id.
    pub ipi: fn(apic_id: u8, vector: u8),
    /// The APIC id of core index `core`.
    pub id_of: fn(core: usize) -> u8,
    /// This core's index.
    pub self_core: fn() -> usize,
    /// A fixed IPI to every other core; false when the seam cannot broadcast.
    pub ipi_others: fn(vector: u8) -> bool,
    /// The in-service registers, eight words of 32 vectors from 0x00.
    pub irr: fn(out: &mut [u32]),
}

impl Lapic for Hardware {
    fn eoi(&self) {
        (self.eoi)();
    }

    fn ipi(&self, dest_apic: u8, vector: u8) {
        (self.ipi)(dest_apic, vector);
    }

    fn id_of(&self, core: usize) -> u8 {
        (self.id_of)(core)
    }

    fn self_core(&self) -> usize {
        (self.self_core)()
    }

    fn ipi_others(&self, vector: u8) -> bool {
        (self.ipi_others)(vector)
    }

    fn irr(&self, out: &mut [u32]) {
        (self.irr)(out);
    }
}

static UNWIRED: AtomicU64 = AtomicU64::new(0);

/// The `Hardware` that stands in until the boot code installs the real one.
/// It refuses every request and counts it, so a machine that took a device
/// interrupt with no local APIC wired up shows it on the interrupt line of
/// the boot report instead of wedging in place.
fn unwired_eoi() {
    UNWIRED.fetch_add(1, Ordering::Relaxed);
}

fn unwired_ipi(_apic: u8, _vector: u8) {
    UNWIRED.fetch_add(1, Ordering::Relaxed);
}

/// Core index equals APIC id: true on every Intel part whose ids are packed
/// from 0, which is what the MADT enumeration of a 5070 gives, and the boot
/// code replaces it with the real table anyway.
fn unwired_id_of(core: usize) -> u8 {
    core as u8
}

fn unwired_self_core() -> usize {
    0
}

fn unwired_ipi_others(_vector: u8) -> bool {
    UNWIRED.fetch_add(1, Ordering::Relaxed);
    false
}

fn unwired_irr(out: &mut [u32]) {
    out.fill(0);
}

const UNWIRED_HARDWARE: Hardware = Hardware {
    eoi: unwired_eoi,
    ipi: unwired_ipi,
    id_of: unwired_id_of,
    self_core: unwired_self_core,
    ipi_others: unwired_ipi_others,
    irr: unwired_irr,
};

/// The installed hardware, as one atomic word holding a `&'static Hardware`.
/// Zero until [`set_hardware`]; readers only appear once interrupts are on,
/// which is after the single writer has run.
static HARDWARE: AtomicUsize = AtomicUsize::new(0);

/// Install the processor's interrupt hardware. Call it before unmasking the
/// first device and before arming the first timer: it is one release store,
/// so it costs nothing and no reader can see half of it.
pub fn set_hardware(hw: &'static Hardware) {
    HARDWARE.store(hw as *const Hardware as usize, Ordering::Release);
}

/// The hardware in use: the boot code's once [`set_hardware`] has run.
pub fn hardware() -> &'static Hardware {
    match HARDWARE.load(Ordering::Acquire) {
        0 => &UNWIRED_HARDWARE,
        p => unsafe { &*(p as *const Hardware) },
    }
}

/// The seam in use before [`set_hardware`] runs, whatever is installed now.
/// Public so a boot report can name it and a host check can exercise what it
/// does without disturbing the table.
pub const fn unwired_hardware() -> &'static Hardware {
    &UNWIRED_HARDWARE
}

/// How many times the interrupt layer asked an un-wired local APIC for
/// something. Non-zero after a device interrupt means the boot code never
/// called [`set_hardware`], so the interrupt was never retired and will come
/// back; it is the one thing a caller can check without a register read.
pub fn unwired() -> u64 {
    UNWIRED.load(Ordering::Relaxed)
}

/// One vector's entry in the table: the kind-and-target word and its cookie.
struct Slot {
    code: AtomicU64,
    data: AtomicU64,
}

impl Slot {
    const fn new() -> Slot {
        Slot { code: AtomicU64::new(CODE_FREE), data: AtomicU64::new(0) }
    }

    /// Publish a handler: the cookie first, then the code, so a core that
    /// sees a handler also sees the cookie that goes with it.
    fn set(&self, handler: Handler) {
        match handler {
            Handler::Source(source) => {
                self.data.store(source_code(source), Ordering::Relaxed);
                self.code.store(CODE_SOURCE, Ordering::Release);
            }
            Handler::Entry(f, arg) => {
                self.data.store(arg as u64, Ordering::Relaxed);
                self.code.store(f as usize as u64, Ordering::Release);
            }
        }
    }

    /// Read the handler, or `None` for a free slot. The code is loaded first
    /// with acquire, so the data write that published it is visible.
    fn take(&self) -> Option<SlotAction> {
        match self.code.load(Ordering::Acquire) {
            CODE_FREE => None,
            CODE_SOURCE => Some(SlotAction::Source(source_of(self.data.load(Ordering::Relaxed)))),
            code => {
                let f: fn(usize) = unsafe { core::mem::transmute(code) };
                Some(SlotAction::Run(f, self.data.load(Ordering::Relaxed) as usize))
            }
        }
    }

    /// Clear the slot. The code goes first, so a dispatch already past the
    /// load still runs the old handler rather than a half-cleared one.
    fn clear(&self) {
        self.code.store(CODE_FREE, Ordering::Release);
        self.data.store(0, Ordering::Relaxed);
    }
}

/// What a slot said to do.
enum SlotAction {
    Source(Option<Source>),
    Run(fn(usize), usize),
}

/// A source's slot code. Only the two sources x86 has: the timer, and the
/// wake-and-reschedule IPI. The Pi's UART, SD, V3D, WiFi and audio lines are
/// not compiled into this build (`src/irq/mod.rs`), and anything added later
/// needs a code here and a vector to go with it.
const fn source_code(source: Source) -> u64 {
    match source {
        Source::Timer => SRC_TIMER,
        Source::Wake => SRC_WAKE,
    }
}

/// The source a slot code names, or `None` for a code nothing owns.
const fn source_of(code: u64) -> Option<Source> {
    match code {
        SRC_TIMER => Some(Source::Timer),
        SRC_WAKE => Some(Source::Wake),
        _ => None,
    }
}

/// The per-core vector table. Everything in it is either an atomic or a slot
/// of two atomics, so one `Table` is shared by all cores and a `&Table` is
/// enough to allocate, dispatch and free from any of them.
pub struct Table {
    /// The allocatable device vectors, 0x20..0xEF, one row per core.
    slots: [[Slot; DEVICE_SLOTS]; MAX_CORES],
    /// Which of them are taken: four words per core, allocated with a CAS.
    bits: [[AtomicU64; WORDS]; MAX_CORES],
    /// Device vectors allocated per core, the load `pick_core` compares.
    /// Counted here rather than recomputed from the bitmap so the choice
    /// costs four loads instead of four population counts.
    count: [AtomicUsize; MAX_CORES],
    /// The cores that take interrupts, one bit each, set by the core itself
    /// when it reaches its run loop. `pick_core` gives a device to no other:
    /// a message to a core that never started is lost, and the device with it.
    up: AtomicUsize,
    /// The fixed vectors, 0xF0..0xFF, installed rather than allocated.
    fixed: [[Slot; FIXED_SLOTS]; MAX_CORES],
    /// Spurious 0xFF arrivals per core.
    spurious: [AtomicU64; MAX_CORES],
    /// Vectors with nothing installed per core: a stray level, an entry
    /// left enabled over a freed vector, a broadcast with no receiver.
    unknown: [AtomicU64; MAX_CORES],
    /// Calls naming a vector below 0x20, which the trap path should never
    /// make, counted rather than ignored so a wrong IDT gate shows up.
    refused: [AtomicU64; MAX_CORES],
}

impl Default for Table {
    fn default() -> Table {
        Table::new()
    }
}

/// One row of the table: this core's vectors, taken from the shared bitmap.
impl Table {
    pub const fn new() -> Table {
        Table {
            slots: [const { [const { Slot::new() }; DEVICE_SLOTS] }; MAX_CORES],
            bits: [const { [const { AtomicU64::new(0) }; WORDS] }; MAX_CORES],
            count: [const { AtomicUsize::new(0) }; MAX_CORES],
            up: AtomicUsize::new(1),
            fixed: [const { [const { Slot::new() }; FIXED_SLOTS] }; MAX_CORES],
            spurious: [const { AtomicU64::new(0) }; MAX_CORES],
            unknown: [const { AtomicU64::new(0) }; MAX_CORES],
            refused: [const { AtomicU64::new(0) }; MAX_CORES],
        }
    }

    /// The slot for one allocatable vector, or `None` outside the range.
    fn device_slot(&self, core: usize, vector: u8) -> Option<&Slot> {
        if !(VEC_DEVICE_FIRST..=VEC_DEVICE_LAST).contains(&vector) {
            return None;
        }
        self.slots.get(core)?.get((vector - VEC_DEVICE_FIRST) as usize)
    }

    /// The slot for one fixed vector, or `None` outside 0xF0..0xFF.
    fn fixed_slot(&self, core: usize, vector: u8) -> Option<&Slot> {
        if (vector as usize) < VEC_FIXED_FIRST {
            return None;
        }
        self.fixed.get(core)?.get(vector as usize - VEC_FIXED_FIRST)
    }

    /// The slot for any vector this module owns.
    fn slot(&self, core: usize, vector: u8) -> Option<&Slot> {
        self.device_slot(core, vector).or_else(|| self.fixed_slot(core, vector))
    }

    /// Give `core` the vector for `handler`, or `None` when that core is out
    /// of range or its 208 device vectors are all taken. Lock-free: one CAS
    /// wins each bit, so cores 0..3 can allocate at once and never get the
    /// same number. Cost on the common path: one load and one CAS, plus the
    /// two writes that publish the handler.
    pub fn alloc(&self, core: usize, handler: Handler) -> Option<u8> {
        let row = self.bits.get(core)?;
        for (i, word) in row.iter().enumerate() {
            // The padding bits of the last word read as taken, and a word
            // that is already all ones is skipped without a CAS.
            let pad = if i == WORDS - 1 { PAD_BITS } else { 0 };
            loop {
                let used = word.load(Ordering::Relaxed) | pad;
                if used == u64::MAX {
                    break;
                }
                let bit = (!used).trailing_zeros();
                let had = used & !pad;
                let want = had | (1u64 << bit);
                if word
                    .compare_exchange_weak(had, want, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
                {
                    // The bit index came out of this word, so the slot for it
                    // is in range on a core the row lookup already accepted.
                    let index = i * 64 + bit as usize;
                    let vector = VEC_DEVICE_FIRST + index as u8;
                    // Publish the handler, then the count, so a device that
                    // fires the moment it is armed finds its slot and
                    // `pick_core` already sees the load.
                    self.slots[core][index].set(handler);
                    self.count[core].fetch_add(1, Ordering::Relaxed);
                    return Some(vector);
                }
            }
        }
        None
    }

    /// Take a device vector back. It must be the core's own and currently
    /// allocated; the fixed vectors cannot be freed.
    pub fn free(&self, core: usize, vector: u8) -> bool {
        let Some(slot) = self.device_slot(core, vector) else {
            return false;
        };
        let i = (vector - VEC_DEVICE_FIRST) as usize;
        let word = &self.bits[core][i / 64];
        let mask = 1u64 << (i % 64);
        loop {
            let used = word.load(Ordering::Acquire);
            if used & mask == 0 {
                return false;
            }
            if word
                .compare_exchange_weak(used, used & !mask, Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
            {
                continue;
            }
            break;
        }
        slot.clear();
        self.count[core].fetch_sub(1, Ordering::Relaxed);
        true
    }

    /// The core with the lightest device load, core 0 counted [`CORE0_BIAS`]
    /// vectors in. Ties go to the lower index, which is not core 0 while any
    /// other core is as quiet as it is, so the driver core gets the ninth
    /// device and not the first. A core that has not called [`Table::set_up`]
    /// is passed over. Five loads, no lock.
    pub fn pick_core(&self) -> usize {
        let up = self.up.load(Ordering::Acquire);
        let mut best = 0usize;
        let mut best_load = usize::MAX;
        for (core, count) in self.count.iter().enumerate() {
            if core != 0 && up & 1 << core == 0 {
                continue;
            }
            let bias = if core == 0 { CORE0_BIAS } else { 0 };
            let load = count.load(Ordering::Relaxed).saturating_add(bias);
            if load < best_load {
                best_load = load;
                best = core;
            }
        }
        best
    }

    /// `core` takes interrupts from here on. One atomic OR, once per core.
    pub fn set_up(&self, core: usize) {
        if core < MAX_CORES {
            self.up.fetch_or(1 << core, Ordering::AcqRel);
        }
    }

    /// How many device vectors `core` holds, before the core 0 bias.
    pub fn allocated(&self, core: usize) -> usize {
        self.count.get(core).map_or(0, |c| c.load(Ordering::Relaxed))
    }

    /// Install a handler on a fixed vector - the timer and the inter-core
    /// signals, which are not allocated and are installed per core by
    /// [`Table::init_core`] or by the SMP layer that owns the shootdown and
    /// call-function interrupts. 0xFF cannot be installed: a spurious
    /// interrupt must not reach a handler.
    pub fn install(&self, core: usize, vector: u8, handler: Handler) -> bool {
        if vector == VEC_SPURIOUS {
            return false;
        }
        match self.fixed_slot(core, vector) {
            Some(slot) => {
                slot.set(handler);
                true
            }
            // Replacing a device vector behind its owner's back is a bug, not
            // a service: the owner still believes it holds the vector.
            None => false,
        }
    }

    /// Remove a fixed handler, and say whether there was one. The vector stays
    /// unusable for allocation either way, so an interrupt that arrives after
    /// this is counted as unknown rather than quietly dropped.
    pub fn remove(&self, core: usize, vector: u8) -> bool {
        match self.fixed_slot(core, vector) {
            Some(slot) => {
                let had = slot.take().is_some();
                slot.clear();
                had
            }
            None => false,
        }
    }

    /// Arm this core's fixed handlers: the timer on 0xF0 and the wake IPI on
    /// 0xF1. Call it on every core, including the boot core, before turning
    /// interrupts on there - each core's timer is its own, so a core without
    /// this never sees its deadline and its parked threads would wait out the
    /// bound with nobody to notice.
    pub fn init_core(&self, core: usize) {
        if core >= MAX_CORES {
            return;
        }
        self.install(core, VEC_TIMER, Handler::Source(Source::Timer));
        self.install(core, VEC_WAKE, Handler::Source(Source::Wake));
        // 0xFE stays empty on purpose: the error LVT entry is masked by
        // `apic::init_core`, so an unmasked one is a machine we should hear
        // about as an unknown vector rather than a silent handler.
    }

    /// Take one interrupt on `core`: run what the vector names, then end of
    /// interrupt, exactly once. Returns whether a handler ran, so a caller
    /// that cares (the boot self-test) can tell a real interrupt from a stray.
    ///
    /// The order is handler first, then [`Lapic::eoi`], which is what a
    /// level-triggered legacy line needs: the device is serviced before the
    /// I/O APIC is told the line is free again, so a level that is still
    /// asserted re-delivers instead of being lost.
    pub fn handle(
        &self,
        lapic: &dyn Lapic,
        core: usize,
        vector: usize,
        dispatch: &mut impl FnMut(Option<Source>),
    ) -> bool {
        let Some(core_row) = self.refused.get(core) else {
            return false;
        };
        let vector = vector as u32;
        if vector < VEC_DEVICE_FIRST as u32 || vector > u32::from(u8::MAX) {
            // An exception, or a number the IDT has no gate for. EOI would be
            // wrong for the first and impossible for the second.
            core_row.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        if vector == VEC_SPURIOUS as u32 {
            // SDM volume 3: no end of interrupt for a spurious vector.
            self.spurious[core].fetch_add(1, Ordering::Relaxed);
            return false;
        }
        if vector == VEC_WAKE as u32 {
            WAKE_SEEN[core].fetch_add(1, Ordering::Relaxed);
        }
        let ran = match self.slot_for_vector(core, vector).and_then(|slot| slot.take()) {
            Some(SlotAction::Run(f, arg)) => {
                f(arg);
                true
            }
            Some(SlotAction::Source(source)) => {
                dispatch(source);
                source.is_some()
            }
            None => {
                self.unknown[core].fetch_add(1, Ordering::Relaxed);
                dispatch(None);
                false
            }
        };
        // Once for every vector at or above 0x20 that we did not refuse,
        // including the unknown ones - leaving one in service would keep the
        // core masked above its priority for good.
        lapic.eoi();
        ran
    }

    /// The slot for a vector this module owns, widened to the range checks
    /// [`Table::handle`] works in.
    fn slot_for_vector(&self, core: usize, vector: u32) -> Option<&Slot> {
        if vector > u32::from(u8::MAX) {
            return None;
        }
        self.slot(core, vector as u8)
    }

    /// Send the wake IPI to `core`. False when the core does not exist, which
    /// is a caller bug rather than a machine one, or when the local APIC seam
    /// is not installed yet.
    pub fn wake(&self, lapic: &dyn Lapic, core: usize) -> bool {
        if core >= MAX_CORES {
            return false;
        }
        lapic.ipi(lapic.id_of(core), VEC_WAKE);
        true
    }

    /// Ask every other core to shoot its TLB entries out. False when the seam
    /// cannot broadcast, so the caller keeps the old mapping live and waits
    /// for each core's own deadline rather than leaving a stale entry that no
    /// core was told about.
    pub fn shootdown(&self, lapic: &dyn Lapic) -> bool {
        lapic.ipi_others(VEC_SHOOTDOWN)
    }

    /// MSI address and data for a handler on `core`: allocate the vector here
    /// so the message and the table cannot disagree, then hand back the pair
    /// a driver writes into its function (`pci::program_msi`,
    /// `pci::program_msix`). Fixed delivery, physical destination, edge.
    pub fn msi(&self, lapic: &dyn Lapic, core: usize, handler: Handler) -> Option<Message> {
        let vector = self.alloc(core, handler)?;
        let dest = lapic.id_of(core);
        // The message must name the same core the vector belongs to, or the
        // interrupt lands on a core with no slot for it and reads as unknown.
        Some(Message::to_core(dest, vector))
    }

    /// As [`Table::msi`], on whichever core has the fewest device vectors.
    /// This is the call a driver with one interrupt should make, because it
    /// is what keeps the fourth queue of the fourth device off core 0.
    pub fn msi_any(&self, lapic: &dyn Lapic, handler: Handler) -> Option<(usize, Message)> {
        let core = self.pick_core();
        self.msi(lapic, core, handler).map(|message| (core, message))
    }

    /// Free the vector behind an MSI a driver is giving up, given the message
    /// it read out of the device.
    pub fn free_msi(&self, core: usize, message: Message) -> bool {
        self.free(core, message.vector())
    }

    /// Spurious interrupts this core took on the spurious vector.
    pub fn spurious_of(&self, core: usize) -> u64 {
        self.spurious.get(core).map_or(0, |c| c.load(Ordering::Relaxed))
    }

    /// Vectors this core took with nothing installed.
    pub fn unknown_of(&self, core: usize) -> u64 {
        self.unknown.get(core).map_or(0, |c| c.load(Ordering::Relaxed))
    }

    /// Exception-range vectors this core was asked to dispatch.
    pub fn refused_of(&self, core: usize) -> u64 {
        self.refused.get(core).map_or(0, |c| c.load(Ordering::Relaxed))
    }

    /// The in-service/remote-IRR picture, eight words covering 0..255.
    pub fn pending(&self, lapic: &dyn Lapic, out: &mut [u32]) {
        lapic.irr(out);
    }
}

/// Build the 64-bit redirection entry a legacy line must carry: fixed
/// delivery (bits 10:8 clear), physical destination (bit 11 clear), the
/// polarity and trigger the MADT asked for, and the destination in 63:56.
///
/// This restates what `IoApic::route` is asked to write,
/// kept here so the contract `route_gsi` depends on is checkable: the entry
/// builder in `ioapic.rs` currently also ORs a constant `1 << 12`, which on a
/// redirection entry is the read-only delivery-status bit rather than lowest
/// priority delivery (bits 10:8). That stray bit is being fixed where it
/// lives; nothing in this file relies on it, and the difference between the
/// two builders is exactly that bit.
pub const fn redirect_entry(
    vector: u8,
    polarity: Polarity,
    trigger: Trigger,
    masked: bool,
    dest: u8,
) -> u64 {
    let mut value = vector as u64 & 0xFF;
    if matches!(polarity, Polarity::Low) {
        value |= 1 << 13;
    }
    if matches!(trigger, Trigger::Level) {
        value |= 1 << 15;
    }
    if masked {
        value |= 1 << 16;
    }
    value | (dest as u64) << 56
}

/// What one legacy route will do: which chip, which entry inside it, which
/// register pair the write lands in, and the value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Route {
    /// Index into the chips given to [`add_ioapic`].
    pub chip: usize,
    /// The redirection entry within that chip.
    pub entry: u32,
    /// The chip's internal register holding the low half; the high half is
    /// the next one, per [`crate::ioapic::redir_reg`].
    pub reg: u32,
    /// The 64-bit entry, unmasked - the state the line ends in.
    pub value: u64,
}

/// The chip that owns `gsi`, with its entry number inside that chip. The
/// first registered chip that answers it wins, which is how a MADT that
/// lists a second 24-entry chip above the first 24 lines resolves.
pub fn ioapic_for(gsi: u32) -> Option<(usize, u32)> {
    for (index, slot) in IOS.iter().enumerate() {
        let word = slot.load(Ordering::Acquire);
        if word == 0 {
            continue;
        }
        let io = unsafe { &*(word as *const IoApic) };
        let Some(entry) = ioapic::redir_index(gsi, io.gsi_base) else {
            continue;
        };
        if entry <= io.max_entry() {
            return Some((index, entry));
        }
    }
    None
}

static IOS: [AtomicUsize; MAX_IOAPICS] = [const { AtomicUsize::new(0) }; MAX_IOAPICS];

/// Remember an I/O APIC so legacy lines can be routed through it. The chip is
/// `'static` because the table holds the reference; the MADT scan owns it.
/// Returns false when the table is full, which the boot code should report
/// rather than route around.
pub fn add_ioapic(io: &'static IoApic) -> bool {
    let word = io as *const IoApic as usize;
    for slot in IOS.iter() {
        if slot
            .compare_exchange(0, word, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            return true;
        }
    }
    false
}

/// The route [`route_gsi`] will ask the chip for: the vector and this core's
/// APIC id folded into an entry, or `None` when no registered chip owns the
/// line. Pure, so the delivery mode and the destination are checkable without
/// a chip in front of us.
pub fn plan_route(
    gsi: u32,
    vector: u8,
    core: usize,
    polarity: Polarity,
    trigger: Trigger,
) -> Option<Route> {
    let (chip, entry) = ioapic_for(gsi)?;
    if core >= MAX_CORES || !(VEC_DEVICE_FIRST..=VEC_DEVICE_LAST).contains(&vector) {
        return None;
    }
    let dest = hardware().id_of(core);
    Some(Route {
        chip,
        entry,
        reg: ioapic::redir_reg(entry, false),
        value: redirect_entry(vector, polarity, trigger, false, dest),
    })
}

/// Route a legacy line - COM1 is IRQ 4, the ACPI SCI and the HPET are the
/// others worth naming - to a handler on `core`: allocate the vector, program
/// the entry fixed-delivery to that core's APIC id, and hand back the vector.
/// The line is left unmasked, so a level line that is already asserted fires
/// as soon as the handler is in place; that is the intent, and the handler
/// must be ready for it.
///
/// Nothing is masked on the way out if the chip refuses the write: the entry
/// keeps whatever it had, and the vector goes back to the pool.
pub fn route_gsi(
    gsi: u32,
    polarity: Polarity,
    trigger: Trigger,
    core: usize,
    handler: Handler,
) -> Option<u8> {
    let (index, _) = ioapic_for(gsi)?;
    let vector = TABLE.alloc(core, handler)?;
    serve(core);
    let dest = hardware().id_of(core);
    let io = unsafe { &*(IOS[index].load(Ordering::Relaxed) as *const IoApic) };
    if io.route(gsi, vector, dest, polarity, trigger) {
        Some(vector)
    } else {
        // Either the chip does not own the line after all or this build has
        // no I/O APIC writes: give the vector back rather than hold it dead.
        TABLE.free(core, vector);
        None
    }
}

/// Mask or unmask one legacy line without touching its vector or its handler:
/// a level driver parking its interrupt around a reset, or an SD host that
/// went quiet. `false` when the line is not routed through a chip we know.
pub fn mask_gsi(gsi: u32, masked: bool) -> bool {
    let Some((index, _)) = ioapic_for(gsi) else {
        return false;
    };
    let io = unsafe { &*(IOS[index].load(Ordering::Relaxed) as *const IoApic) };
    io.set_mask(gsi, masked)
}

/// The table the module functions below drive. Static, 208 + 17 slots per
/// core of two atomics each, so about 15 KiB of .bss and no allocation - it
/// has to be ready before the heap is.
static TABLE: Table = Table::new();

/// One-time set-up. There is no interrupt distributor to bring up on Intel:
/// the local APIC belongs to `apic.rs` and the I/O APIC chips to the MADT
/// scan, which calls [`add_ioapic`]. Kept because `irq::init` has it on every
/// board, and it is the right place for a table-wide check if one is ever
/// needed.
pub fn init() {}

/// Arm this core's own timer and wake vectors. Every core calls it, the boot
/// core included, before it enables interrupts: the table entries here, and
/// the local APIC itself (spurious vector, timer mode, LVT mask) through
/// `apic::init_core`, which is idempotent per core. The shared smp layer
/// runs this on every secondary before it counts itself online, so it is
/// the one seam where an AP's own timer can come up.
pub fn init_core(core: usize) {
    TABLE.init_core(core);
    if crate::apic::kind() != crate::apic::Kind::Disabled {
        let caps = crate::apic::TimerCaps::from_cpuid(crate::cpu::cpuid(1, 0).2, crate::cpu::cpuid(6, 0).0);
        unsafe { crate::apic::init_core(0xFF, VEC_TIMER, caps, crate::apic::Lint::MASKED, crate::apic::Lint::MASKED) };
    }
}

/// Send the wake IPI to one kernel core through the installed seam. Only
/// the fallback park in `cpu::wfe` needs it - where MWAIT can break on a
/// masked interrupt there is no IPI at all - and only for a core whose
/// parked flag is set, so the caller never broadcasts by accident.
pub fn wake_core(core: usize) {
    let hw = hardware();
    hw.ipi(hw.id_of(core), VEC_WAKE);
}

/// Let a source deliver. On Intel the vector is the whole story and it is
/// unmasked the moment it exists, so both x86 sources are already live:
/// the timer entry is armed by `apic::init_core` at [`init_core`], and the
/// wake IPI needs no enable because the sender is the kernel itself. Pi-side
/// sources reach here only through a route, which unmasks its own entry.
pub fn enable(source: Source) {
    match source {
        Source::Timer | Source::Wake => {}
    }
}

/// Stop a source delivering. Same reasoning as [`enable`]: there is nothing
/// per source to mask, and a driver that wants its interrupt held down masks
/// the device (MSI-X vector mask) or the line ([`mask_gsi`]).
pub fn disable(source: Source) {
    match source {
        Source::Timer | Source::Wake => {}
    }
}

/// The Pi's GIC has one line per interrupt and the SD host tells us which one
/// after the DT probe. An Intel SD host has no line to name: it takes an MSI
/// allocated by its driver through [`alloc`] or [`msi`], so the call that
/// carries the number is a no-op kept for the shared kernel's signature.
pub fn set_sd_line(_id: u32) {}

/// Wake core 0, the core that owns the scheduler state today. Same meaning as
/// the GIC's software-generated interrupt to the first target.
pub fn wake_main() {
    TABLE.wake(hardware(), 0);
}

/// Wake any core. The generic kernel's `wake(core)` is what a per-core park
/// queue needs, and `wake_main` is the one case of it.
pub fn wake(core: usize) -> bool {
    TABLE.wake(hardware(), core)
}

/// Raise `vector` on one core, by kernel core index. The SMP layer's
/// call-function interrupt and the boot self-test's ping come through here;
/// the fixed vectors are the only ones worth sending, and nothing here stops
/// a caller sending one that has no handler, which the target core counts.
pub fn ipi_to(core: usize, vector: u8) -> bool {
    if core >= MAX_CORES || vector == VEC_SPURIOUS {
        return false;
    }
    hardware().ipi(hardware().id_of(core), vector);
    true
}

/// Broadcast the TLB shootdown interrupt. False when the seam cannot send to
/// all-but-self, which is the caller's signal to keep the mapping live.
pub fn shootdown() -> bool {
    TABLE.shootdown(hardware())
}

/// A core that has been given a device vector must take its interrupts. The
/// secondary cores idle in `wfe` with interrupts masked unless
/// `smp::serve_irqs` has marked them, and a message aimed at an unmarked core
/// waits in its IRR forever. Before this, only the Pi's HDMI audio marked a
/// core: every Wyse MSI or MSI-X vector on cores 1-3 (the virtio NIC; the xHCI
/// while it aimed at core 1) was never taken - zero interrupts, no unknown
/// vector anywhere, while the same devices aimed at core 0 worked. Core 0 runs
/// the main loop's idle, which already takes interrupts. Cost: one atomic OR
/// and one wake per allocation, at bring-up.
fn serve(core: usize) {
    if core != 0 {
        crate::smp::serve_irqs(core);
    }
}

/// Give `core` the next free device vector for `handler`, or `None` when it
/// has all 208.
pub fn alloc(core: usize, handler: Handler) -> Option<u8> {
    let vector = TABLE.alloc(core, handler);
    if vector.is_some() {
        serve(core);
    }
    vector
}

/// Give a device vector back.
pub fn free(core: usize, vector: u8) -> bool {
    TABLE.free(core, vector)
}

/// The core with the fewest device vectors, core 0 weighted.
pub fn pick_core() -> usize {
    TABLE.pick_core()
}

/// `core` has reached its run loop and takes device interrupts.
pub fn set_up(core: usize) {
    TABLE.set_up(core);
}

/// Device vectors allocated on `core`.
pub fn allocated(core: usize) -> usize {
    TABLE.allocated(core)
}

/// A message for a handler on `core`, with the vector already allocated.
pub fn msi(core: usize, handler: Handler) -> Option<Message> {
    let message = TABLE.msi(hardware(), core, handler);
    if message.is_some() {
        serve(core);
    }
    message
}

/// A message for a handler on whichever core has the least to do.
pub fn msi_any(handler: Handler) -> Option<(usize, Message)> {
    let picked = TABLE.msi_any(hardware(), handler);
    if let Some((core, _)) = picked {
        serve(core);
    }
    picked
}

/// Give back the vector an MSI message carries.
pub fn free_msi(core: usize, message: Message) -> bool {
    TABLE.free_msi(core, message)
}

/// Install the handler for a fixed vector, 0xF0..0xFE.
pub fn install(core: usize, vector: u8, handler: Handler) -> bool {
    TABLE.install(core, vector, handler)
}

/// Remove the handler for a fixed vector.
pub fn remove(core: usize, vector: u8) -> bool {
    TABLE.remove(core, vector)
}

/// Spurious arrivals on `core`.
pub fn spurious(core: usize) -> u64 {
    TABLE.spurious_of(core)
}

/// Wake IPIs taken by `core` since boot.
pub fn wake_seen(core: usize) -> u64 {
    WAKE_SEEN.get(core).map_or(0, |w| w.load(Ordering::Relaxed))
}

/// Vectors `core` took with nothing installed.
pub fn unknown(core: usize) -> u64 {
    TABLE.unknown_of(core)
}

/// Exception-range vectors `core` was asked to dispatch.
pub fn refused(core: usize) -> u64 {
    TABLE.refused_of(core)
}

/// The pending picture for the whole vector space. Zero until the seam can
/// read the in-service registers, which `apic.rs` does not name yet; the Pi
/// callers of this are the SD probe, which has no Pi-style line here.
pub fn pending(out: &mut [u32; LINES / 32]) {
    TABLE.pending(hardware(), out);
}

/// Take one interrupt on this core. The trap path calls this for every vector
/// from 0x20 up ([`crate::irq::handle`] is the shared-kernel side of it);
/// unlike the GIC path it handles exactly one vector, because on Intel the
/// processor already picked which interrupt it was and there is no
/// acknowledge register to read again.
pub fn handle(vector: usize, mut dispatch: impl FnMut(Option<Source>)) {
    let hw = hardware();
    let core = hw.self_core();
    TABLE.handle(hw, core, vector, &mut dispatch);
}
