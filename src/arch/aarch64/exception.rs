use core::mem::offset_of;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::cpu::{self, set_sysreg, sysreg};
use crate::irq;

const FRAME_SIZE: usize = 800;
const SAVE_SIZE: usize = 192;

#[repr(C)]
pub struct TrapFrame {
    pub x: [u64; 31],
    pub elr: u64,
    pub spsr: u64,
    pub fpcr: u64,
    pub fpsr: u64,
    _pad: u64,
    pub q: [u128; 32],
}

const _: () = assert!(size_of::<TrapFrame>() == FRAME_SIZE);

#[repr(C)]
#[derive(Clone)]
pub struct Regs {
    pub x: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub spsr: u64,
    pub fpcr: u64,
    pub fpsr: u64,
    pub esr: u64,
    pub far: u64,
    pub q: [u128; 32],
}

const _: () = assert!(
    offset_of!(Regs, sp) == 248
        && offset_of!(Regs, pc) == 256
        && offset_of!(Regs, spsr) == 264
        && offset_of!(Regs, fpcr) == 272
        && offset_of!(Regs, fpsr) == 280
        && offset_of!(Regs, esr) == 288
        && offset_of!(Regs, far) == 296
        && offset_of!(Regs, q) == 304
        && size_of::<Regs>() == 816
);

impl Regs {
    pub const fn new(pc: u64, sp: u64) -> Self {
        Self { x: [0; 31], sp, pc, spsr: 0, fpcr: 0, fpsr: 0, esr: 0, far: 0, q: [0; 32] }
    }
}

