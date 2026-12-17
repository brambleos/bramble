//! Layout, round-trip and hostile-frame tests for the x86_64 signal module.

use super::signal::*;

fn regs() -> X86Regs {
    X86Regs {
        rax: 0x1111_1111_1111_1111,
        rbx: 0x2222_2222_2222_2222,
        rcx: 0x3333_3333_3333_3333,
        rdx: 0x4444_4444_4444_4444,
        rsi: 0x5555_5555_5555_5555,
        rdi: 0x6666_6666_6666_6666,
        rbp: 0x7777_7777_7777_7777,
        rsp: 0x7fff_ffff_e000,
        r8: 8,
        r9: 9,
        r10: 10,
        r11: 11,
        r12: 12,
        r13: 13,
        r14: 14,
        r15: 15,
        rip: 0x4000_0000,
        rflags: 0x0000_0246,
        cs: USER_CS,
        ss: USER_SS,
        fs_base: 0xdead_beef_0000_0000,
        err: 0,
        trapno: 0,
        cr2: 0xabc0_0000,
    }
}

fn fx() -> [u8; FPSTATE_SIZE] {
    let mut f = [0u8; FPSTATE_SIZE];
    for (i, b) in f.iter_mut().enumerate() {
        *b = (i % 251) as u8;
    }
    // A legal MXCSR at offset 24 (only low bits set).
    f[FP_MXCSR..FP_MXCSR + 4].copy_from_slice(&0x1f80u32.to_le_bytes());
    f
}

fn info() -> [u8; SIGINFO_SIZE] {
    let mut s = [0u8; SIGINFO_SIZE];
    s[0..4].copy_from_slice(&11u32.to_le_bytes());
    s
}

/// Write a frame for `r` and return the bytes starting at the ucontext.
fn frame_bytes(r: &X86Regs) -> [u8; FRAME_SIZE] {
    let f = fx();
    let i = info();
    let frame = Frame {
        regs: r,
        fx: &f,
        mask: 3,
        info: &i,
        altstack: AltStack::default(),
        restorer: 0x4000_1000,
    };
    let p = layout(0x2000, false, AltStack::default());
    let mut out = [0u8; FRAME_SIZE];
    write(&frame, &p, &mut out);
    out
}

#[test]
fn offsets_match_musl() {
    // Values printed by the offsetof probe against the zig musl headers.
    assert_eq!(SIGINFO_SIZE, 128);
    assert_eq!(UCONTEXT_SIZE, 936);
    assert_eq!(NGREG, 23);
    assert_eq!(SIGSET_SIZE, 128);
    assert_eq!(UC_FLAGS, 0);
    assert_eq!(UC_LINK, 8);
    assert_eq!(UC_STACK, 16);
    assert_eq!(UC_MCONTEXT, 40);
    assert_eq!(UC_SIGMASK, 296);
    assert_eq!(MC_GREGS, 0);
    assert_eq!(MC_FPREGS, 184);
    assert_eq!(FPSTATE_SIZE, 512);
    assert_eq!(FP_MXCSR, 24);
    assert_eq!(REG_CR2, 22);
    assert_eq!(FP_PADDING, 8);
    assert_eq!(OFF_UCONTEXT, 8);
    assert_eq!(OFF_SIGINFO, 944);
    assert_eq!(OFF_FPSTATE, 1080);
    assert_eq!(FRAME_SIZE, 1592);
}

#[test]
fn placement_invariants_all_alignments() {
    for base in 0x1000..0x3000u64 {
        let p = layout(base, false, AltStack::default());
        assert_eq!(p.fpstate % FP_ALIGN as u64, 0, "fpstate 64-aligned");
        assert_eq!(p.fpstate % 16, 0, "fxsave 16-aligned");
        assert_eq!(p.ucontext % 16, 0, "ucontext 16-aligned");
        // Pretcode is the handler's return address: at the first
        // instruction RSP % 16 == 8, i.e. (RSP + 8) % 16 == 0, as after a
        // call. Aligned SSE spills below RSP therefore work.
        assert_eq!(p.rsp % 16, 8, "pretcode 8 mod 16");
        assert_eq!((p.rsp + 8) % 16, 0, "(rsp + 8) % 16 == 0");
        assert_eq!(p.ucontext, p.rsp + OFF_UCONTEXT as u64);
        assert_eq!(p.siginfo, p.rsp + OFF_SIGINFO as u64);
        assert_eq!(p.fpstate, p.rsp + OFF_FPSTATE as u64);
        // Never inside the red zone, never above the base.
        assert!(p.rsp + FRAME_SIZE as u64 <= base.saturating_sub(RED_ZONE as u64));
    }
}

