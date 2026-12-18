//! The local APIC: the per-core interrupt controller, its timer, and IPIs.
//!
//! One controller per core, reached two ways. The modern way is x2APIC: the
//! registers are MSRs, one 64-bit write per interrupt, and the CPUID bit
//! (1:ECX[24], and the enable in IA32_APIC_BASE) picks it. The older way is
//! xAPIC: a page of MMIO at IA32_APIC_BASE[51:12] (0xFEE00000 by default),
//! 32-bit registers, and the ICR needing a high-then-low pair with the
//! delivery-status bit polled between. [`init`] chooses once; the accessors
//! below then read and write whichever the machine gave us, so callers never
//! branch on it. All the numbers here are Intel SDM Volume 3, chapter 11.
//!
//! Everything that only turns a request into register values is pure and
//! testable on the host; anything that touches a register is
//! `cfg(target_arch = "x86_64")`. The choice between the two interfaces is
//! itself a pure function so a host test can check the MSR indices and MMIO
//! offsets agree.

#[cfg(target_arch = "x86_64")]
use super::msr;
use core::sync::atomic::Ordering;

/// Which interface the APIC is behind, decided at [`init`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// No usable local APIC; every accessor here faults or is refused.
    Disabled,
    /// The MMIO interface, 32-bit registers at [`xapic`].
    Xapic,
    /// The MSR interface, one write per IPI, at [`x2apic`].
    X2apic,
}

/// x2APIC MSR indices, from the SDM Volume 3C MSR table. Each is
/// `0x800 + (offset / 16)` of its [`xapic`] counterpart and the host test
/// checks that for every [`Reg`]. The LVT entries here used to sit two slots
/// low, which in x2APIC mode masked the thermal and performance-counter
/// entries instead of LINT0 and LINT1 and left LINT1, the NMI input, armed.
pub mod x2apic {
    /// 0x802: read the core's 32-bit id.
    pub const ID: u32 = 0x802;
    /// 0x808: task priority, the top four bits in 31:28.
    pub const TPR: u32 = 0x808;
    /// 0x80B: end of interrupt, write 0 to retire the in-service bit.
    pub const EOI: u32 = 0x80B;
    /// 0x80F: spurious vector and the global enable (bit 8).
    pub const SVR: u32 = 0x80F;
    /// 0x830: one write sends an IPI; destination is 63:32.
    pub const ICR: u32 = 0x830;
    /// 0x828: error status register. One write of zero clears it here, where
    /// the memory-mapped register needs the two-step in [`clear_error`].
    pub const ESR: u32 = 0x828;
    /// 0x832: LVT timer entry.
    pub const LVT_TIMER: u32 = 0x832;
    /// 0x833: thermal sensor LVT entry.
    pub const LVT_THERMAL: u32 = 0x833;
    /// 0x835: LINT0 (usually the 8259 cascade or ExtInt).
    pub const LVT_LINT0: u32 = 0x835;
    /// 0x836: LINT1 (usually NMI).
    pub const LVT_LINT1: u32 = 0x836;
    /// 0x837: the APIC-error LVT entry.
    pub const LVT_ERROR: u32 = 0x837;
    /// 0x838: initial count, the one-shot and period timer start.
    pub const INITIAL_COUNT: u32 = 0x838;
    /// 0x839: current count, reads the countdown.
    pub const CURRENT_COUNT: u32 = 0x839;
    /// 0x83E: divide configuration, the prescaler.
    pub const DIVIDE: u32 = 0x83E;
}

/// xAPIC MMIO offsets within the page. Each is 32-bit at this offset.
pub mod xapic {
    /// 0x20: id, the 8-bit id is at 31:24.
    pub const ID: u16 = 0x20;
    /// 0x80: task priority, 31:28 again.
    pub const TPR: u16 = 0x80;
    /// 0xB0: end of interrupt.
    pub const EOI: u16 = 0xB0;
    /// 0xF0: spurious vector and global enable.
    pub const SVR: u16 = 0xF0;
    /// 0x300: the low half of the command register.
    pub const ICR_LOW: u16 = 0x300;
    /// 0x310: the high half, holding the destination.
    pub const ICR_HIGH: u16 = 0x310;
    /// 0x320: LVT timer entry.
    pub const LVT_TIMER: u16 = 0x320;
    /// 0x350: LINT0.
    pub const LVT_LINT0: u16 = 0x350;
    /// 0x360: LINT1.
    pub const LVT_LINT1: u16 = 0x360;
    /// 0x330: thermal sensor LVT entry.
    pub const LVT_THERMAL: u16 = 0x330;
    /// 0x370: the APIC-error entry.
    pub const LVT_ERROR: u16 = 0x370;
    /// 0x280: error status, write-1-to-clear.
    pub const ESR: u16 = 0x280;
    /// 0x380: initial count.
    pub const INITIAL_COUNT: u16 = 0x380;
    /// 0x390: current count.
    pub const CURRENT_COUNT: u16 = 0x390;
    /// 0x3E0: divide configuration.
    pub const DIVIDE: u16 = 0x3E0;
}

