//! x86_64 Linux signal frames (`rt_sigframe`), pure module.
//!
//! The layout follows the musl headers shipped with zig (MIT) for
//! x86_64-linux-musl, verified by a tiny C program printing `offsetof`
//! values (preprocessed with `zig cc -target x86_64-linux-musl`, compiled
//! and run natively). Every offset below is asserted in tools/x86sig-host.
//!
//! Frame, high to low, built downward from the stack top:
//!
//! ```text
//!   fpstate   512 B, 64-byte aligned (FXSAVE image, mcontext.fpregs points here)
//!   padding   8 B    (places pretcode at 8 mod 16, as the ABI requires)
//!   siginfo   128 B
//!   ucontext  936 B  (uc_flags, uc_link, uc_stack, uc_mcontext, uc_sigmask, fpregs_mem)
//!   pretcode  8 B    the sa_restorer address
//!   <- RSP points at pretcode (the handler's return address), so at the
//!      handler's first instruction RSP % 16 == 8 and (RSP + 8) % 16 == 0,
//!      exactly as after a `call`.
//! ```
//!
//! The 128-byte red zone below the stack top is never touched: x86_64 user
//! code may use it.
//!
//! SA_RESTORER is mandatory on x86_64: there is no way to return from a
//! handler without it, so a delivery whose action has no sa_restorer is an
//! error the caller turns into SIGSEGV. This module never guesses one.

/// siginfo_t size, musl x86_64.
pub const SIGINFO_SIZE: usize = 128;
/// sizeof(ucontext_t), musl x86_64.
pub const UCONTEXT_SIZE: usize = 936;
/// sizeof(_fpstate), the FXSAVE image.
pub const FPSTATE_SIZE: usize = 512;
/// greg_t count in mcontext.gregs.
pub const NGREG: usize = 23;
/// sizeof(sigset_t); only the low u64 is used as the signal mask.
pub const SIGSET_SIZE: usize = 128;

// ucontext_t, musl x86_64.
pub const UC_FLAGS: usize = 0;
pub const UC_LINK: usize = 8;
pub const UC_STACK: usize = 16;
pub const UC_STACK_SP: usize = 0;
pub const UC_STACK_FLAGS: usize = 8;
pub const UC_STACK_SIZE: usize = 16;
pub const UC_MCONTEXT: usize = 40;
pub const UC_SIGMASK: usize = 296;

// mcontext_t within uc_mcontext.
pub const MC_GREGS: usize = 0;
pub const MC_FPREGS: usize = 184;
/// mcontext.__reserved1[0]; Bramble stores fs_base here (nothing else
/// interprets the frame, so this is safe and lossless).
pub const MC_RESERVED1: usize = 192;

// _fpstate, musl x86_64.
pub const FP_MXCSR: usize = 24;

// mcontext.gregs indices, musl x86_64.
pub const REG_R8: usize = 0;
pub const REG_R9: usize = 1;
pub const REG_R10: usize = 2;
pub const REG_R11: usize = 3;
pub const REG_R12: usize = 4;
pub const REG_R13: usize = 5;
pub const REG_R14: usize = 6;
pub const REG_R15: usize = 7;
pub const REG_RDI: usize = 8;
pub const REG_RSI: usize = 9;
pub const REG_RBP: usize = 10;
pub const REG_RBX: usize = 11;
pub const REG_RDX: usize = 12;
pub const REG_RAX: usize = 13;
pub const REG_RCX: usize = 14;
pub const REG_RSP: usize = 15;
pub const REG_RIP: usize = 16;
pub const REG_EFL: usize = 17;
pub const REG_CSGSFS: usize = 18;
pub const REG_ERR: usize = 19;
pub const REG_TRAPNO: usize = 20;
pub const REG_OLDMASK: usize = 21;
pub const REG_CR2: usize = 22;

