use alloc::{string::String, vec::Vec};
use super::gdt;
use super::idt;
use core::mem::{offset_of, size_of};

// Segments.

#[test]
fn the_four_code_and_data_descriptors_are_the_canonical_words() {
    assert_eq!(gdt::code64(0), 0x00AF_9A00_0000_FFFF);
    assert_eq!(gdt::data64(0), 0x00CF_9200_0000_FFFF);
    assert_eq!(gdt::data64(3), 0x00CF_F200_0000_FFFF);
    assert_eq!(gdt::code64(3), 0x00AF_FA00_0000_FFFF);

    // The whole table, with a zero TSS pair: slots 0 and 3 null, the rest in
    // the order SYSCALL and SYSRET need, the TSS pair at 6 and 7.
    let g = gdt::gdt_entries([0, 0]);
    assert_eq!(g[0], 0);
    assert_eq!(g[1], 0x00AF_9A00_0000_FFFF);
    assert_eq!(g[2], 0x00CF_9200_0000_FFFF);
    assert_eq!(g[3], 0, "the null slot STAR bases user selectors on");
    assert_eq!(g[4], 0x00CF_F200_0000_FFFF);
    assert_eq!(g[5], 0x00AF_FA00_0000_FFFF);
    assert_eq!((gdt::SEL_KCODE / 8, gdt::SEL_UDATA / 8, gdt::SEL_UCODE / 8, gdt::SEL_TSS / 8), (1, 4, 5, 6));
}

#[test]
fn star_sends_syscall_to_kernel_code_and_sysret_past_a_null_slot() {
    assert_eq!(gdt::IA32_STAR, 0x0018_0008_0000_0000, "SYSRET base in 63:48, SYSCALL CS in 47:32");
    assert_eq!(gdt::IA32_STAR >> 32 & 0xFFFF, gdt::SEL_KCODE as u64, "SYSCALL loads CS from 47:32");
    assert_eq!(gdt::IA32_STAR >> 48, gdt::SEL_USER_BASE as u64);
    // SYSRET computes SS = base + 8 and CS = base + 0x10 | 3, and both must
    // name real descriptors of the right kind and privilege.
    let ss = (gdt::IA32_STAR >> 48) + 8;
    let cs = (gdt::IA32_STAR >> 48) + 0x10 + 3;
    assert_eq!(ss, gdt::SEL_UDATA as u64);
    assert_eq!(cs, gdt::SEL_UCODE as u64 + 3);
    let g = gdt::gdt_entries([0, 0]);
    assert_eq!(g[(ss / 8) as usize] & 0x6000_0000_0000, 0x6000_0000_0000, "user data is DPL 3");
    assert_eq!(g[(cs / 8) as usize] & 0x6000_0000_0000, 0x6000_0000_0000, "user code is DPL 3");
    assert_eq!(g[(cs / 8) as usize] >> 53 & 1, 1, "and 64-bit, so SYSRET lands in long mode");
}

// TSS.

#[test]
fn tss_fields_sit_where_the_sdm_puts_them() {
    assert_eq!(size_of::<gdt::Tss>(), 104);
    assert_eq!(gdt::TSS_SIZE, 104);
    assert_eq!(offset_of!(gdt::Tss, rsp0), 4);
    assert_eq!(offset_of!(gdt::Tss, rsp1), 12);
    assert_eq!(offset_of!(gdt::Tss, rsp2), 20);
    assert_eq!(offset_of!(gdt::Tss, ist1), 36);
    assert_eq!(offset_of!(gdt::Tss, ist2), 44);
    assert_eq!(offset_of!(gdt::Tss, ist3), 52);
    assert_eq!(offset_of!(gdt::Tss, ist7), 84);
    assert_eq!(offset_of!(gdt::Tss, iomap_base), 102, "SDM 7.2.1: the I/O map base is the last field, at 102");
}

