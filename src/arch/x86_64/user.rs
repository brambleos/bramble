//! User-mode (ring 3) entry and exit for the Dell Wyse 5070.
//!
//! The x86_64 counterpart of `arch/aarch64/exception.rs`, for the kernel
//! half of the `exception` contract in `docs/arch.md`:
//!
//! - [`Regs`]: the saved user state. The public prefix (through `q`,
//!   816 bytes) is byte-identical to the AArch64 frame, so the shared
//!   code and the ptrace/coredump register views (one conversion
//!   function, [`gregs`]) work unchanged. The x86 tail - full RFLAGS,
//!   CS/SS, the thread's FS base, the scheduler's saved context, and a
//!   512-byte FXSAVE image - follows at fixed offsets below.
//! - RFLAGS to SPSR translation ([`rflags_to_spsr`]) and back
//!   ([`spsr_to_rflags`]): NZCV at bits 31..28, SPSR.SS is TF.
//! - ESR/FAR synthesis ([`synthesize_esr_far`]) in the AArch64 encoding
//!   the shared decoders (`task.rs`, `shell/app.rs`, `shell/faultcode.rs`)
//!   expect.
//! - [`enter`] returns to user mode (SYSRET for SYSCALL returns, IRETQ
//!   otherwise); [`user_trap`] and [`from_syscall`] are the two ways a
//!   user execution reaches the kernel.
//!
//! The model matches AArch64: every user trap returns to the resumer,
//! which resolves it (page fault, signal, syscall) and re-enters; user
//! code never resumes from a kernel trap handler directly. The IDT
//! epilogue and the SYSCALL epilogue both restore the scheduler context
//! that [`enter`] parked in the task's tail and `ret` into it.
//!
//! CR4.FSGSBASE is on: every switch saves and restores the thread's FS
//! base with `rdfsbase`/`wrfsbase`. The user's GS base is never trusted;
//! the per-core area is read only through the kernel GS, which both
//! entry points establish with an explicit `swapgs` as their first
//! register operation. NMI/#MC/#DB arrive on IST stacks without any
//! swap state and must reach per-core data from the IST or from
//! `IA32_KERNEL_GS_BASE`, never from a guessed GS.
//!
//! # Cost
//!
//! A SYSCALL entry is one `swapgs`, the user `RSP` parked in the per-core
//! area, fifteen register pushes, the `x86_syscall_frame` call and an
//! `fxsave` of the XMM state: roughly 40 to 60 cycles, the `fxsave`
//! dominating. It is paid on every system call, not on every timer or
//! device interrupt, so the cost lands only when the user actually calls
//! in. The return is one `swapgs` plus a `sysret` (or an `iretq` when the
//! frame is not a syscall return): a few cycles. The `fxsave`/`fxrstor`
//! is per switch, not per instruction, because the kernel cannot tell
//! when the user's floating-point state next changes; it is the price of
//! owning the FP registers lazily.

#[cfg(target_arch = "x86_64")]
use core::arch::asm;

#[cfg(target_arch = "x86_64")]
use super::cr;
#[cfg(target_arch = "x86_64")]
use super::gdt;
#[cfg(target_arch = "x86_64")]
use super::idt;
#[cfg(target_arch = "x86_64")]
use super::msr;

/// A synchronous trap taken while the current task was in user mode
/// (the AArch64 vector 8).
pub const KIND_SYNC_EL0: u64 = 8;
/// An asynchronous device interrupt taken while in user mode
/// (the AArch64 vector 9).
pub const KIND_IRQ_EL0: u64 = 9;

/// Bits of `spsr` the shared code keeps and re-applies on entry:
/// N, Z, C, V and the single-step SS bit.
pub const SPSR_NZCV: u64 = 0xF000_0000;
pub const SPSR_SS: u64 = 1 << 21;

/// EC fields for the synthesised ESR. The shared decoder reads
/// `esr >> 26`; the values are the AArch64 ones it already switches on.
const EC_UNKNOWN: u64 = 0x00;
const EC_NMI: u64 = 0x07;
const EC_SVC64: u64 = 0x15;
const EC_SYSTEM_REGISTER: u64 = 0x18;
const EC_INSTRUCTION_ABORT: u64 = 0x20;
const EC_DATA_ABORT: u64 = 0x24;
const EC_SP_ALIGNMENT: u64 = 0x26;
const EC_FP: u64 = 0x2c;
const EC_SERROR: u64 = 0x2f;
const EC_SOFTWARE_STEP: u64 = 0x32;
const EC_BRK: u64 = 0x3c;

/// AArch64 DFSC values in the low six ESR bits.
const DFSC_ALIGNMENT: u64 = 0x21;
const FSC_NOTPRESENT: u64 = 0x04;
const FSC_PERMISSION: u64 = 0x0a;
/// ESR.WnR: the fault was a write.
const ESR_WRITE: u64 = 1 << 6;