/// Alignment padding between the siginfo area and the fpstate area.
pub const FP_PADDING: usize = 8;
/// Frame layout relative to the pretcode position (the delivery RSP).
pub const OFF_UCONTEXT: usize = 8;
pub const OFF_SIGINFO: usize = OFF_UCONTEXT + UCONTEXT_SIZE;
pub const OFF_FPSTATE: usize = OFF_SIGINFO + SIGINFO_SIZE + FP_PADDING;
/// Total frame size: pretcode + ucontext + siginfo + padding + fpstate.
pub const FRAME_SIZE: usize = OFF_FPSTATE + FPSTATE_SIZE;

/// Red zone skipped below the stack top.
pub const RED_ZONE: usize = 128;
/// The FP area is aligned to 64 (FXSAVE needs 16; 64 is free here).
pub const FP_ALIGN: usize = 64;

/// User code and data selectors, from src/arch/x86_64/gdt.rs: SYSRET forms
/// CS = 0x2B and SS = 0x23 from the 0x18 descriptor.
pub const USER_CS: u16 = 0x2B;
pub const USER_SS: u16 = 0x23;

/// User-modifiable RFLAGS bits: CF PF AF ZF SF TF DF OF AC ID.
pub const RFLAGS_KEEP: u64 = 0x0024_0DD5;
/// Forced on: interrupt flag and the reserved bit 1.
pub const RFLAGS_FORCE: u64 = 0x0202;

/// Register state going into the frame. Independent of exception.rs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct X86Regs {
    pub rax: u64,
    pub rbx: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rbp: u64,
    pub rsp: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    pub rip: u64,
    pub rflags: u64,
    pub cs: u16,
    pub ss: u16,
    /// FS.base, MSRs read by the delivery path; stored in mcontext
    /// __reserved1 because gregs has no slot for it.
    pub fs_base: u64,
    pub err: u64,
    pub trapno: u64,
    pub cr2: u64,
}

/// The alternate signal stack, as sigaltstack() reports it.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct AltStack {
    pub sp: u64,
    pub flags: u32,
    pub size: u64,
}

/// Everything the delivery path supplies for one frame.
pub struct Frame<'a> {
    pub regs: &'a X86Regs,
    /// The 512-byte FXSAVE image; FP/MXCSR state at delivery.
    pub fx: &'a [u8; FPSTATE_SIZE],
    /// Signal mask to install (uc_sigmask, low 64 bits).
    pub mask: u64,
    /// The siginfo_t blob copied verbatim.
    pub info: &'a [u8; SIGINFO_SIZE],
    /// Current sigaltstack, recorded in uc_stack.
    pub altstack: AltStack,
    /// The sa_restorer address; mandatory, see the module docs.
    pub restorer: u64,
}

/// Where the frame lands. `rsp` is the pretcode position (the RSP written
/// into the interrupt frame): the handler starts with RSP == rsp, which is
/// 8 mod 16, as after a call.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub rsp: u64,
    pub ucontext: u64,
    pub siginfo: u64,
    pub fpstate: u64,
    /// FRAME_SIZE bytes are used, all below rsp + FRAME_SIZE.
    pub size: usize,
}