#[test]
fn a_new_tss_names_its_stacks_and_no_io_bitmap() {
    // Read the struct as the bytes the core will see: a reference into a
    // packed struct is unaligned, so field access by reference is out.
    let t = gdt::Tss::new(0x8100_f000, [0x8100_e000, 0x8100_d000, 0x8100_c000]);
    let bytes: [u8; 104] = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(t).cast()) };
    let word = |o: usize| u64::from_le_bytes(bytes[o..o + 8].try_into().unwrap());
    let dword = |o: usize| u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
    assert_eq!(word(4), 0x8100_f000, "rsp0");
    assert_eq!(word(36), 0x8100_e000, "ist1");
    assert_eq!(word(44), 0x8100_d000, "ist2");
    assert_eq!(word(52), 0x8100_c000, "ist3");
    assert_eq!(u16::from_le_bytes(bytes[102..104].try_into().unwrap()), gdt::TSS_SIZE as u16, "iomap_base is one past the segment");
    assert_eq!(word(12), 0, "rsp1 stays empty");
    assert_eq!(word(84), 0, "the unused IST slots stay empty");
    assert_eq!(dword(0), 0, "the reserved dword");
    assert_eq!(word(92), 0, "reserved 92:99 - above the last IST slot");
    assert_eq!(u16::from_le_bytes(bytes[100..102].try_into().unwrap()), 0, "reserved 100:101");
}

#[test]
fn the_tss_descriptor_scatters_its_base_around_the_access_byte() {
    // A base that puts a different digit in every field: 0x1_2345_6789.
    let base = 0x1_2345_6789u64;
    let [lo, hi] = gdt::tss_desc(base);
    assert_eq!(lo & 0xFFFF, 103, "limit 15:0");
    assert_eq!((lo >> 16) & 0xFFFF, 0x6789, "base 15:0");
    assert_eq!((lo >> 32) & 0xFF, 0x45, "base 23:16");
    assert_eq!((lo >> 40) & 0xFF, 0x89, "present, privilege 0, type 9");
    assert_eq!((lo >> 48) & 0xF, 0, "limit 19:16 - a 104-byte segment needs none");
    assert_eq!((lo >> 52) & 0xF, 0, "the reserved nibble");
    assert_eq!((lo >> 56) & 0xFF, 0x23, "base 31:24");
    assert_eq!(hi, 1, "base 63:32");
    assert_eq!(gdt::TSS_LIMIT, 103);

    // Low-4GiB base too, the common case: everything above 24 bits clear.
    let [lo, hi] = gdt::tss_desc(0x00a0_0000);
    assert_eq!(lo & 0xFFFF, 103);
    assert_eq!((lo >> 16) & 0xFFFF, 0);
    assert_eq!((lo >> 32) & 0xFF, 0xa0, "base 23:16 of 0xa00000 is 0xa0");
    assert_eq!((lo >> 56) & 0xFF, 0);
    assert_eq!(hi, 0);
}

#[test]
fn the_per_core_struct_holds_tss_then_gdt_at_fixed_offsets() {
    assert_eq!(offset_of!(gdt::GdtTss, tss), gdt::GDTTSS_TSS);
    assert_eq!(offset_of!(gdt::GdtTss, gdt), gdt::GDTTSS_GDT);
    assert_eq!(offset_of!(gdt::GdtTss, gdt) % 16, 0, "lgdt and lidt like their tables aligned");
    assert_eq!(size_of::<gdt::GdtTss>() % 16, 0, "so an array of them stays aligned");
    assert!(gdt::GDTTSS_GDT >= gdt::TSS_SIZE, "the GDT starts after the whole TSS");

    // And a new one points its descriptor at the GDT's own slot: pass the
    // address the block will have, which is what the kernel does with a
    // static. The fields are read by copy, not by reference, because the
    // block is packed.
    let g = gdt::GdtTss::new(0x9000_0000, 0x1000, [1, 2, 3]);
    assert_eq!(&g.gdt.entries[6..8], &gdt::tss_desc(0x9000_0000)[..], "the descriptor names the address it was built for");
    let tss: [u8; 104] = unsafe { core::ptr::read_unaligned(core::ptr::addr_of!(g.tss).cast()) };
    assert_eq!(u64::from_le_bytes(tss[4..12].try_into().unwrap()), 0x1000, "rsp0");
    assert_eq!(u64::from_le_bytes(tss[36..44].try_into().unwrap()), 1, "ist1");
    let zeroed = gdt::GdtTss::new(0, 0, [0; 3]);
    assert_eq!(&zeroed.gdt.entries[0..6], &gdt::gdt_entries(gdt::tss_desc(0))[0..6]);
}

// The per-core area.