/// RFLAGS bits (Intel SDM vol. 3, 7.1/7.2).
const F_CF: u64 = 1 << 0;
const F_BIT1: u64 = 1 << 1;
const F_PF: u64 = 1 << 2;
const F_AF: u64 = 1 << 4;
const F_ZF: u64 = 1 << 6;
const F_SF: u64 = 1 << 7;
const F_TF: u64 = 1 << 8;
const F_IF: u64 = 1 << 9;
const F_DF: u64 = 1 << 10;
const F_OF: u64 = 1 << 11;
const F_IOPL: u64 = 3 << 12;
const F_NT: u64 = 1 << 14;
const F_RF: u64 = 1 << 16;
const F_VM: u64 = 1 << 17;
const F_AC: u64 = 1 << 18;
const F_VF: u64 = 1 << 19;
const F_ID: u64 = 1 << 21;
/// What SYSCALL clears in RFLAGS on entry (IA32_FMASK): IF, TF, DF, AC
/// and NT. The arithmetic flags CF, ZF, SF, OF, PF and AF survive the
/// call, as the SDM default FMASK does.
pub const FMASK: u64 = F_IF | F_TF | F_DF | F_AC | F_NT;
/// CR4.TSD, Time Stamp Disable: clear it so the TSC reads in ring 3.
const CR4_TSD: u64 = 1 << 4;

/// RFLAGS restored when a fresh task first enters user mode:
/// interrupts on, virtual-8086 flags valid, the rest off.
const RFLAGS_USER_DEFAULT: u64 = F_BIT1 | F_IF | F_VF;
/// The MXCSR a fresh task starts with: default rounding, all exception
/// masks on. The x87 status word starts clean.
pub const MXCSR_DEFAULT: u64 = 0x1F80;

// The public prefix ends here: the last AArch64-compatible byte.
pub const PUB_SIZE: usize = 816;

// Tail offsets inside `Regs`, relative to the public prefix.
pub const OFF_RFLAGS: usize = 0;
pub const OFF_CS: usize = 8;
pub const OFF_SS: usize = 10;
pub const OFF_FLAGS: usize = 12;
pub const OFF_KSP: usize = 16;
pub const OFF_FS_BASE: usize = 24;
pub const OFF_K_RBP: usize = 32;
pub const OFF_K_R12: usize = 40;
pub const OFF_K_R13: usize = 48;
pub const OFF_K_R14: usize = 56;
pub const OFF_K_R15: usize = 64;
pub const OFF_FXSAVE: usize = 80;
/// Bytes from the public prefix to the end of the struct.
pub const TAIL_SIZE: usize = 592;

/// bit 0: the last return to user went by SYSRET, so the next return
/// may. bit 1: the FPU/SSE hardware holds the task's current state
/// (CR0.TS is clear and it has been used since the last switch).
pub const FLAG_FROM_SYSCALL: u64 = 1;
pub const FLAG_FPU_LOADED: u64 = 2;

/// The entry and exit assembly hardcode these offsets; this assert
/// keeps the struct and the assembly in step in every build.
const _REGS_LAYOUT: () = {
    assert!(core::mem::offset_of!(Regs, x) == 0);
    assert!(core::mem::offset_of!(Regs, sp) == 248);
    assert!(core::mem::offset_of!(Regs, pc) == 256);
    assert!(core::mem::offset_of!(Regs, spsr) == 264);
    assert!(core::mem::offset_of!(Regs, fpcr) == 272);
    assert!(core::mem::offset_of!(Regs, fpsr) == 280);
    assert!(core::mem::offset_of!(Regs, esr) == 288);
    assert!(core::mem::offset_of!(Regs, far) == 296);
    assert!(core::mem::offset_of!(Regs, q) == 304);
    assert!(core::mem::offset_of!(Regs, rflags) == 816);
    assert!(core::mem::offset_of!(Regs, cs) == 824);
    assert!(core::mem::offset_of!(Regs, ss) == 826);
    assert!(core::mem::offset_of!(Regs, flags) == 828);
    assert!(core::mem::offset_of!(Regs, ksp) == 832);
    assert!(core::mem::offset_of!(Regs, fs_base) == 840);
    assert!(core::mem::offset_of!(Regs, k_rbp) == 848);
    assert!(core::mem::offset_of!(Regs, k_r12) == 856);
    assert!(core::mem::offset_of!(Regs, k_r13) == 864);
    assert!(core::mem::offset_of!(Regs, k_r14) == 872);
    assert!(core::mem::offset_of!(Regs, k_r15) == 880);
    assert!(core::mem::offset_of!(Regs, fxsave) == 896);
    assert!(core::mem::size_of::<Regs>() == 1408);
    assert!(core::mem::size_of::<Regs>().is_multiple_of(16));
};

