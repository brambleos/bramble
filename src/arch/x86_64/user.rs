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
//! base with `rdfsbase`/`wrfsbase`, and ring 3 may also write its GS base
//! (`wrgsbase`) to any value it likes. That value is the task's own state
//! and the kernel never trusts it: it is held in the frame's `gs_base`
//! field and only ever occupies the inactive MSR slot while the task is in
//! ring 3. Both ring-3 entry points open with an explicit `swapgs` as their
//! first register operation, and the kernel stays in kernel view from that
//! swap until the one final `swapgs` in `x86_task_enter`, after which the
//! exiting task's own base is loaded with `wrgsbase`. Interrupts are off in
//! both swap windows, so only an NMI, #DB, #DF or #MC can arrive where CS
//! names ring 0 but GS does not name the kernel's area; the IDT's entry for
//! those (idt.rs, `x86_ist_trap_common`) decides the swap by comparing
//! GS_BASE with the interrupted core's recorded area instead of testing CS.
//! A fresh task's own base is zero.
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
//! owning the FP registers lazily. The task's own GS base costs `rdgsbase`
//! between two `swapgs` on every ring-3 entry the scheduler sees, and one
//! `wrgsbase` on the way out, less the one `swapgs` the exit to the
//! scheduler used to need. No model-specific register is read or written on
//! either path: those instructions are microcoded and cost far more.

#[cfg(target_arch = "x86_64")]
use core::arch::asm;
use core::sync::atomic::Ordering;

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
/// The SYSCALL bookkeeping after the FXSAVE image: the user's six
/// argument registers, RAX and the return address as the SYSCALL left
/// them, then the answer fixup the adapter registered.
pub const OFF_SYS_ARGS: usize = 592;
/// The task's own GS base sits past the post fixup; the exit asm loads
/// it by this offset after its `swapgs`.
pub const OFF_GS_BASE: usize = 688;
/// Bytes from the public prefix to the end of the struct.
pub const TAIL_SIZE: usize = 696;

/// The SYSCALL instruction's length: a call rewound for a retry from user
/// mode sits this far before the address the SYSCALL returns to.
pub const SYSCALL_LEN: u64 = 2;

/// bit 0: the last return to user went by SYSRET, so the next return
/// may. bit 1: the FPU/SSE hardware holds the task's current state
/// (CR0.TS is clear and it has been used since the last switch).
pub const FLAG_FROM_SYSCALL: u64 = 1;
pub const FLAG_FPU_LOADED: u64 = 2;
/// bit 2: the adapter rewrote the argument registers of a SYSCALL that
/// has not yet gone back to user mode; `sys_args`, `sys_nr`, `sys_ret`
/// and `post` hold what [`finish_syscall`] puts back.
pub const FLAG_SYS_SAVED: u64 = 4;
/// bit 3: the fault this frame reports is the adapter's, for a page of the
/// program's that a call has to reach; the program itself did not fault. bit
/// 4: the full fault path refused that page (its address is in `far`), so the
/// call answers EFAULT instead of asking again.
pub const FLAG_TOUCH: u64 = 8;
pub const FLAG_TOUCH_REFUSED: u64 = 16;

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
    assert!(core::mem::offset_of!(Regs, k_rbx) == 888);
    assert!(core::mem::offset_of!(Regs, fxsave) == 896);
    assert!(core::mem::offset_of!(Regs, sys_args) == PUB_SIZE + OFF_SYS_ARGS);
    assert!(core::mem::offset_of!(Regs, gs_base) == PUB_SIZE + OFF_GS_BASE);
    // The tail is 696 bytes of fields; the struct's alignment is 16 (the
    // u128 lanes), so it pads by one word to 1520.
    assert!(TAIL_SIZE == OFF_GS_BASE + 8);
    assert!(core::mem::size_of::<Regs>() == 1520);
    assert!(core::mem::size_of::<Regs>() % 16 == 0);
};