#[test]
fn the_per_core_area_has_the_offsets_the_entry_asm_assumes() {
    assert_eq!(offset_of!(gdt::PerCore, self_ptr), gdt::PERCORE_SELF);
    assert_eq!(offset_of!(gdt::PerCore, core), gdt::PERCORE_CORE);
    assert_eq!(offset_of!(gdt::PerCore, stack_top), gdt::PERCORE_STACK);
    assert_eq!(offset_of!(gdt::PerCore, syscall_rsp), gdt::PERCORE_SCRATCH);
    assert_eq!(offset_of!(gdt::PerCore, task), gdt::PERCORE_TASK);
    assert_eq!(gdt::PERCORE_SIZE, 64, "one cache line");
    assert_eq!(gdt::MAX_CORES, 64, "one bit of the shootdown masks");
}

// IDT gates.

#[test]
fn an_interrupt_gate_splits_its_handler_three_ways() {
    let h = 0x0000_1234_5678_9ab0u64;
    let g = idt::gate(h, gdt::SEL_KCODE, idt::IST_NMI, idt::DPL_KERNEL);
    assert_eq!(g.offset_lo, 0x9ab0);
    assert_eq!(g.offset_mid, 0x5678);
    assert_eq!(g.offset_hi, 0x1234);
    assert_eq!(g.selector, 0x08);
    assert_eq!(g.ist, 2);
    assert_eq!(g.type_attr, 0x8E, "present, privilege 0, type E: 64-bit interrupt gate");
    assert_eq!(g.reserved, 0);
    assert_eq!(size_of::<idt::Gate>(), 16);

    // A handler with a full 64-bit offset keeps its top bits, and a user
    // gate (only ever for a deliberate int N) says privilege 3.
    let g = idt::gate(0xffff_ffff_ffff_ff00, gdt::SEL_KCODE, 0, idt::DPL_USER);
    assert_eq!((g.offset_lo, g.offset_mid, g.offset_hi), (0xff00, 0xffff, 0xffff_ffff));
    assert_eq!(g.type_attr, 0xEE);
    assert_eq!(g.ist, 0, "zero IST stays on the interrupted stack");

    // The table is 256 gates and empty() really is empty.
    assert_eq!(size_of::<idt::Idt>(), 4096);
    assert_eq!(idt::Idt::LIMIT, 4095);
    let idt_table = idt::Idt::empty();
    assert!(idt_table.gates.iter().all(|g| *g == idt::GATE_ABSENT));
}

#[test]
fn the_vectors_are_what_the_names_say() {
    assert_eq!((idt::EXC_DE, idt::EXC_DB, idt::EXC_NMI, idt::EXC_BP), (0, 1, 2, 3));
    assert_eq!((idt::EXC_DF, idt::EXC_TS, idt::EXC_NP, idt::EXC_SS), (8, 10, 11, 12));
    assert_eq!((idt::EXC_GP, idt::EXC_PF, idt::EXC_AC, idt::EXC_MC), (13, 14, 17, 18));
    assert_eq!((idt::FIRST_DEVICE, idt::SPURIOUS), (32, 0xFF));
    assert_eq!(idt::IST_DF, 1);
    assert_eq!(idt::IST_NMI, 2);
    assert_eq!(idt::IST_MC, 3);
    for v in 0..32 {
        assert_eq!(idt::has_error_code(v), matches!(v, 8 | 10 | 11 | 12 | 13 | 14 | 17 | 21 | 29 | 30), "vector {v}");
    }
    for v in 32..256 {
        assert!(!idt::has_error_code(v), "device vectors bring no error code");
    }
}

// The trap frame and the entry that builds it.

/// The frame is the stack, so the field list, the stub's push list and the
/// offsets must all be the same list in the same order.
const FRAME_FIELDS: [(&str, usize); 22] = [
    ("rax", 0),
    ("rbx", 8),
    ("rcx", 16),
    ("rdx", 24),
    ("rsi", 32),
    ("rdi", 40),
    ("rbp", 48),
    ("r8", 56),
    ("r9", 64),
    ("r10", 72),
    ("r11", 80),
    ("r12", 88),
    ("r13", 96),
    ("r14", 104),
    ("r15", 112),
    ("vector", 120),
    ("error", 128),
    ("rip", 136),
    ("cs", 144),
    ("rflags", 152),
    ("rsp", 160),
    ("ss", 168),
];