#[test]
fn placement_altstack_and_odd_rsp() {
    let alt = AltStack { sp: 0x7000_0040, flags: 0, size: 0x10_0040 };
    for base in [0x7fff_ffff_e001u64, 0x7fff_ffff_e007, 0x7fff_ffff_e00f, 0x81] {
        let p = layout(base, true, alt);
        assert_eq!(p.rsp % 16, 8);
        assert_eq!((p.rsp + 8) % 16, 0);
        assert!(p.fpstate % 64 == 0);
        assert!(p.ucontext % 16 == 0);
        // Frame sits inside the alternate stack, below its top.
        let top = alt.sp + alt.size;
        assert!(p.rsp >= alt.sp.saturating_sub(RED_ZONE as u64));
        assert!(p.rsp + FRAME_SIZE as u64 <= top);
    }
}

/// SA_ONSTACK without an armed alternate stack falls back to the thread's
/// own stack, not to address zero: a process whose leader never called
/// sigaltstack while its worker threads did still has to take SIGALRM.
#[test]
fn placement_altstack_flag_without_an_altstack_uses_the_callers_stack() {
    for base in [0x7fff_ffff_e000u64, 0x7fff_ffff_e008, 0x2000] {
        let p = layout(base, true, AltStack::default());
        assert_eq!(p.rsp % 16, 8);
        assert_eq!((p.rsp + 8) % 16, 0);
        assert!(p.rsp >= 0x1000, "the frame lands on the caller's stack, not near zero");
        assert!(p.rsp + FRAME_SIZE as u64 <= base.saturating_sub(RED_ZONE as u64));
    }
}

#[test]
fn round_trip_restores_every_register() {
    let r = regs();
    let f = fx();
    let i = info();
    let alt = AltStack { sp: 0x7000_0000, flags: 1, size: 0x10000 };
    let frame = Frame {
        regs: &r,
        fx: &f,
        mask: 0x0000_0000_4240_4040,
        info: &i,
        altstack: alt,
        restorer: 0x4000_1234,
    };
    let p = layout(0x7fff_ffff_e010, true, alt);
    let mut out = [0u8; FRAME_SIZE];
    write(&frame, &p, &mut out);

    // Pretcode at RSP; the frame past it is the ucontext.
    assert_eq!(&out[0..8], &0x4000_1234u64.to_le_bytes());
    assert_eq!(&out[OFF_SIGINFO..OFF_SIGINFO + 4], &11u32.to_le_bytes());
    assert_eq!(&out[OFF_FPSTATE..], &f[..]);

    let (got, got_fx, got_mask) = sigreturn(&out[OFF_UCONTEXT..]).expect("own frame");
    assert_eq!(got, r);
    assert_eq!(got_fx, f);
    assert_eq!(got_mask, frame.mask);
}

#[test]
fn red_zone_never_overwritten() {
    let r = regs();
    let f = fx();
    let i = info();
    let frame = Frame {
        regs: &r,
        fx: &f,
        mask: 7,
        info: &i,
        altstack: AltStack::default(),
        restorer: 0x4000_1000,
    };
    let base = 0x2000u64;
    let p = layout(base, false, AltStack::default());
    let mut out = [0xAAu8; FRAME_SIZE + 2048];
    // Shift the write so `out` also covers the red zone above the frame.
    let slack = (base - p.rsp) as usize;
    assert!(slack + FRAME_SIZE <= out.len());
    let win = &mut out[slack..slack + FRAME_SIZE];
    write(&frame, &p, win);
    let red = &out[slack - RED_ZONE..slack];
    assert!(red.iter().all(|&b| b == 0xAA), "red zone clobbered");
}

