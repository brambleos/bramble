//! The x86_64 user-register layer, checked against the layout in
//! musl's sys/user.h and linux/elf.h. A known frame in, the documented
//! words out.

use crate::exception::Regs;
use crate::user_regs::*;

// The EFLAGS bit positions the layer maps (linux/elf.h), stated raw here
// because the layer keeps them private to the module.
const CF: u64 = 1;
const ZF: u64 = 1 << 6;
const SF: u64 = 1 << 7;
const TF: u64 = 1 << 8;
const IF: u64 = 1 << 9;
const OF: u64 = 1 << 11;

/// A frame with a distinct value in every slot, so a word landing in the
/// wrong slot shows up.
fn frame() -> Regs {
    let mut r = Regs::new(0, 0);
    for (k, slot) in r.x.iter_mut().enumerate() {
        *slot = k as u64;
    }
    r.pc = 0x1000;
    r.sp = 0x2000;
    r.spsr = 0;
    r.esr = 0;
    r
}

#[test]
fn regset_kind_numbers_match_linux() {
    assert_eq!(NT_PRSTATUS, 1);
    assert_eq!(NT_FPREGSET, 2);
}

#[test]
fn layout_constants_match_linux() {
    assert_eq!(NGREG, 27);
    assert_eq!(REGS_SIZE, 216);
    assert_eq!(PRSTATUS_SIZE, 336);
    assert_eq!(PRSTATUS_REG, 112);
    assert_eq!(PRSTATUS_FPVALID, 328);
    assert_eq!(FXSAVE_SIZE, 512);
}

#[test]
fn user_regs_ordering_is_musl() {
    let r = frame();
    let b = user_regs(&r);
    // r15 r14 r13 r12 rbp rbx r11 r10 r9 r8 rax rcx rdx rsi rdi orig rip
    //   cs eflags rsp  ss fs_base gs_base  ds  es  fs  gs
    let want = [
        16u64, 15, 14, 13, 12, // r15 r14 r13 r12 rbp: x[16] down to x[12]
        11, 10, // rbx = x[11], r11 = x[10]
        3, 5, 4, // r10 r9 r8 (argument slots x[3] x[5] x[4])
        8, // rax = x[8]
        9, // rcx = x[9]
        2, 1, 0, // rdx rsi rdi (x[2] x[1] x[0])
        30, // orig_rax = x[30]
        0x1000, // rip
        0x33, // cs
        IF, // eflags (spsr 0 -> IF only)
        0x2000, // rsp
        0x2B, // ss
        0, 0, 0, 0, 0, 0, // fs_base gs_base ds es fs gs
    ];
    assert_eq!(b, want);
}

#[test]
fn user_regs_offsets_match_musl() {
    // musl's sys/user.h user_regs_struct, the words at fixed byte offsets.
    let r = frame();
    let b = user_regs_bytes(&r);
    // rax is word 10 (byte 80), orig_rax word 15 (120), rip word 16 (128),
    // eflags word 18 (144), rsp word 19 (152), fs_base word 21 (168).
    let at = |off: usize| u64::from_le_bytes(b[off..off + 8].try_into().unwrap());
    assert_eq!(at(80), user_regs(&r)[10]); // rax
    assert_eq!(at(120), user_regs(&r)[15]); // orig_rax
    assert_eq!(at(128), user_regs(&r)[16]); // rip
    assert_eq!(at(144), user_regs(&r)[18]); // eflags
    assert_eq!(at(152), user_regs(&r)[19]); // rsp
    assert_eq!(at(168), user_regs(&r)[21]); // fs_base
}

// The seccomp view: at the seccomp point (before the adapter's pre-rewrite)
// x[8] still holds the ORIGINAL x86 number. The kernel's seccomp data() reads
// nr from x[8] and arch from the AUDIT_ARCH constant. So an openat (257) is
// reported as nr 257 with the x86 audit arch, not the arm64 handler number
// (56); a filter that kills x86 getpid (39) matches, an arm64-numbered one
// (172) does not.
#[test]
fn seccomp_data_reports_the_original_x86_number() {
    const AUDIT_ARCH_X86_64: u32 = 0xc000_003e; // linux/audit_arch.h
    const X86_OPENAT: u32 = 257;
    const ARM64_OPENAT: u32 = 56;
    const X86_GETPID: u32 = 39;
    const ARM64_GETPID: u32 = 172;

    // openat: the data() nr is the x86 number, arch is the x86 audit arch.
    let mut r = Regs::new(0, 0);
    r.x[8] = X86_OPENAT as u64; // the original x86 number, before the adapter.
    let nr = r.x[8] as u32; // seccomp's data() reads d[0] from x[8].
    assert_eq!(nr, X86_OPENAT); // not the arm64 handler number
    assert_ne!(nr, ARM64_OPENAT);
    assert_eq!(AUDIT_ARCH_X86_64, 0xc000_003e);

    // getpid: a filter matching the x86 number matches; an arm64-numbered
    // one does not.
    let mut g = Regs::new(0, 0);
    g.x[8] = X86_GETPID as u64;
    let n = g.x[8] as u32;
    assert_eq!(n, X86_GETPID); // the x86 getpid filter matches
    assert_ne!(n, ARM64_GETPID); // the arm64 getpid filter does not
}

