//! The pure halves of the ring 3 entry and exit. Every value here is
//! checked against the published Intel SDM encodings and against the
//! AArch64 constants the shared code already decodes, so a wrong
//! number anywhere in the translation breaks a test.

use std::mem::offset_of;

use super::*;

// The AArch64 EC values the shared decoders switch on, copied here so
// the test does not depend on kernel-only modules.
const A64_EC_DATA: u64 = 0x24;
const A64_EC_INST: u64 = 0x20;
const A64_EC_FP: u64 = 0x2c;
const A64_EC_SP_ALN: u64 = 0x26;
const A64_EC_SYSREG: u64 = 0x18;
const A64_EC_SERROR: u64 = 0x2f;
const A64_EC_STEP: u64 = 0x32;
const A64_EC_BRK: u64 = 0x3c;
const A64_EC_NMI: u64 = 0x07;
const A64_DFSC_ALN: u64 = 0x21;
const A64_FSC_NOTP: u64 = 0x04;
const A64_FSC_PERM: u64 = 0x0a;
const A64_EWR: u64 = 1 << 6;

#[test]
fn frame_layout_matches_the_shared_contract() {
    // The tail is 696 bytes of fields (through the task's gs_base) and
    // the struct's 16-byte alignment (the u128 lanes) pads it by a word
    // to 1520.
    assert_eq!(core::mem::size_of::<Regs>(), 1520);
    assert_eq!(PUB_SIZE, 816);
    assert_eq!(TAIL_SIZE, 696);
    assert_eq!(PUB_SIZE + TAIL_SIZE, 1512);
    assert_eq!(offset_of!(Regs, gs_base), PUB_SIZE + OFF_GS_BASE);
    assert_eq!(offset_of!(Regs, x), 0);
    assert_eq!(offset_of!(Regs, sp), 248);
    assert_eq!(offset_of!(Regs, pc), 256);
    assert_eq!(offset_of!(Regs, spsr), 264);
    assert_eq!(offset_of!(Regs, fpcr), 272);
    assert_eq!(offset_of!(Regs, fpsr), 280);
    assert_eq!(offset_of!(Regs, esr), 288);
    assert_eq!(offset_of!(Regs, far), 296);
    assert_eq!(offset_of!(Regs, q), 304);
    // The tail, at the offsets the assembly addresses.
    assert_eq!(PUB_SIZE + OFF_RFLAGS, 816);
    assert_eq!(PUB_SIZE + OFF_CS, 824);
    assert_eq!(PUB_SIZE + OFF_SS, 826);
    assert_eq!(PUB_SIZE + OFF_FLAGS, 828);
    assert_eq!(PUB_SIZE + OFF_KSP, 832);
    assert_eq!(PUB_SIZE + OFF_FS_BASE, 840);
    assert_eq!(PUB_SIZE + OFF_K_RBP, 848);
    assert_eq!(PUB_SIZE + OFF_K_R12, 856);
    assert_eq!(PUB_SIZE + OFF_K_R13, 864);
    assert_eq!(PUB_SIZE + OFF_K_R14, 872);
    assert_eq!(PUB_SIZE + OFF_K_R15, 880);
    assert_eq!(PUB_SIZE + OFF_FXSAVE, 896);
    assert_eq!(PUB_SIZE + OFF_FXSAVE + 512, PUB_SIZE + OFF_SYS_ARGS);
    // The SYSCALL bookkeeping: six arguments, RAX, the return address and
    // the four-word fixup, then the task's own GS base which the exit asm
    // reads at OFF_GS_BASE.
    assert_eq!(OFF_GS_BASE, 688);
    assert_eq!(PUB_SIZE + OFF_GS_BASE, 1504);
    assert_eq!(PUB_SIZE + OFF_SYS_ARGS + 12 * 8, PUB_SIZE + OFF_GS_BASE);
    assert_eq!(PUB_SIZE + OFF_GS_BASE + 8, 1512);
    assert_eq!(core::mem::size_of::<Regs>() - (PUB_SIZE + OFF_GS_BASE + 8), 8, "one word of alignment padding");
}