/// One register of the local APIC, so a caller says `Reg::Id` and the
/// accessor picks the right MSR or MMIO offset for the interface in use.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reg {
    Id,
    Tpr,
    Eoi,
    Svr,
    LvtTimer,
    LvtThermal,
    LvtLint0,
    LvtLint1,
    LvtError,
    Esr,
    InitialCount,
    CurrentCount,
    Divide,
}

impl Reg {
    /// Every register in declaration order. The host test walks it to check
    /// both interface tables against each other, so a new variant cannot
    /// arrive with one side of its addressing missing or mistyped. The kernel
    /// build has no use for it, hence the allow.
    #[allow(dead_code)]
    pub const ALL: [Reg; 13] = [
        Reg::Id, Reg::Tpr, Reg::Eoi, Reg::Svr, Reg::LvtTimer, Reg::LvtThermal,
        Reg::LvtLint0, Reg::LvtLint1, Reg::LvtError, Reg::Esr,
        Reg::InitialCount, Reg::CurrentCount, Reg::Divide,
    ];

    /// The x2APIC MSR index for this register.
    pub const fn x2msr(self) -> u32 {
        match self {
            Reg::Id => x2apic::ID,
            Reg::Tpr => x2apic::TPR,
            Reg::Eoi => x2apic::EOI,
            Reg::Svr => x2apic::SVR,
            Reg::LvtTimer => x2apic::LVT_TIMER,
            Reg::LvtThermal => x2apic::LVT_THERMAL,
            Reg::LvtLint0 => x2apic::LVT_LINT0,
            Reg::LvtLint1 => x2apic::LVT_LINT1,
            Reg::LvtError => x2apic::LVT_ERROR,
            Reg::Esr => x2apic::ESR,
            Reg::InitialCount => x2apic::INITIAL_COUNT,
            Reg::CurrentCount => x2apic::CURRENT_COUNT,
            Reg::Divide => x2apic::DIVIDE,
        }
    }

    /// The xAPIC MMIO offset for this register, or 0 for the ones with no
    /// xAPIC equivalent (the write-only EOI has an offset; it never reads).
    pub const fn xapic_off(self) -> u16 {
        match self {
            Reg::Id => xapic::ID,
            Reg::Tpr => xapic::TPR,
            Reg::Eoi => xapic::EOI,
            Reg::Svr => xapic::SVR,
            Reg::LvtTimer => xapic::LVT_TIMER,
            Reg::LvtThermal => xapic::LVT_THERMAL,
            Reg::Esr => xapic::ESR,
            Reg::LvtLint0 => xapic::LVT_LINT0,
            Reg::LvtLint1 => xapic::LVT_LINT1,
            Reg::LvtError => xapic::LVT_ERROR,
            Reg::InitialCount => xapic::INITIAL_COUNT,
            Reg::CurrentCount => xapic::CURRENT_COUNT,
            Reg::Divide => xapic::DIVIDE,
        }
    }
}

// The SVR bits.
/// The address part of IA32_APIC_BASE: bits 51:12, the page of the xAPIC.
pub const APIC_BASE_MASK: u64 = 0x000F_FFFF_FFFF_F000;
/// Bit 8 of the spurious-vector register: the global APIC enable.
pub const SVR_ENABLE: u64 = 1 << 8;
/// The spurious vector is its own low byte; 0xFF is the reserved-for-spurious
/// value the SDM suggests and the IDT stub table covers.
pub const SPURIOUS_VECTOR: u8 = 0xFF;

// The timer LVT entry layout.
/// LVT timer mode field is bits 18:17.
const TIMER_MODE_SHIFT: u64 = 17;
/// Bits 18:17 = 10b: the timer counts to the IA32_TSC_DEADLINE value.
pub const TIMER_MODE_DEADLINE: u64 = 0b10 << TIMER_MODE_SHIFT;
/// Bits 18:17 = 00b: one-shot, write initial count to start.
pub const TIMER_MODE_ONESHOT: u64 = 0b00 << TIMER_MODE_SHIFT;
/// Bits 18:17 = 01b: periodic, reloads initial count; kept for the Pi-era
/// behaviour where deadline mode is missing.
pub const TIMER_MODE_PERIODIC: u64 = 0b01 << TIMER_MODE_SHIFT;
/// Bit 16 masks an LVT entry; the same bit position on every LVT register.
pub const LVT_MASKED: u64 = 1 << 16;