core::arch::global_asm!(
    r#"
.macro VENTRY kind
.balign 0x80
    sub     sp, sp, #{frame}
    stp     x0, x1, [sp]
    mov     x1, #\kind
    b       exception_common
.endm

.macro VENTRY_CHECKED kind
.balign 0x80
    sub     sp, sp, #{frame}
    add     sp, sp, x0
    sub     x0, sp, x0
    tbnz    x0, #{stack_bit}, stack_overflow_entry
    sub     x0, sp, x0
    sub     sp, sp, x0
    stp     x0, x1, [sp]
    mov     x1, #\kind
    b       exception_common
.endm

.macro VENTRY_USER kind
.balign 0x80
    stp     x0, x1, [sp, #-16]!
    mrs     x0, tpidr_el1
    cbz     x0, user_without_task
    stp     x2, x3, [x0, #16]
    mov     x2, #\kind
    b       user_exit
.endm

.section .text.vectors, "ax"
.balign 0x800
.global exception_vectors
exception_vectors:
    VENTRY 0
    VENTRY 1
    VENTRY 2
    VENTRY 3
    VENTRY_CHECKED 4
    VENTRY_CHECKED 5
    VENTRY_CHECKED 6
    VENTRY_CHECKED 7
    VENTRY_USER 8
    VENTRY_USER 9
    VENTRY_USER 10
    VENTRY_USER 11
    VENTRY_USER 12
    VENTRY_USER 13
    VENTRY_USER 14
    VENTRY_USER 15

stack_overflow_entry:
    mov     x1, x0
    adrp    x0, __emergency_stack_top
    add     x0, x0, :lo12:__emergency_stack_top
    mov     sp, x0
    mov     x0, x1
    mrs     x1, elr_el1
    bl      stack_overflow

user_without_task:
    bl      user_without_task_panic

exception_common:
    stp     x2, x3, [sp, #16]
    stp     x4, x5, [sp, #32]
    stp     x6, x7, [sp, #48]
    stp     x8, x9, [sp, #64]
    stp     x10, x11, [sp, #80]
    stp     x12, x13, [sp, #96]
    stp     x14, x15, [sp, #112]
    stp     x16, x17, [sp, #128]
    stp     x18, x19, [sp, #144]
    stp     x20, x21, [sp, #160]
    stp     x22, x23, [sp, #176]
    stp     x24, x25, [sp, #192]
    stp     x26, x27, [sp, #208]
    stp     x28, x29, [sp, #224]
    mrs     x2, elr_el1
    stp     x30, x2, [sp, #240]
    mrs     x3, spsr_el1
    mrs     x4, fpcr
    stp     x3, x4, [sp, #256]
    mrs     x5, fpsr
    str     x5, [sp, #272]
    stp     q0, q1, [sp, #288]
    stp     q2, q3, [sp, #320]
    stp     q4, q5, [sp, #352]
    stp     q6, q7, [sp, #384]
    stp     q8, q9, [sp, #416]
    stp     q10, q11, [sp, #448]
    stp     q12, q13, [sp, #480]
    stp     q14, q15, [sp, #512]
    stp     q16, q17, [sp, #544]
    stp     q18, q19, [sp, #576]
    stp     q20, q21, [sp, #608]
    stp     q22, q23, [sp, #640]
    stp     q24, q25, [sp, #672]
    stp     q26, q27, [sp, #704]
    stp     q28, q29, [sp, #736]
    stp     q30, q31, [sp, #768]

    mov     x0, sp
    bl      exception_dispatch

    ldp     q0, q1, [sp, #288]
    ldp     q2, q3, [sp, #320]
    ldp     q4, q5, [sp, #352]
    ldp     q6, q7, [sp, #384]
    ldp     q8, q9, [sp, #416]
    ldp     q10, q11, [sp, #448]
    ldp     q12, q13, [sp, #480]
    ldp     q14, q15, [sp, #512]
    ldp     q16, q17, [sp, #544]
    ldp     q18, q19, [sp, #576]
    ldp     q20, q21, [sp, #608]
    ldp     q22, q23, [sp, #640]
    ldp     q24, q25, [sp, #672]
    ldp     q26, q27, [sp, #704]
    ldp     q28, q29, [sp, #736]
    ldp     q30, q31, [sp, #768]
    ldp     x3, x4, [sp, #256]
    ldr     x5, [sp, #272]
    msr     spsr_el1, x3
    msr     fpcr, x4
    msr     fpsr, x5
    ldp     x30, x2, [sp, #240]
    msr     elr_el1, x2
    ldp     x0, x1, [sp]
    ldp     x2, x3, [sp, #16]
    ldp     x4, x5, [sp, #32]
    ldp     x6, x7, [sp, #48]
    ldp     x8, x9, [sp, #64]
    ldp     x10, x11, [sp, #80]
    ldp     x12, x13, [sp, #96]
    ldp     x14, x15, [sp, #112]
    ldp     x16, x17, [sp, #128]
    ldp     x18, x19, [sp, #144]
    ldp     x20, x21, [sp, #160]
    ldp     x22, x23, [sp, #176]
    ldp     x24, x25, [sp, #192]
    ldp     x26, x27, [sp, #208]
    ldp     x28, x29, [sp, #224]
    add     sp, sp, #{frame}
    eret

.balign 16
.global task_enter
task_enter:
    sub     sp, sp, #{save}
    stp     x19, x20, [sp]
    stp     x21, x22, [sp, #16]
    stp     x23, x24, [sp, #32]
    stp     x25, x26, [sp, #48]
    stp     x27, x28, [sp, #64]
    stp     x29, x30, [sp, #80]
    stp     d8, d9, [sp, #96]
    stp     d10, d11, [sp, #112]
    stp     d12, d13, [sp, #128]
    stp     d14, d15, [sp, #144]
    mrs     x1, fpcr
    mrs     x2, fpsr
    stp     x1, x2, [sp, #160]
    mrs     x1, daif
    str     x1, [sp, #176]
    msr     daifset, #0xf
    msr     tpidr_el1, x0
    ldp     x1, x2, [x0, #248]
    msr     sp_el0, x1
    msr     elr_el1, x2
    ldp     x1, x2, [x0, #264]
    msr     spsr_el1, x1
    msr     fpcr, x2
    ldr     x1, [x0, #280]
    msr     fpsr, x1
    ldp     q0, q1, [x0, #304]
    ldp     q2, q3, [x0, #336]
    ldp     q4, q5, [x0, #368]
    ldp     q6, q7, [x0, #400]
    ldp     q8, q9, [x0, #432]
    ldp     q10, q11, [x0, #464]
    ldp     q12, q13, [x0, #496]
    ldp     q14, q15, [x0, #528]
    ldp     q16, q17, [x0, #560]
    ldp     q18, q19, [x0, #592]
    ldp     q20, q21, [x0, #624]
    ldp     q22, q23, [x0, #656]
    ldp     q24, q25, [x0, #688]
    ldp     q26, q27, [x0, #720]
    ldp     q28, q29, [x0, #752]
    ldp     q30, q31, [x0, #784]
    ldp     x2, x3, [x0, #16]
    ldp     x4, x5, [x0, #32]
    ldp     x6, x7, [x0, #48]
    ldp     x8, x9, [x0, #64]
    ldp     x10, x11, [x0, #80]
    ldp     x12, x13, [x0, #96]
    ldp     x14, x15, [x0, #112]
    ldp     x16, x17, [x0, #128]
    ldp     x18, x19, [x0, #144]
    ldp     x20, x21, [x0, #160]
    ldp     x22, x23, [x0, #176]
    ldp     x24, x25, [x0, #192]
    ldp     x26, x27, [x0, #208]
    ldp     x28, x29, [x0, #224]
    ldr     x30, [x0, #240]
    ldp     x0, x1, [x0]
    eret

user_exit:
    stp     x4, x5, [x0, #32]
    stp     x6, x7, [x0, #48]
    stp     x8, x9, [x0, #64]
    stp     x10, x11, [x0, #80]
    stp     x12, x13, [x0, #96]
    stp     x14, x15, [x0, #112]
    stp     x16, x17, [x0, #128]
    stp     x18, x19, [x0, #144]
    stp     x20, x21, [x0, #160]
    stp     x22, x23, [x0, #176]
    stp     x24, x25, [x0, #192]
    stp     x26, x27, [x0, #208]
    stp     x28, x29, [x0, #224]
    ldp     x4, x5, [sp], #16
    stp     x4, x5, [x0]
    mrs     x4, sp_el0
    stp     x30, x4, [x0, #240]
    mrs     x4, elr_el1
    mrs     x5, spsr_el1
    stp     x4, x5, [x0, #256]
    mrs     x4, fpcr
    mrs     x5, fpsr
    stp     x4, x5, [x0, #272]
    mrs     x4, esr_el1
    mrs     x5, far_el1
    stp     x4, x5, [x0, #288]
    stp     q0, q1, [x0, #304]
    stp     q2, q3, [x0, #336]
    stp     q4, q5, [x0, #368]
    stp     q6, q7, [x0, #400]
    stp     q8, q9, [x0, #432]
    stp     q10, q11, [x0, #464]
    stp     q12, q13, [x0, #496]
    stp     q14, q15, [x0, #528]
    stp     q16, q17, [x0, #560]
    stp     q18, q19, [x0, #592]
    stp     q20, q21, [x0, #624]
    stp     q22, q23, [x0, #656]
    stp     q24, q25, [x0, #688]
    stp     q26, q27, [x0, #720]
    stp     q28, q29, [x0, #752]
    stp     q30, q31, [x0, #784]
    msr     tpidr_el1, xzr
    mov     x0, x2
    ldp     x1, x2, [sp, #160]
    msr     fpcr, x1
    msr     fpsr, x2
    ldp     d8, d9, [sp, #96]
    ldp     d10, d11, [sp, #112]
    ldp     d12, d13, [sp, #128]
    ldp     d14, d15, [sp, #144]
    ldp     x19, x20, [sp]
    ldp     x21, x22, [sp, #16]
    ldp     x23, x24, [sp, #32]
    ldp     x25, x26, [sp, #48]
    ldp     x27, x28, [sp, #64]
    ldp     x29, x30, [sp, #80]
    ldr     x1, [sp, #176]
    add     sp, sp, #{save}
    msr     daif, x1
    ret
"#,
    frame = const FRAME_SIZE,
    save = const SAVE_SIZE,
    stack_bit = const STACK_BIT,
);

const STACK_BIT: u32 = 18;

const KINDS: [&str; 16] = [
    "sync (EL1, SP0)",
    "IRQ (EL1, SP0)",
    "FIQ (EL1, SP0)",
    "SError (EL1, SP0)",
    "sync",
    "IRQ",
    "FIQ",
    "SError",
    "sync (EL0)",
    "IRQ (EL0)",
    "FIQ (EL0)",
    "SError (EL0)",
    "sync (EL0, 32-bit)",
    "IRQ (EL0, 32-bit)",
    "FIQ (EL0, 32-bit)",
    "SError (EL0, 32-bit)",
];

const KIND_SYNC: u64 = 4;
const KIND_IRQ: u64 = 5;
pub const KIND_SYNC_EL0: u64 = 8;
pub const KIND_IRQ_EL0: u64 = 9;
const EC_BRK64: u64 = 0x3c;
const EC_DATA_ABORT: u64 = 0x25;

static BREAKPOINTS: AtomicU64 = AtomicU64::new(0);
static PROBING: AtomicBool = AtomicBool::new(false);
static PROBE_FAULTS: AtomicU64 = AtomicU64::new(0);
static RECOVER: [AtomicBool; crate::smp::MAX_CORES] = [const { AtomicBool::new(false) }; crate::smp::MAX_CORES];
static RECOVERED: [AtomicBool; crate::smp::MAX_CORES] = [const { AtomicBool::new(false) }; crate::smp::MAX_CORES];

unsafe extern "C" {
    fn task_enter(regs: *mut Regs) -> u64;
}

pub fn init() {
    unsafe {
        core::arch::asm!(
            "adrp {0}, exception_vectors",
            "add {0}, {0}, :lo12:exception_vectors",
            "msr vbar_el1, {0}",
            "isb",
            out(reg) _,
            options(nostack, preserves_flags),
        );
        set_sysreg!(tpidr_el1, 0);
    };
}

/// Run a task until it traps to the kernel, saving the kernel context.
///
/// # Safety
/// `regs` must hold a coherent user context (return path, stack and, for
/// `task_enter`, a saved kernel frame at the offsets the vector code uses).
pub unsafe fn enter(regs: &mut Regs) -> u64 {
    unsafe { task_enter(regs) }
}

const SCTLR_SA0: u64 = 1 << 4;
const SCTLR_UMA: u64 = 1 << 9;
const SCTLR_DZE: u64 = 1 << 14;
const SCTLR_UCT: u64 = 1 << 15;
const SCTLR_NTWI: u64 = 1 << 16;
const SCTLR_NTWE: u64 = 1 << 18;
const SCTLR_UCI: u64 = 1 << 26;
const CNTKCTL_EL0VCTEN: u64 = 1 << 1;
const MDSCR_SS: u64 = 1;

/// Permit and configure EL0 execution: user stack switching, unprivileged
/// cache operations and CNTVCT reads, no traps of WFE/WFI at EL0. Called
/// before the first entry to a task after the user window changed.
pub fn init_user() {
    let sctlr = sysreg!(sctlr_el1) & !(SCTLR_UMA | SCTLR_NTWI | SCTLR_NTWE);
    unsafe {
        set_sysreg!(sctlr_el1, sctlr | SCTLR_SA0 | SCTLR_DZE | SCTLR_UCT | SCTLR_UCI);
        set_sysreg!(cntkctl_el1, CNTKCTL_EL0VCTEN);
        set_sysreg!(tpidrro_el0, 0);
    }
    cpu::isb();
}

/// Arm or disarm hardware single-stepping in the core debug registers, waking the
/// core from debug halt first (OS lock access). The caller keeps its own
/// per-core record of the armed state.
///
/// # Safety
/// Arms processor debug state; stepping must be disarmed before the task is
/// torn down, or the core takes a debug exception on the next instruction.
pub unsafe fn set_single_step(on: bool) {
    unsafe {
        set_sysreg!(oslar_el1, 0);
        set_sysreg!(mdscr_el1, if on { MDSCR_SS } else { 0 });
    }
    cpu::isb();
}

pub fn kind_name(kind: u64) -> &'static str {
    KINDS[kind as usize & 15]
}

pub fn breakpoints() -> u64 {
    BREAKPOINTS.load(Ordering::Relaxed)
}

pub fn probe_faults(addr: u64, write: bool) -> bool {
    let before = PROBE_FAULTS.load(Ordering::Relaxed);
    PROBING.store(true, Ordering::Relaxed);
    unsafe {
        match (write, addr & 3 == 0) {
            (true, true) => core::arch::asm!("ldr {v:w}, [{a}]", "str {v:w}, [{a}]", a = in(reg) addr, v = out(reg) _, options(nostack)),
            (true, false) => core::arch::asm!("ldrb {v:w}, [{a}]", "strb {v:w}, [{a}]", a = in(reg) addr, v = out(reg) _, options(nostack)),
            (false, true) => core::arch::asm!("ldr {v:w}, [{a}]", a = in(reg) addr, v = out(reg) _, options(nostack)),
            (false, false) => core::arch::asm!("ldrb {v:w}, [{a}]", a = in(reg) addr, v = out(reg) _, options(nostack)),
        }
    }
    PROBING.store(false, Ordering::Relaxed);
    PROBE_FAULTS.load(Ordering::Relaxed) != before
}

pub fn store_user(addr: u64, value: u64) -> bool {
    let core = crate::smp::core_id();
    RECOVERED[core].store(false, Ordering::Relaxed);
    RECOVER[core].store(true, Ordering::Relaxed);
    unsafe { core::arch::asm!("sttr {v}, [{a}]", a = in(reg) addr, v = in(reg) value, options(nostack)) };
    RECOVER[core].store(false, Ordering::Relaxed);
    !RECOVERED[core].load(Ordering::Relaxed)
}

pub fn store_user32(addr: u64, value: u32) -> bool {
    let core = crate::smp::core_id();
    RECOVERED[core].store(false, Ordering::Relaxed);
    RECOVER[core].store(true, Ordering::Relaxed);
    unsafe { core::arch::asm!("sttr {v:w}, [{a}]", a = in(reg) addr, v = in(reg) value, options(nostack)) };
    RECOVER[core].store(false, Ordering::Relaxed);
    !RECOVERED[core].load(Ordering::Relaxed)
}

pub fn store_user8(addr: u64, value: u8) -> bool {
    let core = crate::smp::core_id();
    RECOVERED[core].store(false, Ordering::Relaxed);
    RECOVER[core].store(true, Ordering::Relaxed);
    unsafe { core::arch::asm!("sttrb {v:w}, [{a}]", a = in(reg) addr, v = in(reg) value as u32, options(nostack)) };
    RECOVER[core].store(false, Ordering::Relaxed);
    !RECOVERED[core].load(Ordering::Relaxed)
}

pub fn load_user8(addr: u64) -> Option<u8> {
    let core = crate::smp::core_id();
    let value: u32;
    RECOVERED[core].store(false, Ordering::Relaxed);
    RECOVER[core].store(true, Ordering::Relaxed);
    unsafe { core::arch::asm!("mov {v:w}, wzr", "ldtrb {v:w}, [{a}]", a = in(reg) addr, v = out(reg) value, options(nostack)) };
    RECOVER[core].store(false, Ordering::Relaxed);
    (!RECOVERED[core].load(Ordering::Relaxed)).then_some(value as u8)
}

pub fn copy_to_user(addr: u64, data: &[u8]) -> bool {
    if addr.checked_add(data.len() as u64).is_none() {
        return false;
    }
    let mut at = addr;
    let (words, tail) = data.as_chunks::<8>();
    for w in words {
        if !store_user(at, u64::from_le_bytes(*w)) {
            return false;
        }
        at += 8;
    }
    for &b in tail {
        if !store_user8(at, b) {
            return false;
        }
        at += 1;
    }
    true
}

pub fn copy_from_user(addr: u64, out: &mut [u8]) -> bool {
    if addr.checked_add(out.len() as u64).is_none() {
        return false;
    }
    let mut at = addr;
    let (words, tail) = out.as_chunks_mut::<8>();
    for w in words {
        let Some(v) = load_user(at) else { return false };
        *w = v.to_le_bytes();
        at += 8;
    }
    for b in tail {
        let Some(v) = load_user8(at) else { return false };
        *b = v;
        at += 1;
    }
    true
}

pub fn load_user(addr: u64) -> Option<u64> {
    let core = crate::smp::core_id();
    let value: u64;
    RECOVERED[core].store(false, Ordering::Relaxed);
    RECOVER[core].store(true, Ordering::Relaxed);
    unsafe { core::arch::asm!("mov {v}, xzr", "ldtr {v}, [{a}]", a = in(reg) addr, v = out(reg) value, options(nostack)) };
    RECOVER[core].store(false, Ordering::Relaxed);
    (!RECOVERED[core].load(Ordering::Relaxed)).then_some(value)
}

pub fn load_user32(addr: u64) -> Option<u32> {
    let core = crate::smp::core_id();
    let value: u32;
    RECOVERED[core].store(false, Ordering::Relaxed);
    RECOVER[core].store(true, Ordering::Relaxed);
    unsafe { core::arch::asm!("mov {v:w}, wzr", "ldtr {v:w}, [{a}]", a = in(reg) addr, v = out(reg) value, options(nostack)) };
    RECOVER[core].store(false, Ordering::Relaxed);
    (!RECOVERED[core].load(Ordering::Relaxed)).then_some(value)
}

fn class(ec: u64) -> &'static str {
    match ec {
        0x00 => "undefined instruction",
        0x07 => "FP/SIMD access trap",
        0x15 => "SVC",
        0x20 | 0x21 => "instruction abort",
        0x22 => "PC alignment fault",
        0x24 | 0x25 => "data abort",
        0x26 => "SP alignment fault",
        0x2f => "SError",
        0x3c => "breakpoint",
        _ => "other",
    }
}

#[unsafe(no_mangle)]
extern "C" fn exception_dispatch(frame: &mut TrapFrame, kind: u64) {
    match kind {
        KIND_IRQ | KIND_IRQ_EL0 if crate::smp::core_id() == 0 => {
            let start = crate::timer::now();
            irq::handle();
            crate::smp::lap_irq(crate::timer::now().saturating_sub(start));
        }
        KIND_IRQ | KIND_IRQ_EL0 => irq::handle(),
        KIND_SYNC => {
            let esr = sysreg!(esr_el1);
            if esr >> 26 == EC_BRK64 {
                BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
                frame.elr += 4;
                return;
            }
            let core = crate::smp::core_id();
            if esr >> 26 == EC_DATA_ABORT && RECOVER[core].swap(false, Ordering::Relaxed) {
                RECOVERED[core].store(true, Ordering::Relaxed);
                frame.elr += 4;
                return;
            }
            if esr >> 26 == EC_DATA_ABORT && PROBING.swap(false, Ordering::Relaxed) {
                PROBE_FAULTS.fetch_add(1, Ordering::Relaxed);
                frame.elr += 4;
                return;
            }
            fatal(frame, kind)
        }
        _ => fatal(frame, kind),
    }
}

#[unsafe(no_mangle)]
extern "C" fn user_without_task_panic() -> ! {
    panic!("exception from EL0 with no app running, ELR {:#x}, ESR {:#x}", sysreg!(elr_el1), sysreg!(esr_el1))
}

#[unsafe(no_mangle)]
extern "C" fn stack_overflow(sp: u64, elr: u64) -> ! {
    panic!(
        "kernel stack overflow: SP {:#x} below the stack, guard page at {:#x}, at {:#x}, FAR {:#x}",
        sp + FRAME_SIZE as u64,
        crate::mmu::stack_guard(),
        elr,
        sysreg!(far_el1)
    )
}

fn fatal(frame: &TrapFrame, kind: u64) -> ! {
    let esr = sysreg!(esr_el1);
    panic!(
        "{} exception: {} (ESR {:#x}) at {:#x}, FAR {:#x}, SPSR {:#x}, LR {:#x}",
        KINDS[kind as usize & 15],
        class(esr >> 26),
        esr,
        frame.elr,
        sysreg!(far_el1),
        frame.spsr,
        frame.x[30],
    )
}
