// The interrupt descriptor table and the trap entry every vector shares.
//
// One IDT for all cores: its gates name only code and a privilege level, so
// every core can take its entries from the same 4 KiB of gates. What is
// per-core - the stacks the TSS switches to and the area the entry finds
// through GS - belongs to gdt.rs.
//
// Every vector 0..255 has its own stub, and every stub ends at one common
// entry. The stub makes the frame look the same however the processor
// arrived: the ten vectors that push an error code keep it, the rest push a
// zero in its place, and then all push their own number. From there one
// piece of code swaps GS if it came from user mode, saves the general
// registers in the order the TrapFrame below names, and calls the kernel's
// x86_trap with a pointer to the frame. It runs on the interrupted kernel
// stack unless the TSS named an IST stack for this fault, which is why a
// double fault, an NMI and a machine check get their own: #DF at the top of
// a full stack, and an NMI at the top of an NMI, would otherwise overwrite
// what they came to report.
//
// The kernel side is `x86_trap`, which the kernel writes: it runs with the
// interrupted state intact in the frame, and returning from it resumes
// exactly what was interrupted.

/// The first vector a device may use: 0..32 belong to the processor.
pub const FIRST_DEVICE: usize = 32;
/// The vector a spurious interrupt may arrive on: an edge that went away
/// before the IRR bit was set. It must be acknowledged like any other.
pub const SPURIOUS: usize = 0xFF;

// Exceptions, by their short SDM names.
pub const EXC_DE: usize = 0; // divide error
pub const EXC_DB: usize = 1; // debug
pub const EXC_NMI: usize = 2; // non-maskable interrupt
pub const EXC_BP: usize = 3; // breakpoint
pub const EXC_OF: usize = 4; // overflow
pub const EXC_BR: usize = 5; // bound range exceeded
pub const EXC_UD: usize = 6; // invalid opcode
pub const EXC_NM: usize = 7; // device not available
pub const EXC_DF: usize = 8; // double fault
pub const EXC_TS: usize = 10; // invalid TSS
pub const EXC_NP: usize = 11; // segment not present
pub const EXC_SS: usize = 12; // stack segment
pub const EXC_GP: usize = 13; // general protection
pub const EXC_PF: usize = 14; // page fault
pub const EXC_MF: usize = 16; // x87 floating-point
pub const EXC_AC: usize = 17; // alignment check
pub const EXC_MC: usize = 18; // machine check
pub const EXC_XM: usize = 19; // SIMD floating-point
pub const EXC_VE: usize = 20; // virtualisation
pub const EXC_CP: usize = 21; // control protection
pub const EXC_VC: usize = 29; // VMM communication (AMD)
pub const EXC_SX: usize = 30; // security exception (AMD)

use core::sync::atomic::{AtomicU8, AtomicU64};

/// Where each core's per-core area lives, indexed by the core number
/// IA32_TSC_AUX carries (ap::init_core writes the pair together). The IST
/// stub (#DB, NMI, #DF, #MC) compares GS_BASE with the interrupted
/// core's entry to tell a kernel arrival (or a task that never wrote its
/// own base) from one that arrived with a task GS live, and an
/// RDPID-indexed plain array finds the base with no GS-relative access -
/// which is the whole point: GS is exactly what the entry cannot trust
/// inside the swapgs windows. Written once per core, before it can take an
/// IST vector with a task GS live.
///
/// The width is `ap::MAX_CORES`; the constant lives here because the host
/// test build includes this file without the module tree, and every kernel
/// build ties the two together with the assert in ap.rs beside the store.
pub const IST_CORES: usize = 4;

#[unsafe(no_mangle)]
pub static X86_PERCORE_BASES: [AtomicU64; IST_CORES] = [const { AtomicU64::new(0) }; IST_CORES];

/// The IST stub's compare discipline is armed once RDPID exists:
/// IA32_TSC_AUX is only then written, so the array above is only then
/// indexed by anything. Without it the stub falls back to the RPL test.
#[unsafe(no_mangle)]
pub static X86_IST_DISC: AtomicU8 = AtomicU8::new(0);