// Delivery modes, the ICR bits 10:8 (SDM Table 11-4). INIT and Startup
// ignore the vector; NMI does too.
/// Delivery mode field position.
const DELIVERY_SHIFT: u32 = 8;
/// Fixed delivery: the vector is the interrupt.
pub const DELIVERY_FIXED: u32 = 0b000;
/// Lowest-priority fixed delivery to whichever core in the set is free.
pub const DELIVERY_LOWEST: u32 = 0b001;
/// NMI delivery; the vector field is ignored.
pub const DELIVERY_NMI: u32 = 0b100;
/// INIT: asserts the initialisation signal.
pub const DELIVERY_INIT: u32 = 0b101;
/// The ICR low level bit, 14. Set means assert; clear means de-assert, and a
/// de-assert has to be level triggered, so it comes with bit 15 as well.
pub const ICR_LEVEL: u32 = 14;
/// The ICR low trigger-mode bit, 15. Set means level.
pub const ICR_TRIGGER: u32 = 15;
/// The ICR low delivery-status bit, 12: read as busy while the command is
/// still going out.
pub const ICR_BUSY: u32 = 12;
/// STARTUP (SIPI): the vector is the trampoline page number / 0x1000.
pub const DELIVERY_STARTUP: u32 = 0b110;

/// The shorthand field, ICR bits 19:18, which lets a core interrupt a whole
/// set without listing its id.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shorthand {
    /// No shorthand: the destination is the APIC id in the high half.
    None,
    /// All cores including self.
    All,
    /// All cores excluding self, what a shootdown wants.
    AllExcludingSelf,
    /// Just self.
    Self_,
}

impl Shorthand {
    /// The ICR bits 19:18 value (Intel SDM vol. 3A, figure "Interrupt Command
    /// Register"): 00 none, 01 self, 10 all including self, 11 all excluding
    /// self. Getting this wrong sends "all but me" INITs to the sender too,
    /// which restarts core 0 in the firmware's reset vector.
    pub const fn bits(self) -> u32 {
        match self {
            Shorthand::None => 0b00 << 18,
            Shorthand::Self_ => 0b01 << 18,
            Shorthand::All => 0b10 << 18,
            Shorthand::AllExcludingSelf => 0b11 << 18,
        }
    }
}

/// How an LINT input behaves: the trigger and polarity the MADT's NMI and
/// 8259 entries ask for. Encoded by [`lint_lvt`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Lint {
    /// Mask the input entirely.
    pub masked: bool,
    /// Delivery: NMI (the usual LINT1), Fixed (a masked LINT0), or the vector
    /// 0 ExtInt that hands the interrupt to the 8259 (unused here).
    pub delivery_nmi: bool,
    /// 1 = active low, 0 = active high (bit 13).
    pub polarity_low: bool,
    /// 1 = level, 0 = edge (bit 15).
    pub trigger_level: bool,
}

impl Lint {
    /// The masked entry: the input contributes nothing.
    pub const MASKED: Lint = Lint { masked: true, delivery_nmi: false, polarity_low: false, trigger_level: false };
    /// The NMI entry: LINT1 as a non-maskable interrupt.
    pub const NMI: Lint = Lint { masked: false, delivery_nmi: true, polarity_low: false, trigger_level: false };
}

/// The xAPIC ICR high word for a physical-destination IPI to `apic_id`: the
/// destination in bits 31:24, everything else zero.
pub const fn icr_high_phys(apic_id: u32) -> u32 {
    apic_id << 24
}

/// The xAPIC ICR low word for one IPI. `vector` is the interrupt number for
/// Fixed/Lowest and the startup page>>12 for SIPI, ignored for INIT and NMI.
pub const fn icr_low(vector: u8, delivery: u32, sh: Shorthand) -> u32 {
    // Figure 10-12 lays the word out: 7:0 vector, 10:8 delivery mode, 11
    // destination mode, 12 delivery status, 13 reserved, 14 Level (0 =
    // de-assert, 1 = assert), 15 Trigger Mode (0 = edge, 1 = level), 19:18
    // shorthand. So the bit this helper sets is the level bit, and every IPI
    // it encodes is an assert: an INIT de-assert is 0x8500, which is level
    // triggered with the level bit clear, and nothing here can produce it.
    // Trigger mode stays edge, which is what INIT and NMI want - the
    // interface treats them as edge regardless of the bit (section 10.5.1).
    (vector as u32 & 0xFF) | (delivery << DELIVERY_SHIFT) | sh.bits() | (1 << ICR_LEVEL)
}

/// The one 64-bit x2APIC ICR value for a physical IPI: the command in the low
/// 32 bits and the destination in the high 32, so a single write sends it.
pub const fn x2_icr_phys(vector: u8, delivery: u32, dest: u32) -> u64 {
    (icr_low(vector, delivery, Shorthand::None) as u64) | ((dest as u64) << 32)
}

/// The one 64-bit x2APIC ICR value for a shorthand broadcast - no destination.
pub const fn x2_icr_sh(vector: u8, delivery: u32, sh: Shorthand) -> u64 {
    icr_low(vector, delivery, sh) as u64
}