/// Failure from sigreturn: the frame is hostile or malformed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Bad;
/// Place the frame. `base` is the user RSP, or the top of the alternate
/// stack when `on_altstack` is set. Skips the 128-byte red zone below the
/// base, aligns the FP area down to 64, then 8 bytes of padding, siginfo,
/// ucontext and pretcode below it. Alignment holds for every base mod 16
/// and mod 64: the FP end is 64-aligned, the sizes above sum to 0 mod 16,
/// so ucontext is 16-aligned and the pretcode position is always 8 mod 16.
pub fn layout(base: u64, on_altstack: bool, altstack: AltStack) -> Placement {
    // SA_ONSTACK only names the alternate stack when the thread has one:
    // a thread that never called sigaltstack (the leader of a process
    // whose worker threads did, or any program that sets the flag and does
    // not arm one) takes the frame on its own stack, as Linux does. The
    // caller's base is that stack's top; the recorded altstack is
    // {sp 0, size 0} then and would place the frame at address zero.
    let top = if on_altstack && altstack.size != 0 {
        altstack.sp.wrapping_add(altstack.size)
    } else {
        base
    };
    // Never write into the red zone below the stack top.
    let top = top.saturating_sub(RED_ZONE as u64);
    let fp_end = top & !(FP_ALIGN as u64 - 1);
    let fpstate = fp_end - FPSTATE_SIZE as u64;
    let siginfo = fpstate - FP_PADDING as u64 - SIGINFO_SIZE as u64;
    let ucontext = siginfo - UCONTEXT_SIZE as u64;
    // The FP end is 64-aligned and the sizes above the ucontext sum to
    // 0 mod 16, so ucontext lands on 0 mod 16 and the pretcode position
    // 8 mod 16 -- RSP % 16 == 8 at the handler's first instruction, as
    // after a call. An aligned SSE spill (movaps) below RSP therefore
    // works.
    let rsp = ucontext - 8;
    debug_assert_eq!(rsp & 15, 8);
    Placement {
        rsp,
        ucontext,
        siginfo,
        fpstate,
        size: FRAME_SIZE,
    }
}