/// The saved user state, as the shared code sees it.
///
/// The public prefix matches the AArch64 `Regs` field for field, and
/// `task.rs` and the signal and coredump code index it blindly; the
/// ptrace/coredump views convert it through [`gregs`]/[`gregs_to_regs`]
/// only. The tail is x86 glue the shared code never reads:
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Regs {
    // Public prefix, byte-identical to the AArch64 frame.
    /// Argument and result registers. On Intel `x[0]..=x[5]` are RDI,
    /// RSI, RDX, R10, R8, R9, `x[8]` is RAX, and `x[9]..=x[16]` are
    /// RCX, R11, RBX, RBP, R12, R13, R14, R15. The rest exist for the
    /// register views and hold zero.
    pub x: [u64; 31],
    /// The user stack pointer.
    pub sp: u64,
    /// The next user instruction. After a SYSCALL this is already past
    /// the 2-byte instruction, in the RCX the processor left behind.
    pub pc: u64,
    /// SPSR as the shared code knows it: NZCV and SS.
    pub spsr: u64,
    /// MXCSR: the floating-point control and status word.
    pub fpcr: u64,
    /// The x87 status word.
    pub fpsr: u64,
    /// A synthesised AArch64 ESR; see [`synthesize_esr_far`].
    pub esr: u64,
    /// The faulting linear address, or zero.
    pub far: u64,
    /// XMM0..15 in `q[0]..=q[15]`; the rest are zero.
    pub q: [u128; 32],
    // Private x86 tail, fixed offsets above.
    rflags: u64,
    cs: u16,
    ss: u16,
    flags: u8,
    pad: [u8; 3],
    /// The scheduler's stack pointer at the last [`enter`], so the
    /// SYSCALL and trap epilogues can return into it.
    ksp: u64,
    /// The thread's FS base, saved with `rdfsbase` on every entry.
    fs_base: u64,
    k_rbp: u64,
    k_r12: u64,
    k_r13: u64,
    k_r14: u64,
    k_r15: u64,
    pad2: [u8; 8],
    /// The 512-byte FXSAVE image, the FPU state as the processor holds
    /// it. Kept current at every switch and every first use; signal
    /// handlers only ever rewrite the public mirrors, which the next
    /// [`enter`] copies back here.
    fxsave: [u8; 512],
}

impl Regs {
    /// A zeroed frame about to enter at `pc` with stack `sp`, as a
    /// freshly spawned task starts: default flags and MXCSR, user
    /// selectors, no FPU loaded, no syscall return pending.
    pub const fn new(pc: u64, sp: u64) -> Self {
        let mut r = Self {
            x: [0; 31],
            sp: 0,
            pc: 0,
            spsr: 0,
            fpcr: 0,
            fpsr: 0,
            esr: 0,
            far: 0,
            q: [0; 32],
            rflags: 0,
            cs: 0,
            ss: 0,
            flags: 0,
            pad: [0; 3],
            ksp: 0,
            fs_base: 0,
            k_rbp: 0,
            k_r12: 0,
            k_r13: 0,
            k_r14: 0,
            k_r15: 0,
            pad2: [0; 8],
            fxsave: [0; 512],
        };
        r.pc = pc;
        r.sp = sp;
        r.fpcr = MXCSR_DEFAULT;
        r.rflags = RFLAGS_USER_DEFAULT;
        r.cs = 0x2B;
        r.ss = 0x23;
        r
    }
}

/// RFLAGS to SPSR. Only NZCV and SS survive: N is SF, Z is ZF, C is CF,
/// V is OF, and TF is SS. The other flags live on in the private
/// `rflags` and are restored by [`spsr_to_rflags`].
pub fn rflags_to_spsr(rflags: u64) -> u64 {
    let mut s = 0;
    if rflags & F_SF != 0 {
        s |= 1 << 31;
    }
    if rflags & F_ZF != 0 {
        s |= 1 << 30;
    }
    if rflags & F_CF != 0 {
        s |= 1 << 29;
    }
    if rflags & F_OF != 0 {
        s |= 1 << 28;
    }
    if rflags & F_TF != 0 {
        s |= SPSR_SS;
    }
    s
}

/// SPSR to the RFLAGS a task resumes with. The shared code's NZCV and
/// SS are applied over the flags saved at the last entry, and the
/// result is normalised for CPL 3: the reserved bit stays one, IF is
/// forced on (a ring 3 task cannot clear it), PF is one, IOPL and VM
/// are zero, and DF, AC, VF and ID come back as saved.
pub fn spsr_to_rflags(spsr: u64, saved: u64) -> u64 {
    let mut f = saved & !(F_CF | F_ZF | F_SF | F_OF | F_TF);
    if spsr & (1 << 31) != 0 {
        f |= F_SF;
    }
    if spsr & (1 << 30) != 0 {
        f |= F_ZF;
    }
    if spsr & (1 << 29) != 0 {
        f |= F_CF;
    }
    if spsr & (1 << 28) != 0 {
        f |= F_OF;
    }
    // TF is kernel-owned: it comes back only when the resumer set the
    // single-step bit, never from the saved value.
    if spsr & SPSR_SS != 0 {
        f |= F_TF;
    }
    // Normalise the privileged bits for CPL 3: the reserved bit stays
    // one, IF is forced on, PF is one, IOPL, NT, RF and VM are zero,
    // and AC survives only if the task set it.
    f &= !(F_IOPL | F_NT | F_RF | F_VM | F_AC);
    f |= F_BIT1 | F_IF | F_PF | (saved & F_AC);
    f
}