// Tail accessors for the x86_64 signal path (src/arch/x86_64/signal.rs):
// the shared code treats the private tail as opaque, and the signal
// writer/reader is the only other party that needs it.
impl Regs {
    pub fn x86_rflags(&self) -> u64 { self.rflags }
    pub fn x86_set_rflags(&mut self, v: u64) { self.rflags = v; }
    pub fn x86_cs(&self) -> u16 { self.cs }
    pub fn x86_ss(&self) -> u16 { self.ss }
    pub fn x86_fs_base(&self) -> u64 { self.fs_base }
    pub fn x86_set_fs_base(&mut self, v: u64) { self.fs_base = v; }
    /// The task's own GS base as the last ring-3 entry saw it.
    pub fn x86_gs_base(&self) -> u64 { self.gs_base }
    pub fn x86_set_gs_base(&mut self, v: u64) { self.gs_base = v; }
    pub fn x86_fpu_loaded(&self) -> bool { self.flags & FLAG_FPU_LOADED as u8 != 0 }
    pub fn x86_clear_fpu_loaded(&mut self) { self.flags &= !FLAG_FPU_LOADED as u8; }
    pub fn x86_fxsave(&self) -> &[u8; 512] { &self.fxsave }
    pub fn x86_set_fxsave(&mut self, v: &[u8; 512]) { self.fxsave = *v; }
    /// After rt_sigreturn has put the interrupted state back: nothing of
    /// the rt_sigreturn call itself may be restored over it, and the
    /// return must be IRETQ, since SYSRET would overwrite the RCX and R11
    /// the frame carried.
    /// Keep what the adapter's rewrite of this SYSCALL takes from the
    /// program: the six argument registers, RAX and the return address.
    /// [`finish_syscall`] puts them back on the way out.
    pub fn note_syscall(&mut self) {
        self.sys_args = [self.x[0], self.x[1], self.x[2], self.x[3], self.x[4], self.x[5]];
        self.sys_nr = self.x[8];
        self.sys_ret = self.pc;
        self.flags |= FLAG_SYS_SAVED as u8;
    }
    /// The answer fixup for the call in flight: tag (0 for none) and its
    /// three words, in the order [`finish_syscall`] decodes.
    pub fn set_post(&mut self, post: [u64; 4]) {
        self.post = post;
    }
    /// The call as the program made it - its x86_64 number and its six
    /// argument registers - while the dispatcher works on the rewritten
    /// frame; `None` for a frame not inside such a call. What seccomp
    /// filters, written against the x86_64 table, must be shown.
    pub fn x86_syscall_view(&self) -> Option<(u64, [u64; 6])> {
        (self.flags & FLAG_SYS_SAVED as u8 != 0).then_some((self.sys_nr, self.sys_args))
    }
    pub fn x86_after_sigreturn(&mut self) {
        self.flags &= !((FLAG_SYS_SAVED | FLAG_FROM_SYSCALL) as u8);
        self.post = [0; 4];
    }
}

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
    pub flags: u8,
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
    /// The scheduler's RBX. Callee-saved like the five above; without it
    /// the SYSCALL exit returned into `Task::resume` with the user's RBX,
    /// and resume keeps `self` there (14 Dec: every program died at its
    /// first system call with a misread syndrome).
    k_rbx: u64,
    /// The 512-byte FXSAVE image, the FPU state as the processor holds
    /// it. Kept current at every switch and every first use; signal
    /// handlers only ever rewrite the public mirrors, which the next
    /// [`enter`] copies back here.
    fxsave: [u8; 512],
    /// The user's RDI, RSI, RDX, R10, R8 and R9 at the last SYSCALL. The
    /// adapter rewrites `x[0..6]` into the arm64 argument order the
    /// dispatcher reads, and x86_64 promises the program every register
    /// back but RAX, RCX and R11 (musl's clone keeps the thread function
    /// in R9 across the call; 14 Dec: every new thread jumped to 0).
    sys_args: [u64; 6],
    /// RAX at the last SYSCALL: the x86_64 number, which a call rewound
    /// for a retry from user mode must carry again.
    sys_nr: u64,
    /// Where the last SYSCALL returns to (RCX at entry).
    sys_ret: u64,
    /// The answer fixup the adapter registered for this call: tag, then
    /// its three words. Per task, so a call parked on one core keeps its
    /// fixup while other cores run theirs.
    post: [u64; 4],
    /// The task's own GS base, captured from the inactive slot on every
    /// ring-3 entry and loaded by `x86_task_enter` after its exit
    /// `swapgs`. The value is the task's to choose (WRGSBASE is enabled for
    /// ring 3); the kernel only carries it, never trusts it. It only ever
    /// comes from a register that held it, so it is always canonical and
    /// the load cannot fault.
    pub gs_base: u64,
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
            k_rbx: 0,
            fxsave: [0; 512],
            sys_args: [0; 6],
            sys_nr: 0,
            sys_ret: 0,
            post: [0; 4],
            gs_base: 0,
        };
        // The x87 control word a new process starts with; MXCSR comes from
        // `fpcr` at every `enter`. A zero word unmasks every x87 exception.
        let fcw = FCW_DEFAULT.to_le_bytes();
        r.fxsave[FXSW_FCW] = fcw[0];
        r.fxsave[FXSW_FCW + 1] = fcw[1];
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
/// forced on (a ring 3 task cannot clear it), IOPL and VM are zero, and
/// PF, AF, DF, AC, VF and ID come back as saved.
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
    // one, IF is forced on, IOPL, NT, RF and VM are zero, and AC survives
    // only if the task set it. PF and AF are the task's own, like NZCV: an
    // interrupt can fall between a floating-point comparison, which uses PF
    // for "not a number", and the branch on it.
    f &= !(F_IOPL | F_NT | F_RF | F_VM | F_AC);
    f |= F_BIT1 | F_IF | (saved & F_AC);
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
/// bits all zero or all one. Neither SYSRET nor IRETQ may be given any
/// other: both raise #GP in ring 0, before the return (SDM vol. 2, IRET
/// and SYSRET). [`enter`] answers such an address itself.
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

/// The task's own GS base, out of the inactive slot the entry `swapgs` parked
/// it in. Two swaps around RDGSBASE rather than an RDMSR of that slot, which
/// costs several times as much.
///
/// # Safety
/// Only in kernel view with interrupts off. An NMI or a machine check between
/// the swaps finds the task's base live, which `x86_ist_trap_common` sees.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn parked_gs_base() -> u64 {
    let v: u64;
    unsafe { asm!("swapgs", "rdgsbase {v}", "swapgs", v = out(reg) v, options(nomem, nostack, preserves_flags)) };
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