#[test]
fn a_fresh_frame_is_clean() {
    let r = Regs::new(0x4000_1000, 0x4000_2000);
    assert_eq!(r.pc, 0x4000_1000);
    assert_eq!(r.sp, 0x4000_2000);
    assert_eq!(r.spsr, 0);
    assert_eq!(r.fpcr, 0x1F80);
    assert_eq!(r.fpsr, 0);
    assert_eq!(r.esr, 0);
    assert_eq!(r.far, 0);
    assert!(r.q.iter().all(|q| *q == 0));
    assert!(r.x.iter().all(|x| *x == 0));
}

#[test]
fn rflags_to_spsr_keeps_only_nzcv_and_ss() {
    assert_eq!(rflags_to_spsr(0), 0);
    assert_eq!(rflags_to_spsr(1 << 8), SPSR_SS);
    assert_eq!(rflags_to_spsr(1 << 11), 1 << 28);
    assert_eq!(rflags_to_spsr(1 << 0), 1 << 29);
    assert_eq!(rflags_to_spsr(1 << 7), 1 << 31);
    assert_eq!(rflags_to_spsr(1 << 6), 1 << 30);
    assert_eq!(
        rflags_to_spsr((1 << 11) | (1 << 0) | (1 << 7) | (1 << 6) | (1 << 8)),
        0xF000_0000 | SPSR_SS
    );
    // The flags that stay in rflags must not leak into SPSR.
    assert_eq!(rflags_to_spsr(1 << 2 | 1 << 4 | 1 << 10 | 1 << 21), 0);
}

/// The task's own GS base is per-task state in the frame, zero for a fresh
/// task.
#[test]
fn a_fresh_frame_carries_no_task_gs_base() {
    let r = Regs::new(0x4000_1000, 0x4000_2000);
    assert_eq!(r.gs_base, 0, "a fresh task has never written a GS base");
    assert_eq!(r.x86_gs_base(), 0);
}

#[test]
fn spsr_to_rflags_reapplies_and_normalises() {
    // All of NZCV and SS requested, over a saved VF|IF|BIT1:
    // SF, ZF, CF, OF and TF come back in their RFLAGS positions.
    let f = spsr_to_rflags(0xF000_0000 | SPSR_SS, 0x80_202);
    assert_eq!(f, 0x80BC3);
    // IOPL and VM cannot come back; IF cannot go away; PF is not invented.
    let f = spsr_to_rflags(0, 0x3 << 12 | 1 << 17);
    assert_eq!(f, 0x202);
    // A single N bit over a clean save.
    let f = spsr_to_rflags(1 << 31, 0);
    assert_eq!(f, 0x80 | 0x202);
    // A saved AC survives the normalisation; NT, RF, VM and IOPL do not.
    let f = spsr_to_rflags(0, 1 << 18);
    assert_eq!(f, 0x202 | 1 << 18);
    // Round trip: applying SPSR derived from f over f gives f
    // normalised for CPL 3. IOPL, NT, RF, VM and AC are cleared (AC
    // re-set if it was), the reserved and IF bits are forced on, and
    // everything else - NZCV, TF, PF, AF, DF, VF, ID - is left as saved. 0x203,
    // 0x202, 0x242 and 0x247 are what a comparison of two doubles leaves for
    // below, above, equal and not a number.
    for f in [0x203, 0x202, 0x242, 0x247, 0x80_202, 0xF080_2206, 0, 0xED7, 0x80_202 | 1 << 17 | 3 << 12 | 1 << 18] {
        let cleared = 3u64 << 12 | 1 << 14 | 1 << 16 | 1 << 17 | 1 << 18;
        let want = (f & !cleared) | 0x202 | (f & (1 << 18));
        assert_eq!(spsr_to_rflags(rflags_to_spsr(f), f), want, "for {f:#x}");
    }
}