/// AArch64-style ESR and FAR for one Intel vector, in the encoding the
/// shared decoders expect. `dr6` is DR6 at a debug trap and zero
/// otherwise; `cr2` is read by the caller only for a page fault.
///
/// The mapping keeps every outcome the AArch64 world can express inside
/// what `app.rs` and `faultcode.rs` already handle: faults that a page
/// walk can fix come out as data or instruction aborts with a
/// translation or permission FSC, unfixable ones as alignment, system-
/// register, FP, SError or unknown.
pub fn synthesize_esr_far(vector: u8, error: u64, cr2: u64, dr6: u64) -> (u64, u64) {
    match vector {
        // #DE, #BR and the reserved vectors: no AArch64 equivalent that
        // the shared code distinguishes; unknown becomes SIGILL.
        0 | 5 | 6 => (EC_UNKNOWN << 26, 0),
        // #DB: a task single step is step, a hardware or int3 class
        // breakpoint is break.
        1 => {
            let ec = if dr6 & 0x80 != 0 { EC_SOFTWARE_STEP } else { EC_BRK };
            (ec << 26, 0)
        }
        // #NM: first FPU use, lazy. The resumer calls `fpu_activate`.
        7 => (EC_NMI << 26, 0),
        // #TS, #MC, #DF, the virtual-8086 family and the CPUID family:
        // none is fixable from user mode; SError is the closest.
        8 | 9 | 12 | 17 | 19 | 20 | 21 | 22..=31 => (EC_SERROR << 26, 0),
        // #GP from a user is an undefined system operation (an MSR or a
        // syscall with SCE off); the shared code makes it SIGILL.
        13 => (EC_SYSTEM_REGISTER << 26, 0),
        // #NP: a user segment selector that is not present; the closest
        // is a permission data abort with no address.
        10 => (EC_DATA_ABORT << 26 | FSC_PERMISSION, 0),
        // #OF and #SS: the user stack ran past its guard.
        4 | 11 => (EC_SP_ALIGNMENT << 26, 0),
        // #AC: an alignment check on user data.
        16 => (EC_DATA_ABORT << 26 | DFSC_ALIGNMENT, 0),
        // #PF: the one fault the page walk can fix. Bit 0 is P (0:
        // not present, 1: permission), bit 1 the write, bit 4 the
        // instruction fetch.
        14 => {
            let ec = if error & 0x10 != 0 { EC_INSTRUCTION_ABORT } else { EC_DATA_ABORT };
            let fsc = if error & 1 != 0 { FSC_PERMISSION } else { FSC_NOTPRESENT };
            let w = if error & 2 != 0 { ESR_WRITE } else { 0 };
            (ec << 26 | fsc | w, cr2)
        }
        // #MF and #XM: the FPU raised something the masks let through;
        // SIGFPE either way.
        15 | 18 => (EC_FP << 26, 0),
        // #BP (int3) and NMI itself: the latter is kind 9, no syndrome.
        3 => (EC_BRK << 26, 0),
        2 => (0, 0),
        // Device interrupts and everything past 32: kind 9, no syndrome.
        _ => (0, 0),
    }
}

/// True of the addresses SYSRET is allowed to restore: the top sixteen
/// bits all zero or all one. A non-canonical return address falls back
/// to IRETQ, which tolerates any value.
pub fn canonical(a: u64) -> bool {
    // Canonical: the 16 top bits (63:48) all equal bit 47 - the
    // signed 48-bit address range, SDM vol. 2, 4.4.3.
    let top16 = a >> 48;
    let sign = (a >> 47) & 1;
    (top16 == 0 && sign == 0) || (top16 == 0xFFFF && sign == 1)
}

/// The x86-64 register view, in the NT_PRSTATUS / PTRACE_GETREGS order
/// the coredump and ptrace work wants: R15 down to RSP, then the six
/// words the ABI leaves zero. This is the single conversion both
/// directions go through.
pub fn gregs(r: &Regs) -> [u64; 23] {
    let x = &r.x;
    [
        x[16], x[15], x[14], x[13], x[12], x[11], x[10], x[3], x[5], x[4], x[0], x[1], x[2],
        x[9], x[8], r.pc, r.sp, 0, 0, 0, 0, 0, 0,
    ]
}

/// The inverse of [`gregs`]: a register view back into the frame. Only
/// the seventeen named registers are touched; the trailing six words
/// and the rest of `x` keep whatever they held.
pub fn gregs_to_regs(g: &[u64; 23], r: &mut Regs) {
    let x = &mut r.x;
    x[16] = g[0];
    x[15] = g[1];
    x[14] = g[2];
    x[13] = g[3];
    x[12] = g[4];
    x[11] = g[5];
    x[10] = g[6];
    x[3] = g[7];
    x[5] = g[8];
    x[4] = g[9];
    x[0] = g[10];
    x[1] = g[11];
    x[2] = g[12];
    x[9] = g[13];
    x[8] = g[14];
    r.pc = g[15];
    r.sp = g[16];
}

/// The name the shared fault path prints for a kind this module
/// returns. The kernel kinds stay in `exception.rs`.
pub fn kind_name(kind: u64) -> &'static str {
    match kind {
        KIND_SYNC_EL0 => "user-sync",
        KIND_IRQ_EL0 => "user-irq",
        _ => "unknown",
    }
}

// ----------------------------------------------------------------
// x86_64 implementation
// ----------------------------------------------------------------

#[cfg(target_arch = "x86_64")]
unsafe fn rdfsbase() -> u64 {
    let v: u64;
    unsafe {
        asm!(
            "rdfsbase {v}",
            v = out(reg) v,
            options(pure, nomem, nostack, preserves_flags)
        );
    }
    v
}