/// A startup (SIPI) command: the trampoline page number, already the >>12 of
/// its physical address, in the vector field.
pub const fn sipi_vector(page: u32) -> u8 {
    (page & 0xFF) as u8
}

/// The LVT timer entry for the given mode and vector: the vector in the low
/// byte and the mode in 18:17, unmasked.
pub const fn timer_lvt(mode: u64, vector: u8) -> u64 {
    (vector as u64 & 0xFF) | mode
}

/// The LVT entry for one LINT input, from a [`Lint`]: vector ignored for NMI,
/// mask/polarity/trigger as the MADT says.
pub const fn lint_lvt(l: Lint) -> u64 {
    let mut v = 0u64;
    if l.masked {
        v |= LVT_MASKED;
    }
    if l.delivery_nmi {
        v |= (DELIVERY_NMI as u64) << DELIVERY_SHIFT;
    }
    if l.polarity_low {
        v |= 1 << 13;
    }
    if l.trigger_level {
        v |= 1 << 15;
    }
    v
}

/// The divide-config value that maps to a power-of-two prescaler: 2^e for the
/// documented low nibble, so `divide_bits(16)` is 3 (0011b). 1 is the odd
/// case at 1011b. Returns `None` for a non-power or over 128.
///
/// The register is four bits wide: the memory-mapped Divide Configuration
/// Register at 0x3E0 holds the value in bits 3:0 with the rest reserved, and
/// the x2APIC MSR at 0x83E reserves bits 63:4 outright (Intel SDM Volume 3,
/// chapter 11 and the x2APIC MSR list). Some older documentation shows bit 4
/// mirroring bit 3; do not write that mirror. On a core that keeps the
/// reserved bits read-as-zero we would get the same timer, and on the x2APIC
/// MSR a write of a reserved bit raises #GP, which on an AP in the trampoline
/// is a double fault before it can report anything.
pub const fn divide_bits(div: u32) -> Option<u32> {
    let bits = match div {
        1 => 0b1011,
        2 => 0b0000,
        4 => 0b0001,
        8 => 0b0010,
        16 => 0b0011,
        32 => 0b0100,
        64 => 0b0101,
        128 => 0b0110,
        _ => return None,
    };
    Some(bits)
}

/// What the timer can do on this core, from the two CPUID bits that matter,
/// folded out of the read so the decision (deadline vs one-shot, and whether
/// deep C-states are safe) is a pure value a host test can check.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct TimerCaps {
    /// CPUID.1:ECX[24]: the TSC-deadline mode of the LAPIC timer exists.
    pub deadline: bool,
    /// CPUID.6:EAX[2] (ARAT): the timer keeps running in deep C-states, so
    /// MWAIT hints that park a core deeply are allowed.
    pub always_running: bool,
    /// CPUID.1:ECX[21]: x2APIC (MSR interface) is available.
    pub x2apic: bool,
}

impl TimerCaps {
    /// Fold the raw CPUID words into the capabilities actually used.
    pub const fn from_cpuid(leaf1_ecx: u32, leaf6_eax: u32) -> TimerCaps {
        TimerCaps {
            deadline: leaf1_ecx & (1 << 24) != 0,
            always_running: leaf6_eax & (1 << 2) != 0,
            x2apic: leaf1_ecx & (1 << 21) != 0,
        }
    }

    /// True when a parked core may use the deep MWAIT hints; without ARAT a
    /// deep C-state stops the deadline timer and the core would sleep through
    /// its own time limit, so the caller must stay on the shallow hints.
    pub const fn deep_mwait_safe(self) -> bool {
        self.always_running
    }
}

// ---- hardware selection ---------------------------------------------------

/// The interface chosen at [`init`]: 0 disabled, 1 xapic, 2 x2apic.
static KIND: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
/// The xAPIC MMIO base (IA32_APIC_BASE[51:12]), valid only when KIND is 1.
/// Stored as a u64 so the host build has no problem with it; it is a physical
/// address the kernel has mapped uncached.
static XAPIC_BASE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The interface in use now that [`init`] has run.
pub fn kind() -> Kind {
    match KIND.load(Ordering::Relaxed) {
        1 => Kind::Xapic,
        2 => Kind::X2apic,
        _ => Kind::Disabled,
    }
}