#[test]
fn esr_synthesis_matches_the_shared_decoders() {
    let (esr, far) = synthesize_esr_far(14, 0, 0x4000_1000, 0);
    assert_eq!(esr, A64_EC_DATA << 26 | A64_FSC_NOTP);
    assert_eq!(far, 0x4000_1000);

    let (esr, far) = synthesize_esr_far(14, 0x03, 0x4000_2000, 0);
    assert_eq!(esr, A64_EC_DATA << 26 | A64_FSC_PERM | A64_EWR);
    assert_eq!(far, 0x4000_2000);

    let (esr, _) = synthesize_esr_far(14, 0x10, 0, 0);
    assert_eq!(esr, A64_EC_INST << 26 | A64_FSC_NOTP);

    let (esr, _) = synthesize_esr_far(13, 0, 0, 0);
    assert_eq!(esr, A64_EC_SYSREG << 26);

    let (esr, _) = synthesize_esr_far(6, 0, 0, 0);
    assert_eq!(esr, 0);

    let (esr, _) = synthesize_esr_far(1, 0, 0, 0x80);
    assert_eq!(esr, A64_EC_STEP << 26);
    let (esr, _) = synthesize_esr_far(1, 0, 0, 0);
    assert_eq!(esr, A64_EC_BRK << 26);
    let (esr, _) = synthesize_esr_far(3, 0, 0, 0);
    assert_eq!(esr, A64_EC_BRK << 26);

    let (esr, _) = synthesize_esr_far(7, 0, 0, 0);
    assert_eq!(esr, A64_EC_NMI << 26);

    for v in [8u8, 9, 12, 17, 19, 20, 21, 22, 31] {
        let (esr, far) = synthesize_esr_far(v, 0, 0, 0);
        assert_eq!(esr, A64_EC_SERROR << 26, "vector {v}");
        assert_eq!(far, 0);
    }

    let (esr, _) = synthesize_esr_far(4, 0, 0, 0);
    assert_eq!(esr, A64_EC_SP_ALN << 26);
    let (esr, _) = synthesize_esr_far(11, 0, 0, 0);
    assert_eq!(esr, A64_EC_SP_ALN << 26);
    let (esr, _) = synthesize_esr_far(16, 0, 0, 0);
    assert_eq!(esr, A64_EC_DATA << 26 | A64_DFSC_ALN);
    let (esr, _) = synthesize_esr_far(10, 0, 0, 0);
    assert_eq!(esr, A64_EC_DATA << 26 | A64_FSC_PERM);
    let (esr, _) = synthesize_esr_far(15, 0, 0, 0);
    assert_eq!(esr, A64_EC_FP << 26);
    let (esr, _) = synthesize_esr_far(18, 0, 0, 0);
    assert_eq!(esr, A64_EC_FP << 26);

    // NMI and device interrupts carry no syndrome.
    for v in [0u8, 2, 5, 32, 47, 255] {
        let (esr, far) = synthesize_esr_far(v, 0, 0, 0);
        assert_eq!(esr, 0, "vector {v}");
        assert_eq!(far, 0);
    }
}

#[test]
fn canonical_checks_the_address_space() {
    assert!(canonical(0));
    assert!(canonical(0x0000_7FFF_FFFF_FFFF));
    assert!(!canonical(0x0000_8000_0000_0000));
    assert!(!canonical(0x0001_0000_0000_0000));
    assert!(canonical(0xFFFF_8000_0000_0000));
    assert!(canonical(0xFFFF_FFFF_FFFF_FFFF));
    assert!(!canonical(0x7FFF_FFFF_FFFF_FFFF));
}

#[test]
fn gregs_round_trips_the_x86_view() {
    let mut r = Regs::new(0x4000_3000, 0x4000_4000);
    r.x[0] = 1;
    r.x[8] = 8;
    r.x[9] = 9;
    r.x[11] = 11;
    r.x[12] = 12;
    r.x[13] = 13;
    r.x[14] = 14;
    r.x[15] = 15;
    r.x[16] = 16;
    let g = gregs(&r);
    assert_eq!(g[0], 16);
    assert_eq!(g[1], 15);
    assert_eq!(g[2], 14);
    assert_eq!(g[3], 13);
    assert_eq!(g[4], 12);
    assert_eq!(g[5], 11);
    assert_eq!(g[6], 0);
    assert_eq!(g[7], 0);
    assert_eq!(g[8], 0);
    assert_eq!(g[9], 0);
    assert_eq!(g[10], 1);
    assert_eq!(g[11], 0);
    assert_eq!(g[12], 0);
    assert_eq!(g[13], 9);
    assert_eq!(g[14], 8);
    assert_eq!(g[15], 0x4000_3000);
    assert_eq!(g[16], 0x4000_4000);
    assert!(g[17..].iter().all(|w| *w == 0));

    let mut back = Regs::new(0, 0);
    gregs_to_regs(&g, &mut back);
    assert_eq!(back.x[0], r.x[0]);
    assert_eq!(back.x[8], r.x[8]);
    assert_eq!(back.x[9], r.x[9]);
    assert_eq!(back.x[11], r.x[11]);
    assert_eq!(back.x[12], r.x[12]);
    assert_eq!(back.x[13], r.x[13]);
    assert_eq!(back.x[14], r.x[14]);
    assert_eq!(back.x[15], r.x[15]);
    assert_eq!(back.x[16], r.x[16]);
    assert_eq!(back.pc, r.pc);
    assert_eq!(back.sp, r.sp);
}