#[cfg(target_arch = "x86_64")]
unsafe fn wrfsbase(v: u64) {
    unsafe { asm!("wrfsbase {v}", v = in(reg) v, options(nomem, nostack, preserves_flags)) };
}

// `rdr6` (read DR6) is deliberately absent: neither the Rust inline
// assembler nor the host toolchain accepts the mnemonic, and the byte
// encoding `0F 30 /b` is overloaded with WRMSR, so it cannot be emitted
// safely. A debug trap is mapped to the break class in `user_trap`; the
// resumer distinguishes a single step with SPSR.SS.

#[cfg(target_arch = "x86_64")]
unsafe fn cr0_set_ts() {
    let v = cr::cr0() | cr::CR0_TS;
    unsafe { asm!("mov cr0, {v}", v = in(reg) v, options(nomem, nostack)) };
}

#[cfg(target_arch = "x86_64")]
unsafe fn cr0_clear_ts() {
    let v = cr::cr0() & !cr::CR0_TS;
    unsafe { asm!("mov cr0, {v}", v = in(reg) v, options(nomem, nostack)) };
}

#[cfg(target_arch = "x86_64")]
unsafe fn cr4_or(bits: u64) {
    let v = cr::cr4() | bits;
    unsafe { asm!("mov cr4, {v}", v = in(reg) v, options(nomem, nostack)) };
}

/// The task the per-core area points at. `Task` starts with its
/// `Regs`, so the word is the frame.
#[cfg(target_arch = "x86_64")]
unsafe fn per_core_task() -> *mut Regs {
    let t: u64;
    unsafe {
        asm!(
            "mov {t}, qword ptr gs:[{o}]",
            t = out(reg) t,
            o = const gdt::PERCORE_TASK,
            options(nomem, nostack, preserves_flags)
        );
    }
    t as *mut Regs
}

/// The user RSP the SYSCALL entry parked in the per-core scratch.
#[cfg(target_arch = "x86_64")]
unsafe fn per_core_scratch() -> u64 {
    let v: u64;
    unsafe {
        asm!(
            "mov {v}, qword ptr gs:[{o}]",
            v = out(reg) v,
            o = const gdt::PERCORE_SCRATCH,
            options(nomem, nostack, preserves_flags)
        );
    }
    v
}

/// The 512-byte FXSAVE image as offsets inside it, per the SDM
/// table for 64-bit mode: the x87 status word at 4, MXCSR at 160,
/// MXCSR_STATUS at 164, XMM0 at 168.
const FXSW_SWD: usize = 4;
const FXSW_MXCSR: usize = 160;
const FXSW_MXCSR_STATUS: usize = 164;
const FXSW_XMM0: usize = 168;

/// Copy the public mirrors (MXCSR, the x87 word, XMM0..15) into the
/// FXSAVE image. The image is the state the next `fpu_activate` will
/// restore, so a signal handler's rewrite of the mirrors reaches the
/// hardware on the next first use. MXCSR_STATUS is left as the image
/// holds it; it has no public mirror.
#[cfg(target_arch = "x86_64")]
unsafe fn store_fpu_area(r: &mut Regs) {
    unsafe {
        let area = (r as *mut Regs as *mut u8).add(PUB_SIZE + OFF_FXSAVE);
        core::ptr::write(area.add(FXSW_MXCSR) as *mut u32, r.fpcr as u32);
        core::ptr::write(area.add(FXSW_SWD) as *mut u32, r.fpsr as u32);
        for (i, q) in r.q.iter().enumerate().take(16) {
            core::ptr::write(
                area.add(FXSW_XMM0 + 16 * i) as *mut u64,
                (*q & 0xFFFF_FFFF_FFFF_FFFF) as u64,
            );
            core::ptr::write(area.add(FXSW_XMM0 + 16 * i + 8) as *mut u64, (*q >> 64) as u64);
        }
    }
}

/// Lift the public mirrors out of the FXSAVE image after a `fxsave`
/// or `fxrstor`, so the signal and coredump paths always see the state
/// the hardware holds.
#[cfg(target_arch = "x86_64")]
unsafe fn lift_fpu_area(r: &mut Regs) {
    unsafe {
        let area = (r as *mut Regs as *mut u8).add(PUB_SIZE + OFF_FXSAVE);
        r.fpcr = core::ptr::read(area.add(FXSW_MXCSR) as *const u32) as u64;
        r.fpsr = core::ptr::read(area.add(FXSW_SWD) as *const u32) as u64;
        for (i, q) in r.q.iter_mut().enumerate() {
            if i < 16 {
                let lo = core::ptr::read(area.add(FXSW_XMM0 + 16 * i) as *const u64);
                let hi = core::ptr::read(area.add(FXSW_XMM0 + 16 * i + 8) as *const u64);
                *q = ((hi as u128) << 64) | lo as u128;
            } else {
                *q = 0;
            }
        }
    }
}