#[test]
fn the_trap_frame_is_the_stack_it_describes() {
    assert_eq!(size_of::<idt::TrapFrame>(), 176);
    assert_eq!(idt::TRAPFRAME_SIZE, 176);
    assert_eq!(idt::TRAPFRAME_WORDS, 22);
    assert_eq!(offset_of!(idt::TrapFrame, rax), 0);
    assert_eq!(offset_of!(idt::TrapFrame, r15), 112);
    assert_eq!(offset_of!(idt::TrapFrame, vector), 120);
    assert_eq!(offset_of!(idt::TrapFrame, error), 128);
    assert_eq!(offset_of!(idt::TrapFrame, rip), 136);
    assert_eq!(offset_of!(idt::TrapFrame, cs), 144);
    assert_eq!(offset_of!(idt::TrapFrame, rflags), 152);
    assert_eq!(offset_of!(idt::TrapFrame, rsp), 160);
    assert_eq!(offset_of!(idt::TrapFrame, ss), 168);
}

/// The registers between the swapgs guard and the frame-pointer move.
fn pushes_between(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_block = false;
    for line in text.lines() {
        let line = line.trim();
        if line == "swapgs" {
            in_block = true;
            continue;
        }
        if in_block {
            if line.starts_with("movq %rsp, %rdi") {
                break;
            }
            if let Some(rest) = line.strip_prefix("pushq %") {
                out.push(rest.to_string());
            }
        }
    }
    out
}

fn pops_before_iret(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_block = false;
    for line in text.lines() {
        let line = line.trim();
        if line == "movq %rbx, %rsp" {
            in_block = true;
            continue;
        }
        if in_block {
            if line.starts_with("testq") {
                break;
            }
            if let Some(rest) = line.strip_prefix("popq %") {
                out.push(rest.to_string());
            }
        }
    }
    out
}

#[test]
fn the_stub_pushes_the_frame_in_the_order_the_struct_lays_it_out() {
    let text = idt::TRAP_ASM;
    let pushed = pushes_between(text);
    let regs: Vec<&str> = FRAME_FIELDS[..15].iter().map(|f| f.0).collect();
    // The first push lands at the top of the frame: r15's offset is the
    // greatest of the registers, so the push list runs backwards down it.
    assert_eq!(pushed, regs.iter().rev().copied().collect::<Vec<_>>(), "push order against the field order");
    assert_eq!(pops_before_iret(text), regs, "pops unwind in the other direction");

    // The two words under the registers, and the five the processor left,
    // make the offsets the stub's own constants use.
    assert_eq!(FRAME_FIELDS[15].1, 15 * 8, "vector sits where 15 pushes put it");
    assert_eq!(FRAME_FIELDS[17].1, 17 * 8, "and the processor's rip above that");

    // The stub reads CS at 24(%rsp) with only vector and error pushed, and
    // again at the same place after the pops: both agree with the table.
    assert_eq!(FRAME_FIELDS[18].1 - FRAME_FIELDS[16].1, 16, "cs is 24 bytes above the vector");
    let guard = "    testq $3, 24(%rsp)";
    // Two in the common stub (in and out); the IST stub's fallback reads CS
    // at 144(%rsp) because all fifteen registers are saved by then. The IST
    // stub's own discipline compares GS_BASE with the interrupted core's
    // recorded area instead, because a task may run with its own GS base
    // live (CR4.FSGSBASE) and CS cannot tell a swapgs window from ring 0.
    assert_eq!(text.matches(guard).count(), 2, "one guard in the common stub in and out");
    assert_eq!(text.matches("    testq $3, 144(%rsp)").count(), 1, "one guard in the IST fallback");
    assert!(text.contains("    swapgs"));
    assert!(text.contains("    addq $16, %rsp\n    iretq"), "vector and error are dropped for iretq");
    assert!(text.contains("    andq $-16, %rsp\n    call x86_trap"), "the call is 16-byte aligned");
    assert!(text.contains("    movq %rsp, %rbx") && text.contains("    movq %rbx, %rsp"), "the true frame pointer rides in Rbx");
}