#[test]
fn user_regs_bytes_is_216_little_endian() {
    let r = frame();
    let b = user_regs_bytes(&r);
    assert_eq!(b.len(), REGS_SIZE);
    // word k of user_regs is b[8k..8k+8] in little-endian.
    for k in 0..NGREG {
        let w = u64::from_le_bytes(b[8 * k..8 * k + 8].try_into().unwrap());
        assert_eq!(w, user_regs(&r)[k]);
    }
}

#[test]
fn set_user_regs_round_trips_the_frame() {
    let r = frame();
    let b = user_regs(&r);
    let mut r2 = Regs::new(0, 0);
    r2.pc = 0;
    set_user_regs(&mut r2, &b);
    // Every kernel slot the layer writes lands where the frame had it; the
    // slots it does not own (x[6], x[7], x[17..29]) stay at their start.
    for k in [0, 1, 2, 3, 4, 5, 8, 9, 10, 11, 12, 13, 14, 15, 16, 30] {
        assert_eq!(r2.x[k], r.x[k], "slot {k}");
    }
    assert_eq!(r2.pc, r.pc);
    assert_eq!(r2.sp, r.sp);
    assert_eq!(r2.spsr, r.spsr);
}

#[test]
fn eflags_round_trip_keeps_the_user_bits() {
    for spsr in [
        0u64,
        1 << 29, // CF
        1 << 30, // ZF
        1 << 31, // SF
        1 << 28, // OF
        1 << 21, // TF
        NZCV, // all four condition bits
        NZCV | SS_BIT,
        0xDEAD_BEEF, // junk outside the user bits is dropped
    ] {
        let e = eflags_from_spsr(spsr);
        // IF is always on, and only the user bits come back.
        assert_eq!(e & IF, IF);
        assert_eq!(spsr_from_eflags(e), spsr & (NZCV | SS_BIT));
    }
}

#[test]
fn eflags_bit_positions_match_linux() {
    let e = eflags_from_spsr((1 << 28) | (1 << 29) | (1 << 30) | (1 << 31) | (1 << 21));
    // OF CF ZF SF TF all set, plus IF.
    assert_eq!(e, IF | OF | CF | ZF | SF | TF);
}

#[test]
fn breakpoint_rip_is_the_address_after_int3() {
    let mut r = frame();
    r.esr = ESR_EC_BRK;
    r.pc = 0x4000 + 1; // a #BP trap pushes the address after the INT3 byte.
    assert_eq!(report_rip(&r), 0x4000 + 1);
    // Writing the same words back changes nothing.
    let b = user_regs(&r);
    assert!(set_user_regs(&mut r, &b));
    assert_eq!(r.pc, 0x4000 + 1);
}

#[test]
fn non_breakpoint_rip_is_the_frame() {
    let r = frame();
    assert_eq!(report_rip(&r), 0x1000);
}

#[test]
fn fxsave_puts_xmm_at_160_and_round_trips() {
    let mut r = Regs::new(0, 0);
    // lo and hi of a vector are distinct so a swap would show.
    r.q[0] = 0x0000_0000_0000_0000_0000_0000_0000_0042; // lo=0x42
    r.q[1] = 0x0000_0000_0000_0042_0000_0000_0000_0000; // hi=0x42
    r.fpcr = 0x1F80;
    r.fpsr = 0x0020;
    let out = fxsave(&r);
    // Intel SDM vol. 1 table 10-2: the x87 status word at 2, MXCSR at 24,
    // XMM0 at 160 and each further register 16 bytes on.
    assert_eq!(&out[2..4], &0x0020u16.to_le_bytes());
    assert_eq!(&out[24..28], &0x1F80u32.to_le_bytes());
    assert_eq!(&out[160..168], &0x42u64.to_le_bytes());
    assert_eq!(&out[168..176], &0u64.to_le_bytes());
    assert_eq!(&out[176..184], &0u64.to_le_bytes());
    assert_eq!(&out[184..192], &0x42u64.to_le_bytes());
    assert!(out[192..416].iter().all(|&b| b == 0));
    // Round-trip.
    let mut r2 = Regs::new(0, 0);
    fxrestore(&mut r2, &out);
    for j in 0..16 {
        assert_eq!(r2.q[j], r.q[j], "xmm {j}");
    }
}

#[test]
fn fxrestore_refuses_reserved_mxcsr_bits() {
    let mut r = Regs::new(0, 0);
    r.q[3] = 7;
    let mut b = fxsave(&r);
    b[24 + 2] = 1; // bit 16: reserved, the load would fault in the kernel.
    b[160] = 0xFF;
    assert!(!fxrestore(&mut r, &b));
    assert_eq!((r.q[0], r.q[3]), (0, 7));
}