/// The last word of a user trap: if the FPU hardware is loaded, keep
/// the image and the mirrors current with what the task ran.
#[cfg(target_arch = "x86_64")]
unsafe fn save_fpu(r: &mut Regs) {
    if (r.flags & (FLAG_FPU_LOADED as u8)) == 0 {
        return;
    }
    unsafe {
        let area = (r as *mut Regs as *mut u8).add(PUB_SIZE + OFF_FXSAVE);
        asm!("fxsave [{}]", in(reg) area, options(nostack, preserves_flags));
        r.flags &= !(FLAG_FPU_LOADED as u8);
        lift_fpu_area(r);
    }
}

/// The resumer's answer to a #NM from user mode: the task's first
/// FPU or SSE use since the last switch. Restore its image, clear TS,
/// and mark the hardware loaded so the next switch saves it.
///
/// # Safety
/// `r` is the live frame of the task running on this core, and no
/// other core is using that task.
#[cfg(target_arch = "x86_64")]
pub unsafe fn fpu_activate(r: *mut Regs) {
    unsafe {
        let area = (r as *mut u8).add(PUB_SIZE + OFF_FXSAVE);
        asm!("fxrstor [{}]", in(reg) area, options(nostack, preserves_flags));
        cr0_clear_ts();
        (*r).flags |= FLAG_FPU_LOADED as u8;
        lift_fpu_area(&mut *r);
    }
}

/// The CPL 3 half of the IDT trap entry: the fault, the interrupt,
/// the breakpoint and the debug trap that a user instruction takes.
/// Saves the task's whole state, synthesises the AArch64 syndrome, and
/// returns the kind the resumer switches on.
///
/// # Safety
/// `frame` is the live 22-word frame the stub built, the per-core area
/// of this core is valid, and the trap really came from CPL 3.
#[cfg(target_arch = "x86_64")]
pub unsafe fn user_trap(frame: &idt::TrapFrame) -> u64 {
    unsafe {
        let r = per_core_task();
        let x = &mut (*r).x;
        x[0] = frame.rdi;
        x[1] = frame.rsi;
        x[2] = frame.rdx;
        x[3] = frame.r10;
        x[4] = frame.r8;
        x[5] = frame.r9;
        x[8] = frame.rax;
        // A real trap preserves RCX and R11; after a SYSCALL they are
        // kernel scratch, so the IDT path keeps what it saw.
        x[9] = frame.rcx;
        x[10] = frame.r11;
        x[11] = frame.rbx;
        x[12] = frame.rbp;
        x[13] = frame.r12;
        x[14] = frame.r13;
        x[15] = frame.r14;
        x[16] = frame.r15;
        (*r).sp = frame.rsp;
        (*r).pc = frame.rip;
        let rflags = frame.rflags;
        (*r).spsr = rflags_to_spsr(rflags);
        (*r).rflags = rflags;
        (*r).cs = (frame.cs & 7) as u16;
        (*r).ss = (frame.ss & 7) as u16;
        (*r).fs_base = rdfsbase();
        // DR6 is not read here: the assemblers this kernel builds with
        // do not accept the `rdr6` mnemonic, and the byte encoding
        // `0F 30 /b` is overloaded with WRMSR, so it cannot be emitted
        // safely. A debug trap therefore maps to the break class; the
        // resumer tells a single step from a breakpoint with SPSR.SS,
        // which it owns.
        let (esr, far) = if frame.vector == 2 || frame.vector >= 32 {
            (0, 0)
        } else {
            synthesize_esr_far(frame.vector as u8, frame.error, cr::cr2(), 0)
        };
        (*r).esr = esr;
        (*r).far = far;
        // The next return to user goes by IRETQ, however the task got
        // here; the SYSRET return is consumed by the fault.
        (*r).flags &= !(FLAG_FROM_SYSCALL as u8);
        save_fpu(&mut *r);
        if frame.vector == 2 || frame.vector >= 32 {
            KIND_IRQ_EL0
        } else {
            KIND_SYNC_EL0
        }
    }
}

/// The Rust half of the SYSCALL entry. `frame` is the fifteen-word
/// block the entry assembly pushed, lowest first: RAX, RCX, RDX, RSI,
/// RDI, R8, R9, R10, R11, RBX, R15, R14, R13, R12, RBP. The last five
/// are the user's callee-saved registers, read at entry because the
/// resumer will use them.
///
/// # Safety
/// `frame` is live on this core's stack and the per-core area is
/// valid.
#[cfg(target_arch = "x86_64")]
pub unsafe fn from_syscall(frame: *const u64) -> u64 {
    let n = |i: usize| unsafe { *frame.add(i) };
    unsafe {
        let r = per_core_task();
        let x = &mut (*r).x;
        x[0] = n(4);
        x[1] = n(3);
        x[2] = n(2);
        x[3] = n(7);
        x[4] = n(5);
        x[5] = n(6);
        x[8] = n(0);
        x[9] = 0;
        x[10] = 0;
        x[11] = n(9);
        x[12] = n(14);
        x[13] = n(13);
        x[14] = n(12);
        x[15] = n(11);
        x[16] = n(10);
        (*r).sp = per_core_scratch();
        (*r).pc = n(1);
        // R11 is RFLAGS already masked by IA32_FMASK; the re-mask keeps
        // it correct even if the MSR were ever set differently.
        let rflags = n(8) & !FMASK;
        (*r).spsr = rflags_to_spsr(rflags);
        (*r).rflags = rflags;
        (*r).cs = 0x2B;
        (*r).ss = 0x23;
        (*r).fs_base = rdfsbase();
        (*r).esr = EC_SVC64 << 26;
        (*r).far = 0;
        (*r).flags |= FLAG_FROM_SYSCALL as u8;
        save_fpu(&mut *r);
        KIND_SYNC_EL0
    }
}