#[test]
fn the_stub_text_skips_the_dummy_push_for_exactly_the_ten_error_vectors() {
    let text = idt::TRAP_ASM;
    // Pull the mask out of the .if line and check it against the Rust
    // constant, then run the parsed condition for all 256 vectors.
    let line = text.lines().find(|l| l.trim().starts_with(".if (")).expect("the stub macro has a condition");
    let hex = line.split("0x").nth(1).expect("a hex mask in the condition").split(|c: char| !c.is_ascii_hexdigit()).next().expect("hex digits");
    let mask = u64::from_str_radix(hex, 16).expect("the mask parses");
    assert_eq!(mask as u32, idt::ERROR_CODE, "the text and the constant agree");
    assert_eq!(mask as u32, 0x6022_7D00);
    assert!(line.contains("\\vec >= 32"), "everything from 32 up pushes a dummy");

    let mut dummy_pushed = 0;
    for v in 0..256usize {
        let err = (v < 32) && (mask >> v) & 1 != 0;
        // The condition as written: >= 32 pushes, else bit 0 of the mask pushes.
        let cond = (v >= 32) || ((((mask >> (v & 31)) & 1) as u32) == 0);
        assert_eq!(cond, !err, "vector {v}");
        assert_eq!(err, idt::has_error_code(v));
        dummy_pushed += cond as u32;
    }
    assert_eq!(dummy_pushed, 246, "256 minus the ten");

    // The push the condition guards, and the one that always follows.
    let macro_body = &text[text.find(".macro STUB").expect("the stub macro")..text.find(".endm").expect("its end")];
    assert!(macro_body.contains("x86_stub_\\vec:"));
    assert!(macro_body.contains("    pushq $0"));
    assert!(macro_body.contains("    pushq $\\vec"));
    // One of the two entries, chosen by the vector: the IST set (#DB, NMI,
    // #DF, #MC) enters the GS-comparing stub, everything else the
    // plain RPL-testing one.
    assert!(macro_body.contains("jmp x86_ist_trap_common"));
    assert!(macro_body.contains("jmp x86_trap_common"));
}

/// The IST set is exactly #DB, NMI, #DF and #MC: the vectors that can land
/// in a swapgs window. Every other stub must keep the plain RPL test.
#[test]
fn the_ist_stub_serves_exactly_the_generated_vectors_that_need_it() {
    let text = idt::TRAP_ASM;
    let cond = text.lines().find(|l| l.trim_start().starts_with(".if (\\vec ==")).expect("the IST .if line");
    let set: Vec<u32> = cond
        .split("\\vec ==")
        .skip(1)
        .map(|n| n.trim_start().split(|c: char| !c.is_ascii_digit()).next().unwrap().parse::<u32>().unwrap())
        .collect();
    assert_eq!(set, [1, 2, 8, 18]);
    assert_eq!(set, [idt::EXC_DB, idt::EXC_NMI, idt::EXC_DF, idt::EXC_MC].map(|v| v as u32));
    assert!(text.contains("    jmp x86_ist_trap_common"));
    assert!(text.contains("    jmp x86_trap_common"));
}

/// The IST stub saves all fifteen registers before it touches any of them
/// (the frame must carry the interrupted values back), compares GS_BASE
/// with the interrupted core's recorded area without touching %gs, and
/// pairs its exit swapgs with a flag word it pushes above the frame: a
/// nested vector of the set on another stack carries its own word, so the
/// outer one's record cannot be clobbered the way a per-core word could.
#[test]
fn the_ist_stub_compares_gs_base_with_the_core_base_and_flags_below_the_frame() {
    let text = idt::TRAP_ASM;
    let start = text.find("x86_ist_trap_common:").expect("no IST common entry");
    let end = text[start..].find(".macro STUB").map(|o| start + o).expect("no end of the IST stub");
    let ist = &text[start..end];
    // Nothing is clobbered before it is saved: the 15 pushes precede the
    // first clobbering instruction.
    let first_push = ist.find("    pushq %r15").expect("no frame save");
    let first_clobber = ist.find("    xorl %eax, %eax").expect("no flag init");
    assert!(first_push < first_clobber, "the compare runs only after all fifteen registers are saved");
    assert_eq!(ist[..first_push].matches("    pushq").count(), 0, "nothing is pushed above the frame save");
    assert_eq!(ist[first_push..first_clobber].matches("    pushq").count(), 15, "all fifteen registers");
    assert!(ist.contains("movl $0xC0000101, %ecx"), "the compare reads IA32_GS_BASE");
    assert!(ist.contains("rdmsr"), "through rdmsr");
    assert!(ist.contains("X86_PERCORE_BASES(%rip)"), "against the per-core base table");
    assert!(ist.contains(".byte 0xF3, 0x0F, 0xC7, 0xF8"), "with RDPID EMITTED BY HAND: F3 0F C7 /7, reg field 111 (rdpid rax)");
    assert!(ist.contains("cmpq %rax, %r10"), "the GS base (R10) is compared with the core's entry");
    assert!(ist.contains("    xorl %eax, %eax"), "the flag starts at zero (no entry swap)");
    assert!(ist.contains("    movl $1, %eax"), "and is one when the entry swapped");
    assert!(!ist.contains("jmp x86_trap_common"), "the IST stub never falls into the RPL-only path");
    // The flag word is pushed below the frame after the compare; RBX keeps
    // the frame base across the call (callee-saved) and the epilogue reads
    // the flag at -8(%rsp) before the pops restore the interrupted values.
    let flag_push = ist[first_clobber..].find("    pushq %rax\n    leaq  8(%rsp), %rbx").expect("no flag word below the frame");
    assert!(flag_push + first_clobber > first_push + 15 * 8, "the flag goes below the saved frame");
    assert!(ist.contains("    movq  %rbx, %rsp\n    cmpq  $0, -8(%rsp)\n    je 4f\n    swapgs\n4:  popq  %rax"), "the pop-back tests the word, swaps when set, then pops the frame");
    assert!(ist.contains("    addq  $16, %rsp\n    iretq"), "vector and error dropped for iretq");
    assert!(ist.contains("    leaq  8(%rsp), %rbx"), "RBX names the frame base (one word past the flag) for x86_user_trap_exit and the pop-back");
}