/// Decide the interface from the CPUID capabilities and the current
/// IA32_APIC_BASE, then set it up. With x2APIC available the caller must have
/// set EXTCD (bit 10) and EN (bit 11); this reads the MSR to confirm and
/// falls back to xAPIC if the extension is off. With neither, returns
/// [`Kind::Disabled`].
///
/// # Safety
/// Runs on the BSP before any core's timer is armed, on a processor whose
/// LAPIC base is mapped (xAPIC) and with the CPUID bits as reported.
#[cfg(target_arch = "x86_64")]
pub unsafe fn init(caps: TimerCaps) -> Kind {
    let base_msr = unsafe { msr::rdmsr(msr::IA32_APIC_BASE) };
    let base = base_msr & APIC_BASE_MASK;
    let enabled = base_msr & (1 << 11) != 0;
    // The imitation of the 5070 runs the interface the 5070 runs, whatever the
    // emulator's firmware picked.
    let extended = base_msr & (1 << 10) != 0 || cfg!(feature = "wyse-likedell");
    let k = if caps.x2apic && extended && enabled {
        Kind::X2apic
    } else if enabled {
        Kind::Xapic
    } else {
        Kind::Disabled
    };
    match k {
        Kind::X2apic => {
            // Reassert the enable+extension in case a previous stage cleared
            // them; the bits must be set before any 0x8xx MSR access works.
            unsafe { msr::wrmsr(msr::IA32_APIC_BASE, base_msr | (1 << 11) | (1 << 10)) };
        }
        Kind::Xapic => {
            XAPIC_BASE.store(base & !0xFFF, Ordering::Relaxed);
        }
        Kind::Disabled => {}
    }
    KIND.store(match k {
        Kind::Disabled => 0,
        Kind::Xapic => 1,
        Kind::X2apic => 2,
    }, Ordering::SeqCst);
    k
}

/// Off-interface stub: `init` never happens off Intel.
#[cfg(not(target_arch = "x86_64"))]
pub unsafe fn init(_caps: TimerCaps) -> Kind {
    Kind::Disabled
}

#[cfg(target_arch = "x86_64")]
#[inline]
unsafe fn mmio_read(off: u16) -> u32 {
    unsafe { core::ptr::read_volatile((XAPIC_BASE.load(Ordering::Relaxed) as usize + off as usize) as *const u32) }
}

#[cfg(target_arch = "x86_64")]
#[inline]
unsafe fn mmio_write(off: u16, value: u32) {
    unsafe {
        core::ptr::write_volatile((XAPIC_BASE.load(Ordering::Relaxed) as usize + off as usize) as *mut u32, value);
    }
}

/// Read a register through whichever interface is live.
///
/// # Safety
/// Only after [`init`] has fixed `KIND` on this core: in xAPIC mode this
/// core's address space must still map the LAPIC page uncached (the base
/// [`init`] recorded), and in x2APIC mode this processor must have the
/// interface extended and enabled, or the `rdmsr` on the register's MSR
/// is a #GP. Kernel mode only.
#[cfg(target_arch = "x86_64")]
pub unsafe fn read(reg: Reg) -> u64 {
    match kind() {
        Kind::X2apic => unsafe { msr::rdmsr(reg.x2msr()) },
        Kind::Xapic => unsafe { mmio_read(reg.xapic_off()) as u64 },
        Kind::Disabled => 0,
    }
}

/// Write a register. EOI has no value; it is a write of 0.
///
/// # Safety
/// As [`read`], and `value` must be a spec-defined encoding for `reg`:
/// writing reserved bits into an LAPIC register leaves it in a state the
/// architecture does not define, and on the xAPIC side the base must still
/// map the LAPIC page uncached.
#[cfg(target_arch = "x86_64")]
pub unsafe fn write(reg: Reg, value: u64) {
    match kind() {
        Kind::X2apic => unsafe { msr::wrmsr(reg.x2msr(), value) },
        Kind::Xapic => unsafe { mmio_write(reg.xapic_off(), value as u32) },
        Kind::Disabled => {}
    }
}

/// Every LVT entry that can raise a vector, in the order init masks them.
/// The timer entry is included because firmware may have armed it with its
/// own vector; [`init_core`] rewrites it straight after with the mode this
/// core supports.
pub const ALL_LVT: [Reg; 5] = [Reg::LvtTimer, Reg::LvtThermal, Reg::LvtLint0, Reg::LvtLint1, Reg::LvtError];

/// Clear the APIC error status register.
///
/// The two interfaces differ in the documented sequence. The memory-mapped
/// register is write-1-to-clear and bit 28 has to be written as one first,
/// after which the bits to clear are written as ones; a plain write of zero
/// leaves the old status standing. The MSR interface takes the opposite
/// rule and enforces a write of zero.
#[cfg(target_arch = "x86_64")]
pub fn clear_error()
{
    match kind() {
        Kind::Disabled => (),
        Kind::Xapic => unsafe {
            mmio_write(xapic::ESR, 1 << 28);
            mmio_write(xapic::ESR, 0xFFFF_FFFF);
        },
        Kind::X2apic => unsafe { msr::wrmsr(x2apic::ESR, 0) },
    }
}

/// Off-Intel no-op with the same signature.
#[cfg(not(target_arch = "x86_64"))]
pub fn clear_error() {}

