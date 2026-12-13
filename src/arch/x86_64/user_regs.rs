//! The one place where the kernel's x86_64 user register frame becomes the
//! shapes user space sees: musl's `struct user_regs_struct` (sys/user.h, 27
//! u64) for ptrace GETREGSET/SETREGSET and GETREGS/SETREGS, and the kernel
//! `struct elf_prstatus` (linux/elf.h) for the coredump NT_PRSTATUS note. If
//! the frame layout in user.rs changes, this is the only place that changes.
//!
//! The frame keeps the contract of docs/arch.md: x[0..6] are RDI, RSI, RDX,
//! R10, R8, R9; x[8] is RAX (the syscall number at a syscall entry, kept out
//! of the argument slots); x[9..16] back R15..R11 and RCX; spsr carries the
//! emulated NZCV (SF, ZF, CF, OF in bits 31..28) and single-step (TF) in bit
//! 21. The Svc entry saves the original x86_64 syscall number in x[30]
//! before the adapter translates x[8] to the arm64 number, so seccomp's nr,
//! SIGSYS's si_syscall and orig_rax all report the x86 number (see
//! docs/x86-syscall-adapter.md).

use alloc::vec::Vec;

use super::exception::Regs;

/// The regset kinds. musl's elf.h numbers the floating-point set
/// NT_FPREGSET 2 on every architecture; coredumps also call it NT_PRFPREG
/// (0x100). The kernel answers both names with the same FXSAVE image.
pub const NT_PRSTATUS: u32 = 1;
pub const NT_FPREGSET: u32 = 2;
pub const NT_PRFPREG: u32 = 0x100;
pub const NGREG: usize = 27;
pub const REGS_SIZE: usize = NGREG * 8;
/// The x86 `struct elf_prstatus`: the 112-byte header (siginfo words, the
/// two signal sets, four pids and four 8-byte timevals), pr_reg at 112 and
/// pr_fpvalid at 328, so the note payload is 336 bytes.
pub const PRSTATUS_SIZE: usize = 336;
pub const PRSTATUS_REG: usize = 112;
pub const PRSTATUS_FPVALID: usize = 328;
pub const FXSAVE_SIZE: usize = 512;
/// The EFLAGS bits the spsr carries: CF, ZF, SF, TF, IF, OF.
const CF: u64 = 1;
const ZF: u64 = 1 << 6;
const SF: u64 = 1 << 7;
const TF: u64 = 1 << 8;
const IF: u64 = 1 << 9;
const OF: u64 = 1 << 11;
/// User-mode segment words: cs and ss carry RPL 3.
const CS: u64 = 0x33;
const SS: u64 = 0x2B;
/// The spsr bits the contract keeps: NZCV in 31..28, single-step (TF) in 21.
pub const NZCV: u64 = 0xF << 28;
pub const SS_BIT: u64 = 1 << 21;
/// The synthesised ESR encoding of a breakpoint (EC 0x3c) that user.rs sets
/// when it turns an x86 INT3 into the user trap.
pub const ESR_EC_BRK: u64 = 0x3c << 26;

// The seams to user.rs's x86-private fields. Each reads one value from the
// frame; when user.rs carries the real thing (raw RFLAGS, the FS/GS base
// MSRs, the 512-byte FXSAVE area) these are the only functions that change.
// Today they are derived from the contract's public fields.

/// The original x86_64 syscall number, saved in x[30] by the Svc entry
/// before the adapter translates x[8]. Reported as seccomp's nr, SIGSYS's
/// si_syscall and user_regs_struct's orig_rax.
fn xorig(r: &Regs) -> u64 {
    r.x[30]
}
/// Raw RFLAGS, until user.rs carries it: the spsr flags plus IF, which user
/// space always holds set.
fn xflags(r: &Regs) -> u64 {
    eflags_from_spsr(r.spsr)
}
/// The FS and GS base registers, until user.rs carries them.
fn xfs_base(_r: &Regs) -> u64 {
    0
}
fn xgs_base(_r: &Regs) -> u64 {
    0
}

/// The EFLAGS value the spsr flags stand for: the four condition bits, TF,
/// and IF.
pub fn eflags_from_spsr(spsr: u64) -> u64 {
    let mut e = IF;
    if spsr & (1 << 29) != 0 {
        e |= CF;
    }
    if spsr & (1 << 30) != 0 {
        e |= ZF;
    }
    if spsr & (1 << 31) != 0 {
        e |= SF;
    }
    if spsr & (1 << 28) != 0 {
        e |= OF;
    }
    if spsr & SS_BIT != 0 {
        e |= TF;
    }
    e
}

/// The spsr flags an EFLAGS value stands for: the four condition bits and
/// TF. The user-modifiable bits only; IF, IOPL, NT, RF, VM and AC are the
/// kernel's to force on the way back to ring 3 (user.rs).
pub fn spsr_from_eflags(e: u64) -> u64 {
    let mut s = 0;
    if e & CF != 0 {
        s |= 1 << 29;
    }
    if e & ZF != 0 {
        s |= 1 << 30;
    }
    if e & SF != 0 {
        s |= 1 << 31;
    }
    if e & OF != 0 {
        s |= 1 << 28;
    }
    if e & TF != 0 {
        s |= SS_BIT;
    }
    s
}