fn poke(bytes: &mut [u8], off: usize, v: u64) {
    bytes[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

#[test]
fn hostile_kernel_cs_is_forced() {
    let mut r = regs();
    r.cs = 0x10; // kernel code selector
    let mut bytes = frame_bytes(&r);
    // Even a hand-built frame with a kernel selector is overwritten.
    poke(&mut bytes, UC_MCONTEXT + MC_GREGS + REG_CSGSFS * 8, 0x10);
    let (got, _, _) = sigreturn(&bytes[OFF_UCONTEXT..]).expect("cs forced");
    assert_eq!(got.cs, USER_CS);
    assert_eq!(got.ss, USER_SS);
}

#[test]
fn hostile_rflags_are_sanitised() {
    let mut r = regs();
    // IOPL=3, VM, RF, NT, plus every keepable bit set.
    r.rflags = RFLAGS_KEEP | 0x3000 | (1 << 17) | (1 << 16) | (1 << 14);
    let bytes = frame_bytes(&r);
    let (got, _, _) = sigreturn(&bytes[OFF_UCONTEXT..]).expect("rflags sanitisable");
    assert_eq!(got.rflags & RFLAGS_KEEP, RFLAGS_KEEP, "user bits kept");
    assert_eq!(got.rflags & RFLAGS_FORCE, RFLAGS_FORCE, "IF and bit 1 forced");
    assert_eq!(got.rflags & 0x0000_3000, 0, "IOPL cleared");
    assert_eq!(got.rflags & (1 << 17 | 1 << 16 | 1 << 14), 0, "VM RF NT cleared");
}

#[test]
fn non_canonical_rip_rejected() {
    let mut r = regs();
    r.rip = 0x0000_FFFF_FFFF_F000; // bit 47 set, bits 63..48 clear
    let bytes = frame_bytes(&r);
    assert_eq!(sigreturn(&bytes[OFF_UCONTEXT..]), Err(Bad));
    r.rip = 0x0000_8000_0000_0000;
    let bytes = frame_bytes(&r);
    assert_eq!(sigreturn(&bytes[OFF_UCONTEXT..]), Err(Bad));
    // Canonical user and kernel addresses pass the check.
    r.rip = 0x0000_7fff_ffff_f000;
    let bytes = frame_bytes(&r);
    assert!(sigreturn(&bytes[OFF_UCONTEXT..]).is_ok());
}

#[test]
fn bad_mxcsr_rejected() {
    let r = regs();
    let f = fx();
    let i = info();
    let frame = Frame {
        regs: &r,
        fx: &f,
        mask: 0,
        info: &i,
        altstack: AltStack::default(),
        restorer: 0x4000_1000,
    };
    let p = layout(0x2000, false, AltStack::default());
    let mut out = [0u8; FRAME_SIZE];
    write(&frame, &p, &mut out);
    // Set a bit above the FXSAVE-defined range: FXRSTOR would #GP.
    poke(&mut out, OFF_FPSTATE + FP_MXCSR, 0x0010_0000);
    assert_eq!(sigreturn(&out[OFF_UCONTEXT..]), Err(Bad));
    // MXCSR_MASK-wide value is accepted (Goldmont Plus has DAZ).
    poke(&mut out, OFF_FPSTATE + FP_MXCSR, 0x0000_1f80);
    assert!(sigreturn(&out[OFF_UCONTEXT..]).is_ok());
    // Truncated frame is rejected.
    assert_eq!(sigreturn(&out[..UCONTEXT_SIZE]), Err(Bad));
}

#[test]
fn handler_regs_shape() {
    let p = layout(0x2000, false, AltStack::default());
    let h = handler_regs(&p, 0x4000_2000, 11, p.siginfo, p.ucontext);
    assert_eq!(h.rip, 0x4000_2000);
    assert_eq!(h.rdi, 11);
    assert_eq!(h.rsi, p.siginfo);
    assert_eq!(h.rdx, p.ucontext);
    assert_eq!(h.rax, 0);
    assert_eq!(h.rsp, p.rsp);
    assert_eq!(h.rflags & (1 << 8 | 1 << 10 | 1 << 18), 0, "TF DF AC clear");
    assert_eq!(h.rflags & (1 << 9), 1 << 9, "IF on");
    assert_eq!(h.cs, USER_CS);
    assert_eq!(h.ss, USER_SS);
}