/// Write the frame into `out`, whose first byte is the pretcode position
/// (`out.len()` must be at least FRAME_SIZE). Panics on a short buffer.
pub fn write(frame: &Frame<'_>, p: &Placement, out: &mut [u8]) {
    assert!(out.len() >= FRAME_SIZE, "signal frame buffer too small");
    fn w(out: &mut [u8], off: usize, v: u64) {
        out[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }

    w(out, OFF_UCONTEXT + UC_FLAGS, 0);
    w(out, OFF_UCONTEXT + UC_LINK, 0);
    // uc_stack: the sigaltstack as it was at delivery.
    w(out, OFF_UCONTEXT + UC_STACK + UC_STACK_SP, frame.altstack.sp);
    out[OFF_UCONTEXT + UC_STACK + UC_STACK_FLAGS..][..4]
        .copy_from_slice(&frame.altstack.flags.to_le_bytes());
    out[OFF_UCONTEXT + UC_STACK + UC_STACK_FLAGS + 4..][..4].copy_from_slice(&[0; 4]);
    w(out, OFF_UCONTEXT + UC_STACK + UC_STACK_SIZE, frame.altstack.size);

    // uc_mcontext.gregs, indexed as musl numbers them.
    let r = frame.regs;
    let g = |i: usize| OFF_UCONTEXT + UC_MCONTEXT + MC_GREGS + i * 8;
    w(out, g(REG_R8), r.r8);
    w(out, g(REG_R9), r.r9);
    w(out, g(REG_R10), r.r10);
    w(out, g(REG_R11), r.r11);
    w(out, g(REG_R12), r.r12);
    w(out, g(REG_R13), r.r13);
    w(out, g(REG_R14), r.r14);
    w(out, g(REG_R15), r.r15);
    w(out, g(REG_RDI), r.rdi);
    w(out, g(REG_RSI), r.rsi);
    w(out, g(REG_RBP), r.rbp);
    w(out, g(REG_RBX), r.rbx);
    w(out, g(REG_RDX), r.rdx);
    w(out, g(REG_RAX), r.rax);
    w(out, g(REG_RCX), r.rcx);
    w(out, g(REG_RSP), r.rsp);
    w(out, g(REG_RIP), r.rip);
    w(out, g(REG_EFL), r.rflags);
    // CS | GS << 16 | FS << 32, as glibc packs REG_CSGSFS. The values are
    // always the user selectors; sigreturn never trusts them.
    w(out, g(REG_CSGSFS), USER_CS as u64);
    w(out, g(REG_ERR), r.err);
    w(out, g(REG_TRAPNO), r.trapno);
    w(out, g(REG_OLDMASK), frame.mask);
    w(out, g(REG_CR2), r.cr2);
    // fs_base has no greg slot; the reserved area is ours alone.
    w(out, OFF_UCONTEXT + UC_MCONTEXT + MC_RESERVED1, r.fs_base);
    w(out, OFF_UCONTEXT + UC_MCONTEXT + MC_FPREGS, p.fpstate);

    // uc_sigmask: the low 64 bits carry the mask, the rest is zero.
    w(out, OFF_UCONTEXT + UC_SIGMASK, frame.mask);
    for i in (1..SIGSET_SIZE / 8).rev() {
        w(out, OFF_UCONTEXT + UC_SIGMASK + i * 8, 0);
    }

    out[OFF_SIGINFO..OFF_SIGINFO + SIGINFO_SIZE].copy_from_slice(frame.info);
    out[OFF_FPSTATE..OFF_FPSTATE + FPSTATE_SIZE].copy_from_slice(frame.fx);
    // pretcode last: the restorer the action supplied. A delivery without
    // one must have become SIGSEGV before it got here.
    out[0..8].copy_from_slice(&frame.restorer.to_le_bytes());
    let _ = p;
}

/// Register state for handler entry. RIP is the handler, the SysV argument
/// registers carry (signo, &siginfo, &ucontext), RAX is 0, RSP is the
/// pretcode position -- 8 mod 16, as after a call, so (RSP + 8) % 16 == 0
/// at the handler's first instruction -- and RFLAGS has TF, DF and AC
/// cleared with IF on.
pub fn handler_regs(p: &Placement, handler: u64, signo: i32, siginfo: u64, ucontext: u64) -> X86Regs {
    X86Regs {
        rax: 0,
        rbx: 0,
        rcx: 0,
        rdx: ucontext,
        rsi: siginfo,
        rdi: signo as u64,
        rbp: 0,
        rsp: p.rsp,
        r8: 0,
        r9: 0,
        r10: 0,
        r11: 0,
        r12: 0,
        r13: 0,
        r14: 0,
        r15: 0,
        rip: handler,
        rflags: RFLAGS_FORCE,
        cs: USER_CS,
        ss: USER_SS,
        fs_base: 0,
        err: 0,
        trapno: 0,
        cr2: 0,
    }
}

fn canonical(rip: u64) -> bool {
    // Bits 63..47 must all be equal.
    let hi = rip >> 47;
    hi == 0 || hi == 0x1_FFFF
}

/// Parse the frame at the user RSP after the handler's ret: `bytes` starts
/// at the ucontext (pretcode has just been popped). Sanitises everything
/// that could turn into a kernel fault:
///
/// - CS and SS are forced to the user selectors, never read from the frame;
/// - RIP must be canonical;
/// - RFLAGS keeps only CF PF AF ZF SF TF DF OF AC ID, forces IF and
///   reserved bit 1, clears IOPL, VM, RF and NT;
/// - MXCSR must have no bits above the FXSAVE-defined ones set, or the
///   kernel would #GP on FXRSTOR: `mxcsr & 0xFFFF_0000 != 0` is Bad.
///   (Goldmont Plus implements DAZ, so MXCSR_MASK is 0xFFFF; the frame's
///   own mxcsr_mask field is ignored.)
pub fn sigreturn(bytes: &[u8]) -> Result<(X86Regs, [u8; FPSTATE_SIZE], u64), Bad> {
    if bytes.len() < UCONTEXT_SIZE + SIGINFO_SIZE + FP_PADDING + FPSTATE_SIZE {
        return Err(Bad);
    }
    let rd = |off: usize| {
        let mut b = [0u8; 8];
        b.copy_from_slice(&bytes[off..off + 8]);
        u64::from_le_bytes(b)
    };
    let g = |i: usize| rd(UC_MCONTEXT + MC_GREGS + i * 8);

    let rip = g(REG_RIP);
    if !canonical(rip) {
        return Err(Bad);
    }
    let mut fx = [0u8; FPSTATE_SIZE];
    fx.copy_from_slice(&bytes[OFF_FPSTATE - OFF_UCONTEXT..][..FPSTATE_SIZE]);
    let mut mxcsr = [0u8; 4];
    mxcsr.copy_from_slice(&fx[FP_MXCSR..FP_MXCSR + 4]);
    if u32::from_le_bytes(mxcsr) & 0xFFFF_0000 != 0 {
        return Err(Bad);
    }

    let rflags = (g(REG_EFL) & RFLAGS_KEEP) | RFLAGS_FORCE;
    let regs = X86Regs {
        rax: g(REG_RAX),
        rbx: g(REG_RBX),
        rcx: g(REG_RCX),
        rdx: g(REG_RDX),
        rsi: g(REG_RSI),
        rdi: g(REG_RDI),
        rbp: g(REG_RBP),
        rsp: g(REG_RSP),
        r8: g(REG_R8),
        r9: g(REG_R9),
        r10: g(REG_R10),
        r11: g(REG_R11),
        r12: g(REG_R12),
        r13: g(REG_R13),
        r14: g(REG_R14),
        r15: g(REG_R15),
        rip,
        rflags,
        cs: USER_CS,
        ss: USER_SS,
        fs_base: rd(UC_MCONTEXT + MC_RESERVED1),
        err: g(REG_ERR),
        trapno: g(REG_TRAPNO),
        cr2: g(REG_CR2),
    };
    Ok((regs, fx, rd(UC_SIGMASK)))
}

// --------------------------------------------------------------------
// The wyse board's delivery path (kernel build only; the host test
// build compiles the pure half above).
//
// The shared delivery in src/shell/group.rs pushes an arm64-shaped
// frame, which an x86_64 handler cannot return from: its `ret` would
// pop the first word of siginfo as the return address, and the
// rt_sigreturn it raises would be misread as a frame base. This module
// is the x86_64 replacement: it builds the frame the x86_64 musl
// expects (precode at RSP, ucontext 8 bytes on, the rest as above) and
// reads the same layout back in rt_sigreturn. The shared code only
// passes it bytes and the task; the arm64 path is untouched.
// --------------------------------------------------------------------
#[cfg(feature = "wyse")]
pub mod wyse {
    use super::*;
    use crate::task::Task;
    use super::super::user;

    const SA_RESTORER: u32 = 0x0400_0000;
    const SA_ONSTACK: u32 = 0x0800_0000;
    /// linux/signal.h and linux/seccomp.h. The seccomp trap is the only
    /// delivery that interrupts a SYSCALL before the dispatcher ran it.
    const SIGSYS: u32 = 31;
    const SYS_SECCOMP: u32 = 1;
    /// The same numbers as in `shell::group`. 1 is SA_NOCLDSTOP: while this said 1,
    /// a SIGCHLD handler with that flag, PostgreSQL's for one, ran only once.
    const SA_RESETHAND: u32 = 0x8000_0000;
    /// The RFLAGS a fresh handler starts with: the reserved bit one,
    /// IF on, nothing else (TF, DF and AC off, as the ucontext doc says).
    const HANDLER_RFLAGS: u64 = 0x0202;
    /// XMM0 in the _fpstate image (compiled against the musl header).
    const XMM0: usize = 160;

    /// The task's memory through its own tables, for a fixup run while
    /// another address space may be loaded (signal delivery runs in the
    /// scheduler, not on the way into the task).
    struct ViaTask<'a>(&'a mut Task);

    impl super::super::syscall_adapter::UserMem for ViaTask<'_> {
        fn load(&mut self, addr: u64, out: &mut [u8]) -> bool {
            match self.0.read(addr, out.len() as u64) {
                Some(b) if b.len() == out.len() => {
                    out.copy_from_slice(&b);
                    true
                }
                _ => false,
            }
        }
        fn store(&mut self, addr: u64, in_: &[u8]) -> bool {
            self.0.write(addr, in_)
        }
        fn copy(&mut self, dst: u64, src: u64, n: u64) -> bool {
            match self.0.read(src, n) {
                Some(b) if b.len() as u64 == n => self.0.write(dst, &b),
                _ => false,
            }
        }
    }

    #[inline]
    fn u32_at(b: &[u8], o: usize) -> u32 {
        u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
    }
    #[inline]
    fn u64_at(b: &[u8], o: usize) -> u64 {
        u64::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3], b[o + 4], b[o + 5], b[o + 6], b[o + 7]])
    }

    /// Build and write the x86_64 delivery frame for `sig`. `top` and
    /// `stack` are what the caller's alt-stack bookkeeping produced for
    /// the handler flags; `saved` is the mask the interrupted task had
    /// before the delivery (it lands in uc_sigmask and comes back out of
    /// rt_sigreturn). Returns the SA_RESETHAND reset flag for the
    /// caller, or None when the frame could not be written (the caller
    /// then kills the task as it does for any failed arm64 push).
    pub fn push_frame(
        task: &mut Task,
        top: u64,
        stack: &[u8; 24],
        sig: u32,
        info: &[u8; 128],
        act: &[u8; 32],
        saved: [u8; 8],
    ) -> Option<bool> {
        let flags = u32_at(act, 8);
        let handler = u64_at(act, 0);
        let restorer = u64_at(act, 16);
        // A frame without a restorer cannot be returned from on
        // x86_64; the kernel's own push faults in that case too.
        if flags & SA_RESTORER == 0 {
            return None;
        }
        // A SYSCALL that is ending (or rewound for a restart) hands the
        // program its registers back before they are saved: the handler's
        // frame, and so its rt_sigreturn, must hold the program's view,
        // not the arm64 argument order the dispatcher worked in. The
        // seccomp trap is the one delivery for a call the dispatcher
        // never ran: its frame holds the number the program wrote, and
        // no fixup runs, because no answer came back.
        if sig == SIGSYS && u32_at(info, 8) == SYS_SECCOMP {
            user::trap_unexecuted(task.regs());
        } else if let Some(post) = user::finish_syscall(task.regs()) {
            let ret = task.regs().x[8] as i64;
            let v = super::super::syscall_adapter::post(post, ret, &mut ViaTask(task));
            task.regs().x[8] = v as u64;
        }
        let altstack = AltStack {
            sp: u64_at(stack, 0),
            flags: u32_at(stack, 8),
            size: u64_at(stack, 16),
        };
        // The 512-byte FP image the frame carries: the task's copy is the
        // hardware FXSAVE kept current at every switch, and the MXCSR word
        // in it is the task's own mirror (`fpcr`, lifted from the hardware
        // at every entry and stored back at every return). The entry path
        // has already saved the FPU and cleared the loaded flag, so the
        // flag says nothing about the MXCSR here: patching the reset word
        // into the frame would wipe the program's rounding mode and masks
        // on every signal it took.
        let r0 = task.regs();
        let mut fx = *r0.x86_fxsave();
        fx[FP_MXCSR..FP_MXCSR + 4].copy_from_slice(&(r0.fpcr as u32).to_le_bytes());
        let regs = X86Regs {
            rax: r0.x[8],
            rcx: r0.x[9],
            r11: r0.x[10],
            rbx: r0.x[11],
            rbp: r0.x[12],
            r12: r0.x[13],
            r13: r0.x[14],
            r14: r0.x[15],
            r15: r0.x[16],
            rdi: r0.x[0],
            rsi: r0.x[1],
            rdx: r0.x[2],
            r10: r0.x[3],
            r8: r0.x[4],
            r9: r0.x[5],
            rsp: r0.sp,
            rip: r0.pc,
            rflags: r0.x86_rflags(),
            cs: r0.x86_cs(),
            ss: r0.x86_ss(),
            fs_base: r0.x86_fs_base(),
            err: 0,
            trapno: 0,
            cr2: r0.far,
        };
        let frame = Frame {
            regs: &regs,
            fx: &fx,
            mask: u64::from_le_bytes(saved),
            info,
            altstack,
            restorer,
        };
        let p = layout(top, flags & SA_ONSTACK != 0, altstack);
        if p.rsp < 0x1000 {
            return None;
        }
        let mut bytes = [0u8; FRAME_SIZE];
        write(
            &frame,
            &Placement {
                rsp: p.rsp,
                ucontext: p.ucontext,
                siginfo: p.siginfo,
                fpstate: p.fpstate,
                size: FRAME_SIZE,
            },
            &mut bytes,
        );
        if !task.write(p.rsp, &bytes) {
            return None;
        }
        // The interrupted task now resumes at the handler: the three
        // arguments in RDI, RSI and RDX, RSP on the precode, and the
        // flag word a fresh handler starts with.
        let r = task.regs();
        r.x[0] = u64::from(sig);
        r.x[1] = p.siginfo;
        r.x[2] = p.ucontext;
        for i in 3..8 {
            r.x[i] = 0;
        }
        r.x[8] = 0;
        r.sp = p.rsp;
        r.pc = handler;
        r.x86_set_rflags(HANDLER_RFLAGS);
        r.spsr = user::rflags_to_spsr(HANDLER_RFLAGS);
        Some(flags & SA_RESETHAND != 0)
    }

    /// The rt_sigreturn half: read the frame the restorer left RSP on,
    /// restore the interrupted state, and hand back the alt-stack bytes
    /// and the address to arm the caller's alt-stack bookkeeping with.
    pub fn pop_frame(task: &mut Task, sigmask: &mut [u8; 8]) -> Option<([u8; 24], u64)> {
        let uctx = task.regs().sp;
        let bytes = task.read(uctx, (FRAME_SIZE - OFF_UCONTEXT) as u64)?;
        let (regs, fx, mask) = sigreturn(&bytes).ok()?;
        // The alt-stack record the interrupted stack had: the same 24
        // bytes the push parked at uc_stack, sp first.
        let mut stack = [0u8; 24];
        stack.copy_from_slice(&bytes[UC_STACK..UC_STACK + 24]);
        let r = task.regs();
        r.x[0] = regs.rdi;
        r.x[1] = regs.rsi;
        r.x[2] = regs.rdx;
        r.x[3] = regs.r10;
        r.x[4] = regs.r8;
        r.x[5] = regs.r9;
        r.x[8] = regs.rax;
        r.x[9] = regs.rcx;
        r.x[10] = regs.r11;
        r.x[11] = regs.rbx;
        r.x[12] = regs.rbp;
        r.x[13] = regs.r12;
        r.x[14] = regs.r13;
        r.x[15] = regs.r14;
        r.x[16] = regs.r15;
        r.sp = regs.rsp;
        r.pc = regs.rip;
        r.spsr = user::rflags_to_spsr(regs.rflags);
        r.x86_set_rflags(regs.rflags);
        // The FP mirrors the next enter lifts, and the flag that says
        // the hardware does not yet hold this image: the first
        // floating-point instruction after the return faults into the
        // lazy loader, which restores the image this frame carried.
        r.fpcr = u64::from(u32_at(&fx, FP_MXCSR));
        // The x87 status word sits at byte 2 of the image; the module
        // write path parks a copy at 4, which is where the ftw/fop pair
        // lives, so the mirror comes from the real slot.
        r.fpsr = u64::from(u16::from_le_bytes([fx[2], fx[3]]));
        // The 128-bit lanes: low and high 64-bit halves, each little
        // endian.
        for i in 0..16 {
            let o = XMM0 + i * 16;
            let lo = u64_at(&fx, o);
            let hi = u64_at(&fx, o + 8);
            r.q[i] = ((hi as u128) << 64) | lo as u128;
        }
        r.x86_set_fxsave(&fx);
        r.x86_clear_fpu_loaded();
        r.x86_after_sigreturn();
        // The old mask the frame carries comes back with the
        // kernel-owned bits (SIGKILL, SIGSTOP) cleared, as the arm64
        // pop does.
        *sigmask = (mask & !(1u64 << 8) & !(1u64 << 18)).to_le_bytes();
        Some((stack, uctx - 8))
    }
}