/// The frame this core is running, as `x86_task_enter` claimed it. Null
/// when the core runs the idle; callers must check.
#[cfg(target_arch = "x86_64")]
pub fn running_task() -> *mut Regs {
    unsafe { per_core_task() }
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

/// The 512-byte FXSAVE image as offsets inside it (Intel SDM vol. 1,
/// table 10-2, the same in 64-bit mode): the x87 control word (16 bits)
/// at 0, the x87 status word (16 bits) at 2, MXCSR at 24, MXCSR_MASK at
/// 28, ST0-ST7 at 32, XMM0-XMM15 at 160. (Until 14 Dec these said status
/// at 4, MXCSR at 160 and XMM0 at 168: every task started with MXCSR 0
/// and an x87 control word of 0, all floating-point exceptions unmasked,
/// and the first inexact x87 result in printf killed the program.)
pub const FXSW_FCW: usize = 0;
pub const FXSW_SWD: usize = 2;
pub const FXSW_MXCSR: usize = 24;
pub const FXSW_XMM0: usize = 160;
/// The x87 control word at reset (FNINIT): every exception masked,
/// 64-bit precision, round to nearest. What the SysV ABI gives a process.
const FCW_DEFAULT: u16 = 0x037F;

/// Copy the public mirrors (MXCSR in `fpcr`, the x87 status word in
/// `fpsr`, XMM0..15) into the FXSAVE image. The image is the state the
/// next `fpu_activate` will restore, so a signal handler's rewrite of the
/// mirrors reaches the hardware on the next first use. The x87 control
/// word, tags and registers have no mirror and stay as the image holds them.
#[cfg(target_arch = "x86_64")]
unsafe fn store_fpu_area(r: &mut Regs) {
    unsafe {
        let area = (r as *mut Regs as *mut u8).add(PUB_SIZE + OFF_FXSAVE);
        core::ptr::write(area.add(FXSW_MXCSR) as *mut u32, r.fpcr as u32);
        core::ptr::write_unaligned(area.add(FXSW_SWD) as *mut u16, r.fpsr as u16);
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
        r.fpsr = core::ptr::read_unaligned(area.add(FXSW_SWD) as *const u16) as u64;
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

/// The first word of every entry from ring 3: if the FPU hardware holds
/// the task's state (it used FP since the last `enter`), save it before
/// any kernel code runs, because the kernel is built with SSE and its own
/// copies and arithmetic use the vector registers. Then lift the mirrors.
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
        // TS first, then the restore: FXRSTOR itself takes #NM while
        // CR0.TS is set, so restoring before clearing the flag re-enters
        // this handler from its own first instruction, and the loop ends
        // in a double fault, not in a live FPU. The core's lazy window
        // guarantees no other FP owner between clearing and restoring.
        cr0_clear_ts();
        asm!("fxrstor [{}]", in(reg) area, options(nostack, preserves_flags));
        (*r).flags |= FLAG_FPU_LOADED as u8;
        // No mirror lift here: `enter` wrote the mirrors into this image,
        // so they already agree, and any Rust code between the restore
        // and the return to ring 3 may use vector registers (the kernel is
        // built with SSE) and would hand the task clobbered XMM state.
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
        // Before anything else: the register copies below may be vector code.
        save_fpu(&mut *r);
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
        // The frame keeps the rip the hardware saved, INT3 included: after a
        // #BP that is one past the INT3 byte, as it is for a SIGTRAP handler
        // the program installed itself (a rewind would make the handler
        // return to the same int3 and loop for ever). A tracer subtracts one
        // for its own breakpoint bookkeeping, as gdb does on x86.
        (*r).pc = frame.rip;
        let rflags = frame.rflags;
        (*r).spsr = rflags_to_spsr(rflags);
        (*r).rflags = rflags;
        (*r).cs = (frame.cs & 7) as u16;
        (*r).ss = (frame.ss & 7) as u16;
        (*r).fs_base = rdfsbase();
        // The entry stub's swapgs parked the task's own GS base in the
        // inactive slot; take it before anything else writes there. It is
        // the task's value, not the kernel's: the stub only swapped
        // because the CS it arrived on named ring 3.
        (*r).gs_base = parked_gs_base();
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
        (*r).flags &= !((FLAG_FROM_SYSCALL | FLAG_TOUCH | FLAG_TOUCH_REFUSED) as u8);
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
        // The original x86_64 number survives in the orig slot (x[30]); the
        // adapter below rewrites x[8] to the arm64 number. NT_PRSTATUS's
        // orig_rax and SIGSYS's si_syscall both report this x86 number, and
        // the x86 return path never reads x[30], so the slot is free.
        x[30] = n(0);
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
        // Same capture as the trap entry: the entry swapgs parked the
        // task's own GS base in the inactive slot.
        (*r).gs_base = parked_gs_base();
        (*r).esr = EC_SVC64 << 26;
        if (*r).flags & FLAG_TOUCH_REFUSED as u8 == 0 {
            (*r).far = 0;
        }
        (*r).flags |= FLAG_FROM_SYSCALL as u8;
        // Every Linux SYSCALL goes through the adapter first: it rewrites the
        // frame for the arm64 dispatcher, answers the calls the kernel
        // has no arm64 twin for, and registers the post-fixups the x86
        // answer layout needs. `Call`-level translation lives below for
        // the one native the adapter defers to us.
        // Two staging pages, mapped on first use and idempotent after.
        // The frame pointer names the task: `Task` is `#[repr(C)]` with
        // `regs` first, checked by a build-time assert where it is
        // declared. A busy address space (a sibling thread is inside a
        // syscall) is not the program's problem: nothing has run yet, so
        // the call restarts by rewinding the two-byte SYSCALL with RAX
        // still holding the number, on the kind that does not dispatch.
        // Exhausted slots answer -ENOSYS, which is a real answer.
        let scratch = match (&mut *(r.cast::<crate::task::Task>())).adapter_scratch(r as u64) {
            crate::task::Scratch::Ready(at) => at,
            crate::task::Scratch::Gone => 0,
            crate::task::Scratch::Busy => {
                (*r.cast::<Regs>()).pc -= 2;
                return KIND_IRQ_EL0;
            }
        };
        let mut af = super::syscall_adapter::Frame {
            nr: x[8],
            a: [x[0], x[1], x[2], x[3], x[4], x[5]],
            scratch,
        };
        let mut mem = TaskMem::of(r);
        let pre = super::syscall_adapter::pre(&mut af, &mut mem);
        if mem.busy {
            // As for a busy slot above: nothing has run, so start again.
            (*r).pc -= SYSCALL_LEN;
            return mem.wait(&mut *r);
        }
        (*r).flags &= !(FLAG_TOUCH_REFUSED as u8);
        let post = match pre {
            super::syscall_adapter::Pre::Run { post } => {
                // What the program gets back: its own registers, whatever
                // the rewrite below does to them (see `finish_syscall`).
                (*r).note_syscall();
                let x = &mut (*r).x;
                x[8] = af.nr;
                x[0..6].copy_from_slice(&af.a);
                post
            }
            super::syscall_adapter::Pre::Done(super::syscall_adapter::ADAPTER_NATIVE) => {
                // The adapter's (d) class: the frame still holds the
                // x86_64 number, and these two are the kernel's to
                // answer inline.
                match super::linux_abi::translate(x[8], [x[0], x[1], x[2], x[3], x[4], x[5]]) {
                    super::linux_abi::Call::Special(super::linux_abi::Special::ArchPrctl(code, arg)) => {
                        match code {
                            0x1002 => {
                                // ARCH_SET_FS
                                wrfsbase(arg);
                                (*r).fs_base = rdfsbase();
                                x[8] = 0;
                            }
                            0x1003 => {
                                // ARCH_GET_FS: the thread pointer, into the
                                // program's own memory through the loaded
                                // address space.
                                let fs = rdfsbase();
                                let ok = super::syscall_adapter::UserMem::store(&mut mem, arg, &fs.to_le_bytes());
                                x[8] = if ok { 0 } else { (-14i64) as u64 };
                            }
                            _ => x[8] = (-95i64) as u64,
                        }
                    }
                    _ => {
                        x[8] = (-38i64) as u64;
                    }
                }
                (*r).esr = 0;
                save_fpu(&mut *r);
                return KIND_IRQ_EL0;
            }
            super::syscall_adapter::Pre::Done(ret) => {
                x[8] = ret as u64;
                (*r).esr = 0;
                save_fpu(&mut *r);
                return KIND_IRQ_EL0;
            }
            super::syscall_adapter::Pre::NoSys => {
                x[8] = (-38i64) as u64;
                (*r).esr = 0;
                save_fpu(&mut *r);
                return KIND_IRQ_EL0;
            }
        };
        // The fixup travels with the task, so a call that parks and
        // finishes later, on any core, still finds its own.
        (*r).set_post([0; 4]);
        if let Some(p) = post {
            let (tag, a, b, c) = match p {
                super::syscall_adapter::Post::Stat { buf } => (1, buf, 0, 0),
                super::syscall_adapter::Post::Getfl => (2, 0, 0, 0),
                super::syscall_adapter::Post::Time { tloc, scratch } => (3, tloc, scratch, 0),
                super::syscall_adapter::Post::Alarm { scratch } => (4, scratch, 0, 0),
                super::syscall_adapter::Post::Semctl { buf, cmd, scratch } => (5, buf, cmd | scratch << 32, 0),
                super::syscall_adapter::Post::Epoll { events, scratch } => (6, events, scratch, 0),
                super::syscall_adapter::Post::Getdents { buf, scratch, count } => (7, buf, scratch, count),
                super::syscall_adapter::Post::Gettimeofday { ts, tz } => (8, ts, tz, 0),
                super::syscall_adapter::Post::Dup2Same { fd } => (9, fd, 0, 0),
            };
            (*r).set_post([tag, a, b, c]);
        }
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
/// SYSCALL, and by IRETQ otherwise
/// (the IRETQ path builds its frame on the per-core stack, so the
/// switch never writes into user memory).
///
/// # Safety
/// `r` is the live frame of the task this core is about to run.
#[cfg(target_arch = "x86_64")]
pub unsafe fn enter(r: &mut Regs) -> u64 {
    // All Rust work first: the post fixup and the image move are vector
    // code, and CR0.TS must be clear while the kernel touches SSE
    // registers. TS goes set last, just before the jump to ring 3, which
    // is where the lazy contract begins; nothing between it and ring 3 may
    // touch a vector register (a #NM there would load the task's image
    // and the kernel would then clobber it).
    r.rflags = spsr_to_rflags(r.spsr, r.rflags);
    if let Some(kind) = unsafe { finish_into_user(r) } {
        // Back to the scheduler before the first instruction.
        return kind;
    }
    let sysret = (r.flags & (FLAG_FROM_SYSCALL as u8)) != 0;
    r.flags &= !(FLAG_FROM_SYSCALL as u8);
    if !canonical(r.pc) {
        // A program chooses this address: a signal handler, a thread's entry, a
        // debugger's register write. Returning to it would fault in the kernel,
        // so the program gets the fault its own jump there would have earned.
        // Cost: one compare on each return to ring 3.
        r.esr = EC_INSTRUCTION_ABORT << 26 | FSC_NOTPRESENT;
        r.far = r.pc;
        return KIND_SYNC_EL0;
    }
    unsafe {
        // Off from here to ring 3. An interrupt after TS is set and before this
        // core is claimed for `r` would find TS set and load the registers of
        // the task that ran here last, and `r` would go on with those. The entry
        // below turns them off in any case; this is the same CLI a little sooner.
        asm!("cli", options(nomem, nostack));
        r.flags &= !(FLAG_FPU_LOADED as u8);
        store_fpu_area(r);
        cr0_set_ts();
        x86_task_enter(r as *mut Regs, sysret as u8)
    }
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

/// CPUID leaf 7 sub-leaf 0, `EBX`: the structured feature word that
/// gates FSGSBASE (bit 0), SMEP (bit 7) and SMAP (bit 20), SDM vol. 2A,
/// CPUID. (Until 14 Dec this read leaf 1 `ECX`, whose bits 0 and 9 are
/// SSE3 and SSSE3: right on the J5005 only because it has all four.)
/// `rbx` is a callee-saved register LLVM keeps for itself, so it is
/// parked in a scratch register around the call, as `cpuid.rs` does.
#[cfg(target_arch = "x86_64")]
unsafe fn cpuid7_ebx() -> u32 {
    let _eax: u32;
    let rbx: u64;
    unsafe {
        asm!(
            "mov {t}, rbx",
            "cpuid",
            "xchg {t}, rbx",
            t = out(reg) rbx,
            inout("eax") 7u32 => _eax,
            inout("ecx") 0u32 => _,
            out("edx") _,
            options(nomem, nostack, preserves_flags),
        );
    }
    rbx as u32
}

/// Turn ring 3 on for this core: SYSCALL and SYSRET through the GDT's
/// STAR, IA32_FMASK per the brief, the user-mode CR4 features the CPU
/// has, and CR4.TSD clear so the TSC reads from ring 3. Call it before
/// the first user window is set up on a core.
#[cfg(target_arch = "x86_64")]
pub fn init_user() {
    let f = unsafe { cpuid7_ebx() };
    let mut want = 0u64;
    if f & 1 != 0 {
        want |= cr::CR4_FSGSBASE;
    }
    if f & (1 << 7) != 0 {
        want |= cr::CR4_SMEP;
    }
    // SMAP deliberately not enabled: see init() here — the kernel touches
    // user pages with plain loads and stores on both architectures.
    unsafe {
        msr::wrmsr(msr::IA32_EFER, msr::rdmsr(msr::IA32_EFER) | msr::EFER_SCE);
        msr::wrmsr(msr::IA32_LSTAR, x86_syscall_entry as *const () as usize as u64);
        msr::wrmsr(msr::IA32_STAR, gdt::IA32_STAR);
        msr::wrmsr(msr::IA32_FMASK, FMASK);
        cr4_or(want);
        cr::write_cr4(cr::cr4() & !CR4_TSD);
        // Both slots start on this core's per-core area. GS_BASE must,
        // because ring 0 reads the area through it and no entry has swapped
        // yet. The other must hold a canonical address until the first exit
        // `swapgs` of `x86_task_enter` parks the area there; from then on the
        // entry and exit own the pair.
        let base: u64;
        core::arch::asm!("swapgs", "rdgsbase {base}", "swapgs", base = out(reg) base, options(nomem, nostack));
        msr::wrmsr(msr::IA32_KERNEL_GS_BASE, base);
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
#[allow(clippy::doc_lazy_continuation)] // tab 2 owns this ring-3 gate prose; not reflowing it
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
    # RSP is still the user's, and GS still names the task's own base
    # (ring 3 may write it with wrgsbase). swapgs first: the task's base
    # moves into the inactive slot (from_syscall captures it there) and
    # the per-core area goes live in GS_BASE. From here to the exit
    # swapgs before the return into the scheduler, %gs names the kernel's
    # per-core area and nothing swaps again until then.
    swapgs
    clts    # CR0.TS off before any kernel SSE; the copy in task::resume moves Regs with movups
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
    # Stay in kernel view: the frame builder has taken the task's own base
    # out of the inactive slot, so nothing there is needed any more, and
    # x86_task_enter swaps back when it next returns to ring 3.
    # Back to the scheduler: restore its stack pointer and its
    # callee-saved registers. RAX holds the kind from the call.
    movq  %gs:32, %rdi
    movq  832(%rdi), %rsp
    movq  848(%rdi), %rbp
    movq  856(%rdi), %r12
    movq  864(%rdi), %r13
    movq  872(%rdi), %r14
    movq  880(%rdi), %r15
    movq  888(%rdi), %rbx
    sti
    ret


.p2align 4
.globl x86_task_enter
x86_task_enter:
    # RDI = &Regs (the frame), RSI = the sysret flag.
    cli
    # Claim this core for the frame: gs:32 is the scheduler's "who is
    # running" word, and from the store below until the trap handler can
    # ask, it is this frame. Nothing between here and ring 3 reads gs:0.
    movq  %rdi, %gs:32
    # Park the scheduler's stack pointer and callee-saved registers
    # before any of them are clobbered.
    movq  %rsp, 832(%rdi)
    movq  %rbp, 848(%rdi)
    movq  %r12, 856(%rdi)
    movq  %r13, 864(%rdi)
    movq  %r14, 872(%rdi)
    movq  %r15, 880(%rdi)
    movq  %rbx, 888(%rdi)
    # The last reads through %gs, then the one exit swap: the per-core area
    # goes to the inactive slot, where the next entry's swapgs finds it, and
    # the task's own base goes live with WRGSBASE, which needs no MSR write.
    # Interrupts are off from the cli above to ring 3, and an NMI or a
    # machine check from here on finds a base that is not this core's area,
    # which is what x86_ist_trap_common tests. The stack is the entry stack
    # for the IRETQ frame; the SYSRET path loads the user's over it.
    movq  %gs:16, %rsp
    movq  1504(%rdi), %r8
    swapgs
    wrgsbase %r8
    # The FS base is not loaded here: `Task::resume` has just set it from
    # the task's own thread pointer (`set_thread_pointer(self.tls)`), the
    # one source of truth. Loading the frame's copy here overrode it with
    # whatever the frame was cloned from, so CLONE_SETTLS never took.
    # Choose the return before RSI, which carries the choice, is
    # overwritten with the user's own value: the MOVs below leave the
    # flags alone, so the jump further down still sees this test. (Testing
    # after the loads let the user's RSI pick SYSRET for a faulted task,
    # which put RIP into its RCX.)
    testb %sil, %sil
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
    jz 1f
    # SYSRET in 64-bit mode: RIP <- RCX, RFLAGS <- R11, CS <-
    # STAR[63:48]+16, SS <- STAR[63:48]+8, and it does not touch RSP,
    # so the user stack is loaded here first. The general register
    # loads above already hold the user's RAX (x[8]) and RDX (x[2]);
    # override RCX and R11 with the return address and the flags, and
    # restore the user's RDI last.
    movq  248(%rdi), %rsp
    movq  256(%rdi), %rcx
    movq  816(%rdi), %r11
    movq  0(%rdi), %rdi
    sysretq
1:
    # IRETQ return: build the five-word frame on the per-core stack.
    # Popped by IRETQ as RIP, CS, RFLAGS, RSP, SS.
    pushq $0x23
    pushq 248(%rdi)
    pushq 816(%rdi)
    pushq $0x2B
    pushq 256(%rdi)
    movq  0(%rdi), %rdi
    iretq
"#,
    options(att_syntax)
);

// The IDT epilogue for a ring-3 trap the resumer must see (x86_trap
// returned a kind): the user's state is already in the frame
// (`user_trap`), so the trap frame on the entry stack is dropped and the
// core returns into the scheduler exactly as the SYSCALL exit does. A
// device interrupt taken in ring 3 is answered here, on the scheduler's
// stack rather than the 8 KiB entry stack, before the resumer sees the
// kind. RAX holds the kind throughout.
// Its own block, so the host tests that read the SYSCALL entry and the
// enter path as text see exactly those.
#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    r#"
.text
.p2align 4
.globl x86_user_trap_exit
x86_user_trap_exit:
    # Every ring-3 entry stub has already swapped once (the common stub by
    # its RPL test, x86_ist_trap_common by its GS compare), so the per-core
    # area is live here and stays live until the next x86_task_enter.
    movq  %gs:32, %rdi
    movq  832(%rdi), %rsp
    movq  848(%rdi), %rbp
    movq  856(%rdi), %r12
    movq  864(%rdi), %r13
    movq  872(%rdi), %r14
    movq  880(%rdi), %r15
    movq  888(%rdi), %rbx
    # The parked RSP is the scheduler's at the call into x86_task_enter
    # (8 mod 16); one push makes the call below ABI-aligned.
    pushq %rax
    call  x86_user_irq_drain
    popq  %rax
    sti
    ret
"#,
    options(att_syntax)
);

/// The calling task's memory, seen through the page tables the CPU is
/// running right now. Since every process has its own root, CR3 *is* the
/// task's address space: the walk needs no argument, and a buffer the
/// task cannot reach faults the copy instead of reading kernel memory.
///
/// A page enters the tables on the program's first touch, not at mmap, so a
/// buffer it has allocated and never written is not in them yet. Only when the
/// walk misses is the page asked for and the walk tried again: a copy that
/// finds its pages, which is nearly all of them, pays nothing for this.
#[cfg(target_arch = "x86_64")]
struct TaskMem {
    /// The running task, whose first field the frame is.
    task: *const crate::task::Task,
    /// A miss found the address space held by another core. The copy failed,
    /// but the program's pointer may be good: run it again, do not answer.
    busy: bool,
    /// The page the copy stopped at, when only the full fault path can bring it.
    slow: Option<(u64, bool)>,
    /// The page that path has just refused; `u64::MAX` for none.
    refused: u64,
}

#[cfg(target_arch = "x86_64")]
impl TaskMem {
    /// # Safety
    /// `r` is the frame of a `Task`, and that task's address space is loaded.
    unsafe fn of(r: *const Regs) -> TaskMem {
        let refused = if unsafe { (*r).flags } & FLAG_TOUCH_REFUSED as u8 != 0 { (unsafe { (*r).far }) >> 12 } else { u64::MAX };
        TaskMem { task: r.cast(), busy: false, slow: None, refused }
    }

    /// The kind to hand the scheduler when the copy could not finish: run the
    /// task again, or first bring the page it stopped at, exactly as if the
    /// program had touched that page itself. Nothing waits here.
    fn wait(&self, r: &mut Regs) -> u64 {
        let Some((va, write)) = self.slow else { return KIND_IRQ_EL0 };
        r.esr = EC_DATA_ABORT << 26 | FSC_NOTPRESENT | if write { ESR_WRITE } else { 0 };
        r.far = va;
        r.flags = r.flags & !(FLAG_TOUCH_REFUSED as u8) | FLAG_TOUCH as u8;
        KIND_SYNC_EL0
    }

    /// [`leaf_run`] for an access of one kind; a length of 0 is a fault.
    #[inline]
    fn run(&mut self, va: u64, want: usize, write: bool) -> (u64, usize) {
        match leaf_run(va, want) {
            (at, n, writable) if n != 0 && (writable || !write) => (at, n),
            _ => self.run_untouched(va, want, write),
        }
    }

    #[cold]
    fn run_untouched(&mut self, va: u64, want: usize, write: bool) -> (u64, usize) {
        if va >> 47 != 0 {
            return (0, 0);
        }
        match unsafe { (*self.task).touch(va, write) } {
            crate::task::Touch::Done => match leaf_run(va, want) {
                (at, n, writable) if n != 0 && (writable || !write) => (at, n),
                _ => (0, 0),
            },
            crate::task::Touch::Busy => {
                self.busy = true;
                (0, 0)
            }
            crate::task::Touch::Slow if va >> 12 != self.refused => {
                self.busy = true;
                self.slow = Some((va, write));
                (0, 0)
            }
            crate::task::Touch::Slow | crate::task::Touch::No => (0, 0),
        }
    }
}

/// Walk `va` in the loaded address space. Returns the frame and the
/// leaf's writable bit, or None for anything the task itself could not
/// reach: not present, not user, not canonical, reserved.
#[cfg(target_arch = "x86_64")]
fn cur_translate(va: u64) -> Option<(u64, bool)> {
    let cr3: u64;
    unsafe { asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags)) };
    let mut e = cr3 & super::paging::FRAME;
    for level in 0..3 {
        let idx = ((va >> (39 - level * 9)) & 511) as usize;
        let next = unsafe { core::ptr::read_volatile((e as *const u64).add(idx)) };
        if next & super::paging::PRESENT == 0 || next & super::paging::USER == 0 {
            return None;
        }
        if next & super::paging::LARGE != 0 {
            // A 1 GiB (level 1) or 2 MiB (level 2) leaf; the caller's
            // span may not cross it, which the copy loop below respects.
            let low = if level == 1 { (1 << 30) - 1 } else { (1 << 21) - 1 };
            return Some((next & !low, next & super::paging::WRITABLE != 0));
        }
        e = next & super::paging::FRAME;
    }
    let leaf = unsafe { core::ptr::read_volatile((e as *const u64).add(((va >> 12) & 511) as usize)) };
    if leaf & super::paging::PRESENT == 0 || leaf & super::paging::USER == 0 {
        return None;
    }
    Some((leaf & super::paging::FRAME, leaf & super::paging::WRITABLE != 0))
}

/// Whether the running program may itself reach the page at `va`, for writing
/// when `write`. Canonical lower-half addresses only: the walk looks at the index
/// bits and would otherwise answer for a different address.
#[cfg(target_arch = "x86_64")]
pub fn may_access(va: u64, write: bool) -> bool {
    va >> 47 == 0 && cur_translate(va).is_some_and(|(_, writable)| writable || !write)
}

/// Largest run from `va` that stays inside one mapped leaf, capped at
/// the caller's remaining length.
#[cfg(target_arch = "x86_64")]
fn leaf_run(va: u64, want: usize) -> (u64, usize, bool) {
    let Some((frame, writable)) = cur_translate(va) else { return (0, 0, false) };
    let page = super::paging::PAGE - (va & (super::paging::PAGE - 1));
    (frame + (va & (super::paging::PAGE - 1)), (want as u64).min(page) as usize, writable)
}

#[cfg(target_arch = "x86_64")]
impl super::syscall_adapter::UserMem for TaskMem {
    fn load(&mut self, addr: u64, out: &mut [u8]) -> bool {
        let mut at = 0usize;
        while at < out.len() {
            let (phys, n) = self.run(addr + at as u64, out.len() - at, false);
            if n == 0 {
                return false;
            }
            for k in 0..n {
                out[at + k] = unsafe { core::ptr::read_volatile((phys + k as u64) as *const u8) };
            }
            at += n;
        }
        true
    }

    fn store(&mut self, addr: u64, in_: &[u8]) -> bool {
        let mut at = 0usize;
        while at < in_.len() {
            let (phys, n) = self.run(addr + at as u64, in_.len() - at, true);
            if n == 0 {
                return false;
            }
            for k in 0..n {
                unsafe { core::ptr::write_volatile((phys + k as u64) as *mut u8, in_[at + k]) };
            }
            at += n;
        }
        true
    }

    fn copy(&mut self, dst: u64, src: u64, n: u64) -> bool {
        // Two walks per chunk keep the copy honest when source and
        // destination overlap or share a page: read first, then write.
        let mut at = 0u64;
        while at < n {
            let (sp, sn) = self.run(src + at, (n - at) as usize, false);
            let (dp, dn) = self.run(dst + at, (n - at) as usize, true);
            let c = sn.min(dn);
            if c == 0 {
                return false;
            }
            for k in 0..c {
                let v = unsafe { core::ptr::read_volatile((sp + k as u64) as *const u8) };
                unsafe { core::ptr::write_volatile((dp + k as u64) as *mut u8, v) };
            }
            at += c as u64;
        }
        true
    }
}

/// The last step of every SYSCALL whose registers the adapter rewrote,
/// run once on the way back to user mode: by [`enter`], and by the signal
/// delivery before it saves the interrupted state, so a handler's frame
/// holds what the program had. The six argument registers come back as
/// the program left them. A call rewound to run its SYSCALL again from
/// user mode (the retry path parks it at the instruction) also gets its
/// own RAX back, the x86_64 number, and has no answer yet; any other has
/// finished, and the fixup it registered is returned for the caller to
/// run on the answer in `x[8]` with a view of the task's memory.
pub fn finish_syscall(r: &mut Regs) -> Option<super::syscall_adapter::Post> {
    if r.flags & FLAG_SYS_SAVED as u8 == 0 {
        return None;
    }
    r.flags &= !(FLAG_SYS_SAVED as u8);
    let post = core::mem::replace(&mut r.post, [0; 4]);
    r.x[0..6].copy_from_slice(&r.sys_args);
    if r.pc == r.sys_ret.wrapping_sub(SYSCALL_LEN) {
        r.x[8] = r.sys_nr;
        return None;
    }
    type P = super::syscall_adapter::Post;
    let [tag, a, b, c] = post;
    match tag {
        1 => Some(P::Stat { buf: a }),
        2 => Some(P::Getfl),
        3 => Some(P::Time { tloc: a, scratch: b }),
        4 => Some(P::Alarm { scratch: a }),
        5 => Some(P::Semctl { buf: a, cmd: b & 0xffff_ffff, scratch: b >> 32 }),
        6 => Some(P::Epoll { events: a, scratch: b }),
        7 => Some(P::Getdents { buf: a, scratch: b, count: c }),
        8 => Some(P::Gettimeofday { ts: a, tz: b }),
        9 => Some(P::Dup2Same { fd: a }),
        _ => None,
    }
}

/// A SYSCALL the dispatcher trapped without running (the seccomp trap):
/// the delivery's frame must hold the program's own registers - the
/// number it wrote in RAX, its six argument registers - and no fixup
/// runs, because no answer came back to fix up. The pc stays past the
/// 2-byte SYSCALL, as the arm64 trap shows it, so the call is abandoned
/// rather than restarted.
pub fn trap_unexecuted(r: &mut Regs) {
    if r.flags & FLAG_SYS_SAVED as u8 == 0 {
        return;
    }
    r.flags &= !(FLAG_SYS_SAVED as u8);
    r.post = [0; 4];
    r.x[0..6].copy_from_slice(&r.sys_args);
    r.x[8] = r.sys_nr;
}

/// [`finish_syscall`] with the fixup run through the loaded address space,
/// which on the way into ring 3 is the task's own. The kind to report when the
/// fixup has still to run: another core holds the address space, or a page of
/// the program's has to come first.
#[cfg(target_arch = "x86_64")]
unsafe fn finish_into_user(r: &mut Regs) -> Option<u64> {
    if r.flags & FLAG_SYS_SAVED as u8 == 0 {
        return None;
    }
    let (words, args) = (r.post, [r.x[0], r.x[1], r.x[2], r.x[3], r.x[4], r.x[5]]);
    if let Some(post) = finish_syscall(r) {
        let mut mem = unsafe { TaskMem::of(r) };
        let answer = super::syscall_adapter::post(post, r.x[8] as i64, &mut mem) as u64;
        if mem.busy {
            // Put back what `finish_syscall` took, for the next time round. A
            // fixup reads its staging pages and writes the program's buffer,
            // so running one twice gives the same answer.
            r.post = words;
            r.x[0..6].copy_from_slice(&args);
            r.flags |= FLAG_SYS_SAVED as u8;
            return Some(mem.wait(r));
        }
        r.flags &= !(FLAG_TOUCH_REFUSED as u8);
        r.x[8] = answer;
    }
    None
}

/// Settle a fault the adapter raised for a page of the program's
/// ([`TaskMem::wait`]). True when the fault was one of those: the task runs
/// again either way, and a page that did not come becomes the call's EFAULT,
/// never the program's death.
pub fn settle_touch(r: &mut Regs, fixed: bool) -> bool {
    if r.flags & FLAG_TOUCH as u8 == 0 {
        return false;
    }
    r.flags &= !(FLAG_TOUCH as u8);
    if !fixed {
        r.flags |= FLAG_TOUCH_REFUSED as u8;
    }
    true
}

/// The assembly's call target for the Rust half of SYSCALL.
///
/// # Safety
/// `frame` points at the kernel entry frame the SYSCALL stub built on
/// this core's stack while the call is in flight; no other core owns it.
/// First-two-syscall round trip, entry to entry: the tick difference
/// between one task's first SYSCALL and its second, which is the return
/// path, the task's few instructions of user code, and the entry path.
/// Zero until the second call of the first task has landed.
pub fn syscall_round_trip_us() -> u64 {
    SYSCALL_RT_US.load(Ordering::Relaxed)
}

static SYSCALL_RT_US: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static SYSCALL_T0: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static SYSCALL_N: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

#[cfg(target_arch = "x86_64")]
#[unsafe(no_mangle)]
#[allow(clippy::missing_safety_doc)] // tab 2 owns the SYSCALL_RT instrumentation and its safety contract
pub unsafe extern "C" fn x86_syscall_frame(frame: *const u64) -> u64 {
    // The task's live FP state first: everything after this may use the
    // vector registers, and a SYSCALL must preserve every XMM register.
    unsafe { save_fpu(&mut *per_core_task()) };
    let n = SYSCALL_N.fetch_add(1, Ordering::Relaxed);
    let t = super::timer::now();
    if n == 0 {
        SYSCALL_T0.store(t, Ordering::Relaxed);
    } else if n == 1 {
        let us = super::timer::ticks_to_us(t.wrapping_sub(SYSCALL_T0.load(Ordering::Relaxed)));
        SYSCALL_RT_US.store(us, Ordering::Relaxed);
    }
    unsafe { from_syscall(frame) }
}

#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    fn x86_syscall_entry();
    fn x86_task_enter(frame: *mut Regs, sysret: u8) -> u64;
}