#[test]
fn star_and_fsgsbase_follow_the_sdm() {
    // STAR: SYSCALL takes the kernel CS in the low half, SYSRET the
    // user-base in the top half; slot three must stay null or the
    // +16/+8 arithmetic would land in a live descriptor.
    assert_eq!((gdt::IA32_STAR >> 32) & 0xFFFF, gdt::SEL_KCODE as u64);
    assert_eq!((gdt::IA32_STAR >> 48) & 0xFFFF, gdt::SEL_USER_BASE as u64);
    assert_eq!((gdt::SEL_USER_BASE as u64 + 16) | 3, (gdt::SEL_UCODE as u64) | 3);
    assert_eq!((gdt::SEL_USER_BASE as u64 + 8) | 3, (gdt::SEL_UDATA as u64) | 3);
    // FSGSBASE is bit 16 of CR4; the kernel GS base is MSR 0xC0000102.
    assert_eq!(cr::CR4_FSGSBASE, 1 << 16);
    assert_eq!(cr::CR4_SMAP, 1 << 21);
    // FMASK clears exactly IF, TF, DF, AC and NT on entry: the
    // arithmetic flags survive the call.
    assert_eq!(FMASK, 0x44700);
    assert_eq!(gdt::MSR_KERNEL_GS_BASE, 0xC000_0102);
    assert_eq!(gdt::MSR_GS_BASE, 0xC000_0101);
    assert_eq!(msr::IA32_FS_BASE, 0xC000_0100);
    assert_eq!(msr::IA32_LSTAR, 0xC000_0082);
    assert_eq!(msr::IA32_STAR, 0xC000_0081);
    assert_eq!(msr::IA32_FMASK, 0xC000_0084);
}

#[test]
fn the_per_core_area_is_where_the_entry_expects() {
    assert_eq!(gdt::PERCORE_SELF, 0);
    assert_eq!(gdt::PERCORE_STACK, 16);
    assert_eq!(gdt::PERCORE_SCRATCH, 24);
    assert_eq!(gdt::PERCORE_TASK, 32);
}

/// The kernel source, as text, for the tests that check the shape of the
/// entry and exit assembly and of `init_user` rather than their behaviour
/// (there is no ring 3 on a host).
const USER_SRC: &str = include_str!("../../../src/arch/x86_64/user.rs");