/// Put THIS core into the mode the kernel runs the LAPIC in, the way the
/// SDM requires: from a disabled interface (the state of every core coming
/// out of Reset or INIT) bit 11 (EN) goes up first, and only then bit 10
/// (EXTCD) for x2APIC - a single write of both is reserved behaviour, and an
/// x2APIC MSR access with the interface not yet extended is a #GP. Core 0's
/// [`init`] sequence already did this before OVMF handed over; every AP must
/// replay it for itself, as x2APIC mode is per logical processor. Cost: two
/// MSR accesses, once per core at its own init_core.
///
/// # Safety
/// Runs on the core being brought up, in kernel mode, after [`init`] has
/// fixed `KIND`: the writes hit this processor's IA32_APIC_BASE, so the
/// effect is per-core and calling it from another core leaves this one
/// untouched. With Kind::Disabled it is a no-op.
#[cfg(target_arch = "x86_64")]
pub unsafe fn enable_this_core() {
    match kind() {
        Kind::Disabled => {}
        Kind::Xapic => {
            let v = unsafe { msr::rdmsr(msr::IA32_APIC_BASE) };
            if v & (1 << 11) == 0 {
                unsafe { msr::wrmsr(msr::IA32_APIC_BASE, v | (1 << 11)) };
            }
        }
        Kind::X2apic => {
            let v = unsafe { msr::rdmsr(msr::IA32_APIC_BASE) };
            if v & (1 << 11) == 0 {
                unsafe { msr::wrmsr(msr::IA32_APIC_BASE, v | (1 << 11)) };
            }
            if v & (1 << 10) == 0 {
                unsafe { msr::wrmsr(msr::IA32_APIC_BASE, v | (1 << 11) | (1 << 10)) };
            }
        }
    }
}

/// Off-Intel no-op with the same signature.
#[cfg(not(target_arch = "x86_64"))]
pub unsafe fn enable_this_core() {}

/// Bring up this core's local APIC: turn it on with `spurious` as the
/// spurious-vector byte, drop the task priority to 0 so every real
/// interrupt passes, and set the timer entry to `timer_vector` in the mode
/// the caller has chosen. The two LINT inputs are set from the arguments,
/// which is how the NMI and 8259 policy from the MADT reaches them; pass
/// [`Lint::MASKED`] for one that the MADT does not use.
///
/// # Safety
/// Runs on the core being brought up, in kernel mode, after [`init`] has
/// fixed `KIND`: every access is per-logical-processor (this core's LAPIC
/// page mapped uncached in xAPIC mode, this processor's MSRs in x2APIC).
/// The caller must have picked a `timer_vector` below the spurious byte
/// with a defined IDT gate for it, and should keep this core's interrupts
/// masked until the LVT entries are programmed, so a vector firmware left
/// armed cannot be delivered into a half-built IDT mid-sequence.
#[cfg(target_arch = "x86_64")]
pub unsafe fn init_core(spurious: u8, timer_vector: u8, caps: TimerCaps, lint0: Lint, lint1: Lint) {
    unsafe {
        // The mode is per logical processor: an AP's interface is still in
        // the reset state (disabled, or xAPIC) whatever core 0 did, and its
        // first x2APIC MSR write would fault. Two steps, EN then EXTCD.
        enable_this_core();
        // Everything that can raise a vector on this core is silenced before
        // the enable bit goes up. The mask flag resets to 1, so this is not
        // the boot-time default but the firmware-and-SMI default: an entry
        // left unmasked with a vector in it would be delivered into whatever
        // the IDT happens to hold, and Bramble has no handler bound yet.
        for reg in ALL_LVT {
            write(reg, LVT_MASKED);
        }
        clear_error();
        write(Reg::Svr, SVR_ENABLE | (spurious as u64 & 0xFF));
        write(Reg::Tpr, 0);
        // Timer: deadline when the core has it, else one-shot armed by count.
        let mode = if caps.deadline { TIMER_MODE_DEADLINE } else { TIMER_MODE_ONESHOT };
        write(Reg::LvtTimer, timer_lvt(mode, timer_vector));
        write(Reg::LvtLint0, lint_lvt(lint0));
        write(Reg::LvtLint1, lint_lvt(lint1));
        // Mask the APIC-error and thermal entries; nothing routed to them.
        write(Reg::LvtError, LVT_MASKED);
    }
}

/// Off-Intel no-op with the same signature.
#[cfg(not(target_arch = "x86_64"))]
pub unsafe fn init_core(_spurious: u8, _timer_vector: u8, _caps: TimerCaps, _lint0: Lint, _lint1: Lint) {}

/// This core's APIC id. In xAPIC the id is 31:24; in x2APIC it is 31:0.
#[cfg(target_arch = "x86_64")]
pub fn id() -> u32 {
    match kind() {
        Kind::X2apic => unsafe { msr::rdmsr(x2apic::ID) as u32 },
        Kind::Xapic => unsafe { mmio_read(xapic::ID) >> 24 },
        Kind::Disabled => 0,
    }
}