/// The rip a breakpoint stop reports: the INT3 byte itself, one before the
/// saved rip. user.rs keeps the frame rip at the byte after the INT3 (the
/// hardware value), which is what real Linux keeps in pt_regs; the compat
/// layer reports the breakpoint address, which is what real Linux puts in
/// si_addr and what the cdebug test reads back from GETREGSET. Every other
/// stop reports the saved rip unchanged.
pub fn report_rip(r: &Regs) -> u64 {
    if r.esr == ESR_EC_BRK {
        r.pc.wrapping_sub(1)
    } else {
        r.pc
    }
}

/// musl's user_regs_struct: r15 r14 r13 r12 rbp rbx r11 r10 r9 r8 rax rcx
/// rdx rsi rdi orig_rax rip cs eflags rsp ss fs_base gs_base ds es fs gs.
/// RAX is x[8]: the syscall number at a trap or a syscall entry, the
/// handler's answer at a syscall exit. ORIG_RAX is x[30], the original x86
/// number the Svc entry saved before the adapter translated x[8].
pub fn user_regs(r: &Regs) -> [u64; NGREG] {
    let rax = r.x[8];
    let orig = xorig(r);
    [
        r.x[9],
        r.x[10],
        r.x[11],
        r.x[12],
        r.x[13],
        r.x[14],
        r.x[15],
        r.x[3],
        r.x[5],
        r.x[4],
        rax,
        r.x[16],
        r.x[2],
        r.x[1],
        r.x[0],
        orig,
        report_rip(r),
        CS,
        xflags(r),
        r.sp,
        SS,
        xfs_base(r),
        xgs_base(r),
        0,
        0,
        0,
        0,
    ]
}

/// The 27 words as a 216-byte little-endian string, for the regset and
/// coredump copies.
pub fn user_regs_bytes(r: &Regs) -> Vec<u8> {
    user_regs(r).iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// The inverse of user_regs: write the 27 words back into the frame. The
/// segment words are constants in user mode and are ignored; EFLAGS syncs
/// the spsr flags; everything else lands in its own slot. The RAX word
/// honours the phase, so a tracer that sets it at a syscall exit stop
/// changes the return value and at any other stop the live register.
pub fn set_user_regs(r: &mut Regs, b: &[u64; NGREG]) {
    r.x[9] = b[0];
    r.x[10] = b[1];
    r.x[11] = b[2];
    r.x[12] = b[3];
    r.x[13] = b[4];
    r.x[14] = b[5];
    r.x[15] = b[6];
    r.x[3] = b[7];
    r.x[5] = b[8];
    r.x[4] = b[9];
    // RAX is x[8] on x86: a tracer setting it at a syscall exit changes the
    // answer, at an entry it changes the number; both land in the same slot.
    r.x[8] = b[10];
    r.x[16] = b[11];
    r.x[2] = b[12];
    r.x[1] = b[13];
    r.x[0] = b[14];
    // orig_rax is the saved x86 number; a tracer that rewrites it changes
    // what the next seccomp and SIGSYS report, so honour it.
    r.x[30] = b[15];
    // The inverse of report_rip: a rip reported from a breakpoint stop is
    // the INT3 byte, so the frame keeps it one ahead.
    r.pc = if r.esr == ESR_EC_BRK { b[16].wrapping_add(1) } else { b[16] };
    r.sp = b[19];
    r.spsr = (r.spsr & !(NZCV | SS_BIT)) | spsr_from_eflags(b[18]);
}

/// The 512-byte FXSAVE image: the header, the ST area, the MXCSR pair and
/// the XMM area. The frame carries the vectors only, in q[0..16], which
/// land in the XMM area at byte 0xF0; the ST area and the header are zero
/// until user.rs carries the full x87/SSE state.
pub fn fxsave(r: &Regs) -> [u8; FXSAVE_SIZE] {
    let mut out = [0u8; FXSAVE_SIZE];
    for (j, q) in r.q[..16].iter().enumerate() {
        let lo = (q & u128::from(u64::MAX)) as u64;
        let hi = (*q >> 64) as u64;
        out[(0xF0 + 16 * j)..(0xF0 + 16 * j) + 8].copy_from_slice(&lo.to_le_bytes());
        out[(0xF8 + 16 * j)..(0xF8 + 16 * j) + 8].copy_from_slice(&hi.to_le_bytes());
    }
    out
}

/// The inverse of fxsave.
pub fn fxrestore(r: &mut Regs, b: &[u8; FXSAVE_SIZE]) {
    for (j, q) in r.q[..16].iter_mut().enumerate() {
        let lo = u64::from_le_bytes(b[(0xF0 + 16 * j)..(0xF0 + 16 * j) + 8].try_into().unwrap());
        let hi = u64::from_le_bytes(b[(0xF8 + 16 * j)..(0xF8 + 16 * j) + 8].try_into().unwrap());
        *q = lo as u128 | ((hi as u128) << 64);
    }
}