fn between(src: &str, start: &str, end: &str) -> String {
    let a = src.find(start).expect("start marker");
    let b = src[a..].find(end).map(|o| a + o).expect("end marker");
    // Comments are prose, not code: strip them so the assertions below
    // match instructions only.
    src[a..b]
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn swapgs_opens_the_syscall_entry() {
    let entry = between(USER_SRC, "x86_syscall_entry:", ".globl x86_task_enter");
    let swap = entry.find("swapgs").expect("entry has no swapgs");
    let first_gs = entry.find("%gs:").expect("entry never touches %gs");
    assert!(swap < first_gs, "SYSCALL entry touches %gs before swapgs");
    // One, and only at the top: the entry swapgs parks the task's own GS
    // base in the inactive slot (from_syscall takes it into the frame's
    // gs_base) and puts the kernel's per-core area live in GS_BASE. The
    // kernel stays in kernel view through the scheduler, so every gs:
    // read on the way in and on the way out sees the kernel's area: the
    // one swap back to the task's own base is x86_task_enter's exit
    // swapgs. The user's wrgsbase value is never trusted or read.
    assert_eq!(entry.matches("swapgs").count(), 1, "entry swaps once, in");
    for (i, _) in entry.match_indices("%gs:") {
        assert!(i > swap, "a %gs: read at byte {i} precedes the entry swapgs");
    }
}

#[test]
fn every_kernel_gs_read_on_exit_precedes_the_final_swapgs() {
    let exit = between(USER_SRC, "x86_task_enter:", "\"#");
    let last_gs = exit.rfind("%gs:").expect("exit reads no %gs");
    let last_swap = exit.rfind("swapgs").expect("exit never swaps back");
    assert!(last_gs < last_swap, "exit returns to ring 3 after swapping GS back");
    // One swap serves both returns, and the task's own base follows it.
    assert_eq!(exit.matches("\n    swapgs\n").count(), 1, "one exit swap, before the returns part");
    let code = exit.find("    movq  1504(%rdi), %r8\n    swapgs\n    wrgsbase %r8\n").expect("the task's base goes live right after the swap");
    assert!(code < exit.find("sysretq").unwrap() && code < exit.find("iretq").unwrap());
    assert!(!exit.contains("wrmsr"), "no MSR write on the way to ring 3");
}

/// The entry and trap frame builders capture the task's base from the
/// inactive slot (the value the entry swapgs parked there) on both paths.
#[test]
fn both_ring3_entries_capture_the_task_gs_base() {
    assert_eq!(USER_SRC.matches("(*r).gs_base = parked_gs_base();").count(), 2, "user_trap and from_syscall both capture it");
}

#[test]
fn init_user_leaves_the_kernel_gs_alone() {
    let body = between(USER_SRC, "pub fn init_user()", "pub fn set_single_step");
    assert!(body.contains("IA32_KERNEL_GS_BASE"), "init_user must set the inactive slot to the core's area");
    let without_kernel = body.replace("IA32_KERNEL_GS_BASE", "");
    assert!(!without_kernel.contains("IA32_GS_BASE"), "init_user never writes the kernel's live GS");
    assert!(!without_kernel.contains("swapgs, \"wrgsr"), "and never writes the live slot with a user value");
}

#[test]
fn only_bp_and_of_open_the_gates_to_ring_3() {
    for v in 0..32usize {
        let want: u8 = if v == 3 || v == 4 { 3 } else { 0 };
        assert_eq!(user::exception_gate_dpl(v), want, "vector {v}");
    }
}

/// The scheduler's six callee-saved registers and its stack pointer, as
/// `x86_task_enter` parks them in the frame tail: RSP 832, RBP 848, R12-R15
/// 856-880, RBX 888. RBX was missing until 14 Dec, so the SYSCALL exit
/// returned into `Task::resume` with the user's RBX and every program died
/// at its first system call.
const PARKED: [&str; 7] = ["832", "848", "856", "864", "872", "880", "888"];

#[test]
fn enter_parks_every_callee_saved_register_of_the_scheduler() {
    let enter = between(USER_SRC, "x86_task_enter:", "testb %sil");
    for slot in PARKED {
        assert!(enter.contains(&format!(", {slot}(%rdi)")), "x86_task_enter does not park offset {slot}");
    }
}

/// The SYSRET-or-IRETQ choice arrives in RSI, which the user's own RSI then
/// overwrites. Until 14 Dec the test came after that load, so the user's
/// RSI picked the return: a task resumed after a page fault went out by
/// SYSRET with RIP in its RCX and its R11 lost (chello's memset). Between
/// the test and the jump only MOVs may run: they leave the flags alone.
#[test]
fn enter_chooses_the_return_before_the_user_rsi_is_loaded() {
    let enter = between(USER_SRC, "x86_task_enter:", "sysretq");
    let test = enter.find("testb %sil, %sil").expect("x86_task_enter does not test the choice");
    let load = enter.find("movq  8(%rdi), %rsi").expect("x86_task_enter does not load the user's RSI");
    assert!(test < load, "the choice is tested after RSI holds the user's value");
    let jump = enter[test..].find("jz 1f").expect("no IRETQ branch") + test;
    for line in enter[test..jump].lines().skip(1) {
        let insn = line.trim();
        assert!(insn.is_empty() || insn.starts_with('#') || insn.starts_with("movq"), "{insn:?} between the test and the jump may change the flags");
    }
}

#[test]
fn both_returns_into_the_scheduler_restore_what_enter_parked() {
    let syscall_exit = between(USER_SRC, "call  x86_syscall_frame", ".globl x86_task_enter");
    let trap_exit = between(USER_SRC, "x86_user_trap_exit:", "\"#");
    for (name, exit) in [("SYSCALL exit", syscall_exit), ("ring-3 trap exit", trap_exit)] {
        for slot in PARKED {
            assert!(exit.contains(&format!("{slot}(%rdi), %")), "{name} does not restore offset {slot}");
        }
        assert!(exit.contains("ret"), "{name} does not return into the scheduler");
    }
}

/// A SYSCALL the adapter rewrote, as `from_syscall` leaves the frame: the
/// program's registers noted, then `x[0..6]` and RAX in the arm64 shape.
fn rewritten(nr: u64, args: [u64; 6], ret_at: u64, arm_nr: u64, arm: [u64; 6]) -> Regs {
    let mut r = Regs::new(0, 0);
    r.x[0..6].copy_from_slice(&args);
    r.x[8] = nr;
    r.pc = ret_at;
    r.note_syscall();
    r.x[0..6].copy_from_slice(&arm);
    r.x[8] = arm_nr;
    r
}

/// x86_64 returns every register but RAX, RCX and R11 from a system call.
/// musl's clone keeps the thread function in R9 across it; the rewrite for
/// clone leaves R9 zero, and until 14 Dec every new thread jumped to 0.
#[test]
fn a_finished_call_gives_the_program_its_argument_registers_back() {
    let args = [0x11, 0x7f80_0000_1000, 0x22, 0x33, 0x44, 0x5555_0000];
    let mut r = rewritten(56, args, 0x7f80_0000_2002, 220, [0x11, 0x7f80_0000_1000, 0x22, 0x44, 0x33, 0]);
    r.x[8] = 42; // the answer
    assert_eq!(user::finish_syscall(&mut r), None);
    assert_eq!(&r.x[0..6], &args);
    assert_eq!(r.x[8], 42, "the answer stays in RAX");
    assert_eq!(r.flags & user::FLAG_SYS_SAVED as u8, 0);
    // Once only: a second pass changes nothing.
    r.x[5] = 7;
    assert_eq!(user::finish_syscall(&mut r), None);
    assert_eq!(r.x[5], 7);
}

/// A call parked for a retry from user mode sits on its SYSCALL again; it
/// must carry the x86_64 number back, not the arm64 one, and it has no
/// answer for a fixup to reshape yet.
#[test]
fn a_rewound_call_runs_its_own_syscall_again() {
    let args = [3, 0x7f80_0000_3000, 64, 0, 0, 0];
    let mut r = rewritten(0, args, 0x7f80_0000_2002, 63, args);
    r.set_post([7, 0x7f80_0000_3000, 0x9000, 64]);
    r.pc -= user::SYSCALL_LEN;
    assert_eq!(user::finish_syscall(&mut r), None);
    assert_eq!(r.x[8], 0, "RAX is read(2) on x86_64 again");
    assert_eq!(&r.x[0..6], &args);
}

/// The fixup is the task's, not the core's: it comes back from the frame
/// it was registered on, decoded.
#[test]
fn the_answer_fixup_travels_with_the_task() {
    let mut r = rewritten(4, [0x7f80_0000_4000, 0x7f80_0000_5000, 0, 0, 0, 0], 0x7f80_0000_2002, 79, [!99, 0x7f80_0000_4000, 0x7f80_0000_5000, 0, 0, 0]);
    r.set_post([1, 0x7f80_0000_5000, 0, 0]);
    r.x[8] = 0;
    assert_eq!(user::finish_syscall(&mut r), Some(syscall_adapter::Post::Stat { buf: 0x7f80_0000_5000 }));
}

/// rt_sigreturn restores the interrupted state whole: nothing of its own
/// call may be put back over it, and SYSRET would lose RCX and R11.
#[test]
fn sigreturn_keeps_the_state_it_restored() {
    let mut r = rewritten(15, [0; 6], 0x7f80_0000_2002, 139, [0; 6]);
    r.flags |= user::FLAG_FROM_SYSCALL as u8;
    r.x[0] = 0xdead;
    r.x86_after_sigreturn();
    assert_eq!(user::finish_syscall(&mut r), None);
    assert_eq!(r.x[0], 0xdead);
    assert_eq!(r.flags & user::FLAG_FROM_SYSCALL as u8, 0);
}