/// Return to user mode with `r` restored. The resumer calls it at the
/// end of a user switch; it stores the scheduler's stack pointer and
/// callee-saved registers in the frame, loads the task's FS base,
/// and gets out of the way.
///
/// The frame goes back by SYSRET when the last user entry was a
/// SYSCALL and the next address is canonical, and by IRETQ otherwise
/// (the IRETQ path builds its frame on the per-core stack, so the
/// switch never writes into user memory).
///
/// # Safety
/// `r` is the live frame of the task this core is about to run.
#[cfg(target_arch = "x86_64")]
pub unsafe fn enter(r: &mut Regs) -> u64 {
    unsafe {
        cr0_set_ts();
        r.flags &= !(FLAG_FPU_LOADED as u8);
        store_fpu_area(r);
    }
    r.rflags = spsr_to_rflags(r.spsr, r.rflags);
    let sysret = (r.flags & (FLAG_FROM_SYSCALL as u8)) != 0 && canonical(r.pc);
    r.flags &= !(FLAG_FROM_SYSCALL as u8);
    unsafe { x86_task_enter(r as *mut Regs, sysret as u8) }
}

/// The host build has no ring 3; the stub exists so the dispatch table
/// and the tests compile, and the tests cover the pure half.
///
/// # Safety
/// No preconditions on the host build; this path is never reached on
/// real hardware.
#[cfg(not(target_arch = "x86_64"))]
pub unsafe fn enter(_r: &mut Regs) -> u64 {
    KIND_SYNC_EL0
}

/// CPUID leaf 1, `ECX`: the feature word that gates FSGSBASE (bit 0),
/// SMEP (bit 9) and SMAP (bit 20). `rbx` is a callee-saved register
/// LLVM keeps for itself, so it is parked in a scratch register around
/// the call, as `cpuid.rs` does.
#[cfg(target_arch = "x86_64")]
unsafe fn cpuid1_ecx() -> u32 {
    let _eax: u32;
    let ecx: u32;
    let _rbx: u64;
    unsafe {
        asm!(
            "mov {t}, rbx",
            "cpuid",
            "xchg {t}, rbx",
            t = out(reg) _rbx,
            inout("eax") 1u32 => _eax,
            inout("ecx") 0u32 => ecx,
            out("edx") _,
            options(nomem, nostack, preserves_flags),
        );
    }
    ecx
}

/// Turn ring 3 on for this core: SYSCALL and SYSRET through the GDT's
/// STAR, IA32_FMASK per the brief, the user-mode CR4 features the CPU
/// has, and CR4.TSD clear so the TSC reads from ring 3. Call it before
/// the first user window is set up on a core.
#[cfg(target_arch = "x86_64")]
pub fn init_user() {
    let f = unsafe { cpuid1_ecx() };
    let mut want = 0u64;
    if f & 1 != 0 {
        want |= cr::CR4_FSGSBASE;
    }
    if f & (1 << 9) != 0 {
        want |= cr::CR4_SMEP;
    }
    if f & (1 << 20) != 0 {
        want |= cr::CR4_SMAP;
    }
    unsafe {
        msr::wrmsr(msr::IA32_EFER, msr::rdmsr(msr::IA32_EFER) | msr::EFER_SCE);
        msr::wrmsr(msr::IA32_LSTAR, x86_syscall_entry as *const () as usize as u64);
        msr::wrmsr(msr::IA32_STAR, gdt::IA32_STAR);
        msr::wrmsr(msr::IA32_FMASK, FMASK);
        cr4_or(want);
        cr::write_cr4(cr::cr4() & !CR4_TSD);
        // A fresh thread starts with no user GS base. The user's value
        // belongs in the *inactive* slot: SYSCALL and the trap stubs open
        // with swapgs, which exchanges it into GS_BASE for the kernel's
        // per-core reads, so zeroing GS_BASE here would blind the kernel
        // to its own area. IA32_KERNEL_GS_BASE holds the other side of
        // that swap, and it is this slot the exit swapgs leaves active.
        msr::wrmsr(msr::IA32_KERNEL_GS_BASE, 0);
    }
}

/// Which IDT gates ring 3 may enter directly with `INT n`. Hardware-raised
/// faults ignore the gate privilege entirely, so DPL 3 buys nothing except
/// for the software vectors, and for most vectors it is a gift to user
/// space: the CPU pushes no error code for a software `INT n`, so the
/// stubs for 8, 10..14, 17, 21, 29 and 30 would read a frame one word off
/// - any program could crash the kernel with `int $13`. `int $2` or
/// `int $8` would also walk into the IST handlers at will. Two vectors
/// earn their DPL 3: #BP (a debugger's INT3 is the whole point) and #OF
/// (`INTO`, legacy but part of the ABI). Everything else stays CPL 0 and
/// software calls to them take a #GP instead.
pub const fn exception_gate_dpl(vector: usize) -> u8 {
    match vector {
        3 | 4 => 3,
        _ => 0,
    }
}