/// Bit per vector that pushes its own error code, so the stub pushes no
/// dummy for it: 8, 10, 11, 12, 13, 14, 17, 21, 29, 30. The trap assembler
/// text reads the same number from its own text; a test ties the two.
pub const ERROR_CODE: u32 =
    (1 << EXC_DF) | (1 << EXC_TS) | (1 << EXC_NP) | (1 << EXC_SS) | (1 << EXC_GP) | (1 << EXC_PF) | (1 << EXC_AC) | (1 << EXC_CP) | (1 << EXC_VC) | (1 << EXC_SX);

/// Does this vector bring its own error code?
pub const fn has_error_code(vector: usize) -> bool {
    vector < 32 && (ERROR_CODE >> vector) & 1 != 0
}

// IST slots in use. The number is what goes in a gate's IST field and which
/// TSS slot names the stack; the kernel owns the stacks themselves.
pub const IST_DF: u8 = 1; // double fault
pub const IST_NMI: u8 = 2; // non-maskable
pub const IST_MC: u8 = 3; // machine check

/// Privilege levels an interrupt gate may admit.
pub const DPL_KERNEL: u8 = 0;
pub const DPL_USER: u8 = 3;

/// The kernel code selector, named here too so this file stands alone.
pub const KCODE: u16 = 0x08;

/// One 16-byte interrupt gate. The offset is split the way the SDM splits
/// it - low 16, next 16, top 32 - so a flat address in fits; the type and
/// attributes byte holds the gate type 0xE (64-bit interrupt gate, which
/// masks interrupts on entry), the privilege and the present bit.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Gate {
    pub offset_lo: u16,
    pub selector: u16,
    pub ist: u8,
    pub type_attr: u8,
    pub offset_mid: u16,
    pub offset_hi: u32,
    pub reserved: u32,
}

/// The type and attributes of an interrupt gate: present, at `dpl`, type 0xE.
pub const fn gate_attr(dpl: u8) -> u8 {
    0x80 | ((dpl & 3) << 5) | 0xE
}

/// An interrupt gate for `handler` on the kernel code selector, entering on
/// `ist` (0: stay on the interrupted stack) and reachable at `dpl`.
pub const fn gate(handler: u64, selector: u16, ist: u8, dpl: u8) -> Gate {
    Gate {
        offset_lo: handler as u16,
        selector,
        ist,
        type_attr: gate_attr(dpl),
        offset_mid: (handler >> 16) as u16,
        offset_hi: (handler >> 32) as u32,
        reserved: 0,
    }
}

/// An absent gate: not present, pointing nowhere. Needed as a constant
/// because `Gate::default` is not a const fn.
pub const GATE_ABSENT: Gate = Gate {
    offset_lo: 0,
    selector: 0,
    ist: 0,
    type_attr: 0,
    offset_mid: 0,
    offset_hi: 0,
    reserved: 0,
};

/// The table: 256 gates, loaded by lidt and shared by every core.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct Idt {
    pub gates: [Gate; 256],
}

impl Idt {
    /// Every gate not present: a vector with no gate faults the way the
    /// processor says it should.
    pub const fn empty() -> Self {
        Idt { gates: [GATE_ABSENT; 256] }
    }

    /// Point `vector` at `handler`, entering on `ist` from `dpl`.
    pub fn set(&mut self, vector: usize, handler: u64, ist: u8, dpl: u8) {
        self.gates[vector] = gate(handler, KCODE, ist, dpl);
    }

    /// Point `vector` at the stub this file generated for it.
    #[cfg(target_arch = "x86_64")]
    pub fn set_stub(&mut self, vector: usize, ist: u8) {
        self.set(vector, stub(vector), ist, DPL_KERNEL);
    }

    /// The limit for lidt.
    pub const LIMIT: u16 = (core::mem::size_of::<Idt>() - 1) as u16;

    /// Load this table on this core. One table for all cores: call once and
    /// let the others start, or start them first and load it on every one.
    ///
    /// # Safety
    /// The table must stay at this address, with its handlers and IST stacks
    /// valid, for as long as interrupts can arrive.
    #[cfg(target_arch = "x86_64")]
    pub unsafe fn load(&'static self) {
        let dp = DtPointer {
            limit: Self::LIMIT,
            base: core::ptr::addr_of!(self.gates) as u64,
        };
        unsafe {
            core::arch::asm!("lidt [{}]", in(reg) &dp, options(preserves_flags));
        }
    }