/// Off-Intel stub.
#[cfg(not(target_arch = "x86_64"))]
pub fn id() -> u32 {
    0
}

/// Retire the highest-priority in-service interrupt. Safe from an interrupt
/// handler with interrupts masked; never call it outside one.
#[cfg(target_arch = "x86_64")]
#[inline]
pub fn eoi() {
    // In x2APIC EOI is a write-only MSR; xAPIC the same at 0xB0.
    unsafe { write(Reg::Eoi, 0) };
}

/// Off-Intel stub.
#[cfg(not(target_arch = "x86_64"))]
#[inline]
pub fn eoi() {}

/// Send a fixed-delivery IPI carrying `vector` to one core, by APIC id.
/// Callable from any core with interrupts on: it writes this core's own ICR.
#[cfg(target_arch = "x86_64")]
pub fn send_ipi(apic_id: u32, vector: u8) {
    match kind() {
        Kind::X2apic => unsafe { msr::wrmsr(x2apic::ICR, x2_icr_phys(vector, DELIVERY_FIXED, apic_id)) },
        Kind::Xapic => unsafe {
            // High first so the destination is set before the command's
            // delivery bit is seen as busy.
            mmio_write(xapic::ICR_HIGH, icr_high_phys(apic_id));
            mmio_write(xapic::ICR_LOW, icr_low(vector, DELIVERY_FIXED, Shorthand::None));
            poll_delivery();
        },
        Kind::Disabled => {}
    }
}

/// Off-Intel stub.
#[cfg(not(target_arch = "x86_64"))]
pub fn send_ipi(_apic_id: u32, _vector: u8) {}

/// A fixed IPI to every core but this one - the TLB shootdown case where the
/// sender has already flushed itself.
#[cfg(target_arch = "x86_64")]
pub fn send_ipi_others(vector: u8) {
    match kind() {
        Kind::X2apic => unsafe { msr::wrmsr(x2apic::ICR, x2_icr_sh(vector, DELIVERY_FIXED, Shorthand::AllExcludingSelf)) },
        Kind::Xapic => unsafe {
            mmio_write(xapic::ICR_HIGH, 0);
            mmio_write(xapic::ICR_LOW, icr_low(vector, DELIVERY_FIXED, Shorthand::AllExcludingSelf));
            poll_delivery();
        },
        Kind::Disabled => {}
    }
}

/// Off-Intel stub.
#[cfg(not(target_arch = "x86_64"))]
pub fn send_ipi_others(_vector: u8) {}

/// INIT (the 0x4500 assert) to every core but this one, with the "all
/// excluding self" shorthand: the start of the SDM's MP sequence for a boot
/// that has not read the MADT's APIC ids yet (ap.rs).
#[cfg(target_arch = "x86_64")]
pub fn send_init_others() -> bool {
    match kind() {
        Kind::X2apic => {
            unsafe { msr::wrmsr(x2apic::ICR, x2_icr_sh(0, DELIVERY_INIT, Shorthand::AllExcludingSelf)) };
            true
        }
        Kind::Xapic => unsafe {
            mmio_write(xapic::ICR_HIGH, 0);
            mmio_write(xapic::ICR_LOW, icr_low(0, DELIVERY_INIT, Shorthand::AllExcludingSelf));
            poll_delivery()
        },
        Kind::Disabled => false,
    }
}

/// Off-Intel stub.
#[cfg(not(target_arch = "x86_64"))]
pub fn send_init_others() -> bool {
    false
}

/// STARTUP for the trampoline at physical page `page` (address >> 12) to
/// every core but this one; see [`send_init_others`].
#[cfg(target_arch = "x86_64")]
pub fn send_startup_others(page: u32) -> bool {
    match kind() {
        Kind::X2apic => {
            unsafe { msr::wrmsr(x2apic::ICR, x2_icr_sh(sipi_vector(page), DELIVERY_STARTUP, Shorthand::AllExcludingSelf)) };
            true
        }
        Kind::Xapic => unsafe {
            mmio_write(xapic::ICR_HIGH, 0);
            mmio_write(xapic::ICR_LOW, icr_low(sipi_vector(page), DELIVERY_STARTUP, Shorthand::AllExcludingSelf));
            poll_delivery()
        },
        Kind::Disabled => false,
    }
}

/// Off-Intel stub.
#[cfg(not(target_arch = "x86_64"))]
pub fn send_startup_others(_page: u32) -> bool {
    false
}