/// No-op here: x86 single stepping is the TF bit of the task's saved
/// RFLAGS, which the resumer holds in SPSR.SS and [`enter`] applies.
/// There is no per-core hardware to toggle, unlike AArch64's SCR.
pub fn set_single_step(_on: bool) {}

// The two entry points in assembly. `x86_syscall_entry` is where
// SYSCALL lands; `x86_syscall_frame` is the Rust `from_syscall`.
// `x86_task_enter` is where `enter` jumps and never returns from.
#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    r#"
.text
.p2align 4
.globl x86_syscall_entry
x86_syscall_entry:
    # SYSCALL swaps nothing: it sets CS and SS from STAR[47:32], masks
    # RFLAGS, and puts the return RIP in RCX and the RFLAGS in R11. The
    # RSP is still the user's, and GS still points at the user's base.
    # swapgs first: from here to the last swapgs on the exit path,
    # %gs names the kernel's per-core area.
    swapgs
    # Park the user RSP in the per-core scratch and move to the
    # per-core kernel stack.
    movq  %rsp, %gs:24
    movq  %gs:16, %rsp
    # Save the fifteen user registers; after the last push the RSP is
    # the RAX slot, the first word of the frame from_syscall reads.
    pushq %rbp
    pushq %r12
    pushq %r13
    pushq %r14
    pushq %r15
    pushq %rbx
    pushq %r11
    pushq %r10
    pushq %r9
    pushq %r8
    pushq %rdi
    pushq %rsi
    pushq %rdx
    pushq %rcx
    pushq %rax
    # The frame base is that RAX slot; 16-byte align for the call.
    movq  %rsp, %rdi
    andq  $-16, %rsp
    call  x86_syscall_frame
    # Back to the scheduler: restore its stack pointer and its
    # callee-saved registers. RAX holds the kind from the call.
    movq  %gs:32, %rdi
    movq  832(%rdi), %rsp
    movq  848(%rdi), %rbp
    movq  856(%rdi), %r12
    movq  864(%rdi), %r13
    movq  872(%rdi), %r14
    movq  880(%rdi), %r15
    sti
    ret

.p2align 4
.globl x86_task_enter
x86_task_enter:
    # RDI = &Regs (the frame), RSI = the sysret flag.
    cli
    # Park the scheduler's stack pointer and callee-saved registers
    # before any of them are clobbered.
    movq  %rsp, 832(%rdi)
    movq  %rbp, 848(%rdi)
    movq  %r12, 856(%rdi)
    movq  %r13, 864(%rdi)
    movq  %r14, 872(%rdi)
    movq  %r15, 880(%rdi)
    # The thread's FS base.
    movq  840(%rdi), %rcx
    wrfsbase %rcx
    # Load the user's registers, keeping RDI as the frame pointer
    # until the very end.
    movq  8(%rdi), %rsi
    movq  16(%rdi), %rdx
    movq  24(%rdi), %r10
    movq  32(%rdi), %r8
    movq  40(%rdi), %r9
    movq  64(%rdi), %rax
    movq  72(%rdi), %rcx
    movq  80(%rdi), %r11
    movq  88(%rdi), %rbx
    movq  96(%rdi), %rbp
    movq  104(%rdi), %r12
    movq  112(%rdi), %r13
    movq  120(%rdi), %r14
    movq  128(%rdi), %r15
    testb %sil, %sil
    jz 1f
    # SYSRET in 64-bit mode: RIP <- RCX, RFLAGS <- R11, CS <-
    # STAR[63:48]+16, SS <- STAR[63:48]+8, and it does not touch RSP,
    # so the user stack is loaded here first. The general register
    # loads above already hold the user's RAX (x[8]) and RDX (x[2]);
    # override RCX and R11 with the return address and the flags, and
    # restore the user's RDI last, before swapgs.
    movq  248(%rdi), %rsp
    movq  256(%rdi), %rcx
    movq  816(%rdi), %r11
    movq  0(%rdi), %rdi
    swapgs
    sysretq
1:
    # IRETQ return: build the five-word frame on the per-core stack.
    # Popped by IRETQ as RIP, CS, RFLAGS, RSP, SS.
    movq  %gs:16, %rsp
    pushq $0x23
    pushq 248(%rdi)
    pushq 816(%rdi)
    pushq $0x2B
    pushq 256(%rdi)
    movq  0(%rdi), %rdi
    swapgs
    iretq
"#,
    options(att_syntax)
);

/// The assembly's call target for the Rust half of SYSCALL.
///
/// # Safety
/// `frame` points at the kernel entry frame the SYSCALL stub built on
/// this core's stack while the call is in flight; no other core owns it.
#[cfg(target_arch = "x86_64")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn x86_syscall_frame(frame: *const u64) -> u64 {
    unsafe { from_syscall(frame) }
}

#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    fn x86_syscall_entry();
    fn x86_task_enter(frame: *mut Regs, sysret: u8) -> u64;
}