/// The no-RDPID fallback: without RDPID the stub tests CS's RPL exactly as
/// the common stub does, swapping in on RPL 3 and recording the flag the same
/// way so the exit is shared.
#[test]
fn the_ist_fallback_tests_the_rpl_only_when_rdpid_is_absent() {
    let text = idt::TRAP_ASM;
    let start = text.find("x86_ist_trap_common:").unwrap();
    let ist = &text[start..start + text[start..].find(".macro STUB").unwrap()];
    let disc = ist.find("cmpb $0, X86_IST_DISC(%rip)").expect("no discipline gate");
    let rpl = ist.find("    testq $3, 144(%rsp)").expect("no RPL fallback");
    assert!(disc < rpl, "the RPL test runs only on the no-RDPID branch");
    assert!(ist[disc..rpl].contains("je 5f"), "the gate enters the compare when armed");
    // 144(%rsp) is CS: at the guard point rsp is the frame base (the fifteen
    // registers are saved, rax first), and TrapFrame puts cs at 144.
    assert_eq!(FRAME_FIELDS[18].1, 144, "cs at frame+144");
}

#[test]
fn the_text_defines_one_stub_per_vector_and_one_table_entry_per_stub() {
    let text = idt::TRAP_ASM;
    let want: Vec<u32> = (0..256).collect();
    let lists: Vec<Vec<u32>> = text
        .lines()
        .filter(|l| l.starts_with(".irp v,"))
        .map(|l| l[".irp v,".len()..].split(',').map(|n| n.trim().parse::<u32>().expect("a vector number")).collect())
        .collect();
    assert_eq!(lists.len(), 2, "one .irp for the stubs, one for the table");
    for list in &lists {
        assert_eq!(*list, want, "every vector, once, in order");
    }
    assert_eq!(text.matches("STUB \\v").count(), 1, "the list drives the macro once");
    assert_eq!(text.matches(".quad x86_stub_\\v").count(), 1);
    assert!(text.contains(".globl x86_trap_common"));
    assert!(text.contains(".globl x86_stub_table"));
}

#[test]
fn the_idt_writes_gates_that_name_the_stubs() {
    let mut table = idt::Idt::empty();
    // A page fault handler on the double-fault IST, kernel privilege, from
    // an address with bits in all three pieces of the split.
    table.set(14, 0x1234_5678_9ABC_DEF0, idt::IST_DF, idt::DPL_KERNEL);
    let g = table.gates[14];
    assert_eq!((g.offset_lo, g.offset_mid, g.offset_hi), (0xDEF0, 0x9ABC, 0x1234_5678), "lo 15:0, mid 31:16, hi 63:32");
    // set() leaves the other slots alone.
    assert_eq!(table.gates[13], idt::GATE_ABSENT);
    assert_eq!(g.selector, idt::KCODE);
    assert_eq!(g.ist, idt::IST_DF);
    assert_eq!(g.type_attr, 0x8E);
}

#[test]
fn gate_and_selector_constants_agree_across_the_two_files() {
    assert_eq!(idt::KCODE, gdt::SEL_KCODE);
    assert_eq!(idt::DPL_KERNEL, 0);
    assert_eq!(idt::DPL_USER, 3);
    assert_eq!(idt::gate_attr(0), 0x8E);
    assert_eq!(idt::gate_attr(3), 0xEE);
    assert_eq!(gdt::SEL_TSS, 0x30, "ltr wants this exact selector");
}