    /// Nothing to load off Intel.
    #[cfg(not(target_arch = "x86_64"))]
    pub unsafe fn load(&'static self) {}
}

/// The operand of lidt: the limit and the base of the table, packed the
/// 10 bytes the instruction reads.
#[repr(C, packed(2))]
pub struct DtPointer {
    pub limit: u16,
    pub base: u64,
}

/// The state one trap entry leaves for the kernel, and restores from it:
/// exactly what is on the stack from the frame pointer up. The general
/// registers are in the order the stub pushes them - rax first, so it ends
/// up lowest, r15 last - then the two words the stub added, then the five
/// the processor pushed on the interrupt itself. 22 words, 176 bytes; a
/// fault that came from user mode has all of it valid, a kernel fault has
/// rsp and ss below the privilege change and must not be read.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TrapFrame {
    /// 0.
    pub rax: u64,
    /// 8.
    pub rbx: u64,
    /// 16.
    pub rcx: u64,
    /// 24.
    pub rdx: u64,
    /// 32.
    pub rsi: u64,
    /// 40.
    pub rdi: u64,
    /// 48.
    pub rbp: u64,
    /// 56.
    pub r8: u64,
    /// 64.
    pub r9: u64,
    /// 72.
    pub r10: u64,
    /// 80.
    pub r11: u64,
    /// 88.
    pub r12: u64,
    /// 96.
    pub r13: u64,
    /// 104.
    pub r14: u64,
    /// 112.
    pub r15: u64,
    /// 120: the vector number the stub pushed.
    pub vector: u64,
    /// 128: the error code, or 0 for the vectors that push none.
    pub error: u64,
    /// 136.
    pub rip: u64,
    /// 144: its bit 1 and 0 tell the entry who to return to.
    pub cs: u64,
    /// 152.
    pub rflags: u64,
    /// 160: the stack to return to.
    pub rsp: u64,
    /// 168: valid only across a privilege change.
    pub ss: u64,
}

/// Words, and bytes.
pub const TRAPFRAME_WORDS: usize = core::mem::size_of::<TrapFrame>() / 8;
pub const TRAPFRAME_SIZE: usize = core::mem::size_of::<TrapFrame>();

/// The trap entry, as assembler text: 256 stubs, the common code they all
/// jump to, and a table of the stub addresses for filling the IDT. Written
/// once and used twice over: the global_asm below assembles it on Intel, and
/// the host tests read this same constant as text.
///
/// The macro makes one stub per vector. A vector that brings its own error
/// code pushes only its number; the rest push a zero word first, so the
/// common code can treat every arrival the same. The common code tests the
/// return CS the processor left on the stack - if its RPL is 3 it came from
/// user mode and must swapgs before it touches the kernel's GS and for the
/// same reason must swap again before it returns - saves the registers in
/// the order TrapFrame names, and calls x86_trap. The stack for the call is
/// rounded down to 16 bytes with the true pointer kept in Rbx, which the
/// frame has already saved, so the frame and the ABI are both kept.
macro_rules! trap_asm {
    ($lit:literal) => {
        /// The trap entry as assembler text, exposed so the host tests can
        /// read what gets assembled: 256 stubs, the common entry, the stub
        /// address table. The one copy of the text is this literal; the
        /// constant and the global_asm below both come from it.
        pub const TRAP_ASM: &str = $lit;
        #[cfg(target_arch = "x86_64")]
        core::arch::global_asm!($lit, options(att_syntax));
    };
}

