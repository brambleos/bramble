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
    let top = if on_altstack {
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