/// The bounded wait for the delivery-status bit (ICR bit 12) on xAPIC. It is
/// polled, so a machine that will not deliver stops the caller here, but the
/// bound is a few thousand spins so a lost STARTUP cannot wedge the BSP; the
/// caller sees the timeout in the return and reports it.
#[cfg(target_arch = "x86_64")]
fn poll_delivery() -> bool {
    for _ in 0..20_000u32 {
        if unsafe { mmio_read(xapic::ICR_LOW) } & (1 << 12) == 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

/// Send INIT to one core: the assert command, 0x4500, and nothing else. On
/// xAPIC that is a destination word then a command word; on x2APIC one 64-bit
/// write. There is no preceding de-assert (see the comment on the xAPIC arm).
/// Only the BSP calls this, during [`crate::smpboot`] start-up, with interrupts
/// off so no other start-up interleaves.
#[cfg(target_arch = "x86_64")]
pub fn send_init(apic_id: u32) -> bool {
    match kind() {
        Kind::X2apic => {
            unsafe { msr::wrmsr(x2apic::ICR, x2_icr_phys(0, DELIVERY_INIT, apic_id)) };
            true
        }
        Kind::Xapic => unsafe {
            // The INIT assert. The old sequence wrote 0x500 first, calling it
            // a de-assert, but a de-assert is level triggered with the level
            // bit clear - 0x8500 - so 0x500 was an edge-triggered INIT with
            // the level bit low, which is not a reset on its own and not a
            // de-assert either; the SDM's MP init sequence is assert, wait,
            // two SIPIs, and Gemini Lake does not need the de-assert the 486
            // era wanted. One write, then the delivery-status wait, then the
            // caller's SIPIs.
            mmio_write(xapic::ICR_HIGH, icr_high_phys(apic_id));
            mmio_write(xapic::ICR_LOW, icr_low(0, DELIVERY_INIT, Shorthand::None));
            poll_delivery()
        },
        Kind::Disabled => false,
    }
}

/// Off-Intel stub.
#[cfg(not(target_arch = "x86_64"))]
pub fn send_init(_apic_id: u32) -> bool {
    false
}

/// Send STARTUP (SIPI): the core begins executing at `page` * 0x1000 in
/// 16-bit real mode. As with INIT this is a BSP-only, interrupts-off call.
#[cfg(target_arch = "x86_64")]
pub fn send_startup(apic_id: u32, page: u32) -> bool {
    match kind() {
        Kind::X2apic => {
            unsafe { msr::wrmsr(x2apic::ICR, x2_icr_phys(sipi_vector(page), DELIVERY_STARTUP, apic_id)) };
            true
        }
        Kind::Xapic => unsafe {
            mmio_write(xapic::ICR_HIGH, icr_high_phys(apic_id));
            mmio_write(xapic::ICR_LOW, icr_low(sipi_vector(page), DELIVERY_STARTUP, Shorthand::None));
            poll_delivery()
        },
        Kind::Disabled => false,
    }
}

/// Off-Intel stub.
#[cfg(not(target_arch = "x86_64"))]
pub fn send_startup(_apic_id: u32, _page: u32) -> bool {
    false
}

/// Arm the TSC-deadline timer to fire when the time-stamp counter reaches
/// `tsc`. Needs [`TimerCaps::deadline`]; writing the deadline MSR with the
/// entry already in deadline mode (which [`init_core`] sets) starts it.
#[cfg(target_arch = "x86_64")]
pub fn arm_deadline(tsc: u64) {
    debug_assert!(kind() != Kind::Disabled);
    unsafe { msr::wrmsr(msr::IA32_TSC_DEADLINE, tsc) };
}

/// Off-Intel stub.
#[cfg(not(target_arch = "x86_64"))]
pub fn arm_deadline(_tsc: u64) {}

/// Disarm the deadline timer by writing 0, the documented way to stop a
/// pending deadline without changing the LVT entry.
#[cfg(target_arch = "x86_64")]
pub fn disarm() {
    unsafe { msr::wrmsr(msr::IA32_TSC_DEADLINE, 0) };
}

/// Off-Intel stub.
#[cfg(not(target_arch = "x86_64"))]
pub fn disarm() {}

/// One-shot fallback: set the prescaler to `divide`, load `ticks`, and the
/// timer fires once when the count runs to zero. Used only when
/// [`TimerCaps::deadline`] is false.
#[cfg(target_arch = "x86_64")]
pub fn arm_count(divide: u32, ticks: u32) {
    if let Some(bits) = divide_bits(divide) {
        unsafe { write(Reg::Divide, bits as u64) };
    }
    unsafe { write(Reg::InitialCount, ticks as u64) };
}

/// Off-Intel stub.
#[cfg(not(target_arch = "x86_64"))]
pub fn arm_count(_divide: u32, _ticks: u32) {}

/// The current countdown value, for a bounded one-shot calibration loop.
#[cfg(target_arch = "x86_64")]
pub fn current_count() -> u32 {
    unsafe { read(Reg::CurrentCount) as u32 }
}

/// Off-Intel stub.
#[cfg(not(target_arch = "x86_64"))]
pub fn current_count() -> u32 {
    0
}