trap_asm!(r#"
.section .text
.p2align 4
.globl x86_trap_common
.type x86_trap_common, @function
x86_trap_common:
    # The interrupted code may be in the middle of a copy from the end, with the
    # direction flag set; the string instructions in here count on it being
    # clear. IRETQ brings the old flags back.
    cld
    testq $3, 24(%rsp)
    jz 1f
    swapgs
1:
    pushq %r15
    pushq %r14
    pushq %r13
    pushq %r12
    pushq %r11
    pushq %r10
    pushq %r9
    pushq %r8
    pushq %rbp
    pushq %rdi
    pushq %rsi
    pushq %rdx
    pushq %rcx
    pushq %rbx
    pushq %rax
    movq %rsp, %rdi
    movq %rsp, %rbx
    andq $-16, %rsp
    call x86_trap
    testq %rax, %rax
    jnz x86_user_trap_exit
    movq %rbx, %rsp
    popq %rax
    popq %rbx
    popq %rcx
    popq %rdx
    popq %rsi
    popq %rdi
    popq %rbp
    popq %r8
    popq %r9
    popq %r10
    popq %r11
    popq %r12
    popq %r13
    popq %r14
    popq %r15
    testq $3, 24(%rsp)
    jz 2f
    swapgs
2:
    addq $16, %rsp
    iretq

/// One common entry for the vectors that can land inside a swapgs window:
/// #DB (1), NMI (2), #DF (8) and #MC (18). Interrupts are off in every such
/// window (the SYSCALL entry, the two swaps that read the task's base, and
/// the exit to ring 3), so these are the only arrivals where CS names ring 0
/// while GS names the task's own base, which the RPL test cannot tell from
/// ring 0. Everything else, #NM with its first SSE use after a switch
/// included, keeps the cheaper RPL test in x86_trap_common.
///
/// The swap decision compares GS_BASE with the interrupted core's known
/// base instead of testing CS: RDPID names the core (IA32_TSC_AUX, set
/// beside the per-core area), X86_PERCORE_BASES carries its address, and
/// nothing in the comparison touches %gs. Equal means ring 0 (or a task
/// that never wrote its own base - the two views coincide): no swap by the
/// entry, none on the way out. Different means a task GS: swapgs to see the
/// kernel's area and push one flag word above the frame; it starts as 0 and
/// is 1 only when the entry swapped. The epilogue, after the frame is
/// popped, tests the word and swaps back only when it is 1. A nested vector
/// of this set on another stack therefore carries its own word and leaves
/// the outer one alone: each level swaps back only what it swapped in. A
/// core without RDPID falls back to the RPL test (CS at frame+144), which is
/// right everywhere but in those windows. The 5070's processor has RDPID.
///
/// Cost: a task GS costs one swapgs pair, the same as the RPL test did; a
/// ring-0 arrival pays RDPID, two loads and one RDMSR of GS_BASE instead of
/// the two-instruction RPL test. RDMSR and not RDGSBASE because the first of
/// these can arrive before a core has CR4.FSGSBASE on. It is paid only on
/// these four vectors, never on device interrupts, #PF or any other fault.
.globl x86_ist_trap_common
.type x86_ist_trap_common, @function
x86_ist_trap_common:
    # As in x86_trap_common.
    cld
    # The interrupted registers first, in the same order as the common stub,
    # so nothing below clobbers a value the frame must carry back. From
    # here on all fifteen are in the frame and RAX, RCX, RDX, R8, R10 and
    # R11 are free scratch.
    pushq %r15
    pushq %r14
    pushq %r13
    pushq %r12
    pushq %r11
    pushq %r10
    pushq %r9
    pushq %r8
    pushq %rbp
    pushq %rdi
    pushq %rsi
    pushq %rdx
    pushq %rcx
    pushq %rbx
    pushq %rax
    movq %rsp, %rdi
    # The flag word the epilogue reads: 1 when this entry swapped a task GS
    # into the inactive slot, 0 when the kernel's area was already live. It
    # is pushed below the frame (the crossing of the frame is done at 3:),
    # so a nested vector of this set on another stack carries its own word
    # and leaves this one alone: each level swaps back only what it swapped
    # in.
    xorl %eax, %eax
    cmpb $0, X86_IST_DISC(%rip)
    je 5f
    # RDMSR leaves RAX = low 32, RDX = high 32: the GS base as one 64-bit
    # word in R10.
    movl $0xC0000101, %ecx
    rdmsr
    shlq $32, %rdx
    orq  %rdx, %rax
    movq %rax, %r10
    # RDPID into EAX: the assemblers this kernel builds with refuse the
    # mnemonic for a goldmont target (the CPUID bit is not in -C
    # target-cpu), so the byte encoding goes in by hand: F3 0F C7 /7,
    # reg field 111 for EAX (the reg field is the destination).
    .byte 0xF3, 0x0F, 0xC7, 0xF8
    leaq X86_PERCORE_BASES(%rip), %rcx
    movq (%rcx,%rax,8), %rax
    cmpq %rax, %r10
    je 3f
    swapgs
    movl $1, %eax
    jmp 3f
5:  # No RDPID: the RPL test. 144(%rsp) is CS: the frame base is rsp (rax
    # first), and TrapFrame has cs at 144.
    testq $3, 144(%rsp)
    jz 3f
    swapgs
    movl $1, %eax
3:  # The flag word lives just below the frame, in the slot the push
    # below the fifteen registers leaves: rbx keeps the frame base (rsp+8
    # past the flag) across the call, so the epilogue finds both before
    # the pops.
    pushq %rax
    leaq  8(%rsp), %rbx
    andq  $-16, %rsp
    call  x86_trap
    testq %rax, %rax
    jnz   x86_user_trap_exit
    movq  %rbx, %rsp
    cmpq  $0, -8(%rsp)
    je 4f
    swapgs
4:  popq  %rax
    popq  %rbx
    popq  %rcx
    popq  %rdx
    popq  %rsi
    popq  %rdi
    popq  %rbp
    popq  %r8
    popq  %r9
    popq  %r10
    popq  %r11
    popq  %r12
    popq  %r13
    popq  %r14
    popq  %r15
    addq  $16, %rsp
    iretq
.macro STUB vec
    .p2align 4
x86_stub_\vec:
    .if (\vec >= 32) || (((0x60227D00 >> (\vec & 31)) & 1) == 0)
    pushq $0
    .endif
    pushq $\vec
    .if (\vec == 1) || (\vec == 2) || (\vec == 8) || (\vec == 18)
    jmp x86_ist_trap_common
    .else
    jmp x86_trap_common
    .endif
.endm
.irp v, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80,81,82,83,84,85,86,87,88,89,90,91,92,93,94,95,96,97,98,99,100,101,102,103,104,105,106,107,108,109,110,111,112,113,114,115,116,117,118,119,120,121,122,123,124,125,126,127,128,129,130,131,132,133,134,135,136,137,138,139,140,141,142,143,144,145,146,147,148,149,150,151,152,153,154,155,156,157,158,159,160,161,162,163,164,165,166,167,168,169,170,171,172,173,174,175,176,177,178,179,180,181,182,183,184,185,186,187,188,189,190,191,192,193,194,195,196,197,198,199,200,201,202,203,204,205,206,207,208,209,210,211,212,213,214,215,216,217,218,219,220,221,222,223,224,225,226,227,228,229,230,231,232,233,234,235,236,237,238,239,240,241,242,243,244,245,246,247,248,249,250,251,252,253,254,255
    STUB \v
.endr
.section .rodata
.p2align 3
.globl x86_stub_table
x86_stub_table:
.irp v, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52,53,54,55,56,57,58,59,60,61,62,63,64,65,66,67,68,69,70,71,72,73,74,75,76,77,78,79,80,81,82,83,84,85,86,87,88,89,90,91,92,93,94,95,96,97,98,99,100,101,102,103,104,105,106,107,108,109,110,111,112,113,114,115,116,117,118,119,120,121,122,123,124,125,126,127,128,129,130,131,132,133,134,135,136,137,138,139,140,141,142,143,144,145,146,147,148,149,150,151,152,153,154,155,156,157,158,159,160,161,162,163,164,165,166,167,168,169,170,171,172,173,174,175,176,177,178,179,180,181,182,183,184,185,186,187,188,189,190,191,192,193,194,195,196,197,198,199,200,201,202,203,204,205,206,207,208,209,210,211,212,213,214,215,216,217,218,219,220,221,222,223,224,225,226,227,228,229,230,231,232,233,234,235,236,237,238,239,240,241,242,243,244,245,246,247,248,249,250,251,252,253,254,255
    .quad x86_stub_\v
.endr
"#);

// The kernel's trap dispatcher, defined by the kernel in C ABI: it gets the
// frame the stub built, and changing it changes what is resumed. It returns
// 0 to resume the interrupted code in place (IRETQ), or, for a ring-3 trap
// the resumer must see, the trap kind: the stub then leaves through
// `x86_user_trap_exit` (user.rs) into the scheduler instead.
#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    pub fn x86_trap(frame: *mut TrapFrame) -> u64;
}

/// The address of the stub for one vector, from the table the asm text
/// emits beside the stubs themselves.
#[cfg(target_arch = "x86_64")]
pub fn stub(vector: usize) -> u64 {
    unsafe extern "C" {
        static x86_stub_table: [u64; 256];
    }
    debug_assert!(vector < 256);
    unsafe { core::ptr::read_volatile(&x86_stub_table[vector & 255]) }
}
