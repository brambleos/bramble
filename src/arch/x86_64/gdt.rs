// Global descriptor table, task state segment and the per-core area.
//
// One GDT and one TSS per core, from an array of MAX_CORES: every core needs
// its own rsp0 and its own IST stacks, so a double fault, an NMI or a machine
// check on one core cannot land on another core's stack, and the kernel stack
// a fault switches to is the one its own idle or running thread is using.
// The IDT (idt.rs) is one table for all cores: its gates name code, and the
// trap frame says which core came from where by finding the per-core area.
//
// The layout is the one SYSCALL and SYSRET require, so that the system call
// path changes no segments: IA32_STAR bits 47:32 hold the kernel CS and
// bits 63:48 hold 0x18, from which SYSRET forms SS = 0x23 and CS = 0x2B by
// adding 8 and 3. Slot 3 stays a null quadword so that the arithmetic lands
// on user data: 32-bit user code is not supported.
//
// FS and GS are loaded with 0 selectors; their bases come from the GS and
// KERNEL_GS MSRs. The per-core area sits at the GS base, reachable in one
// gs-relative load. swapgs in the trap entry trades it against the user's
// own value, which is why the stub never reads GS before it has swapped, and
// why a kernel-mode source needs no swap at all on any core.

/// Cores this layout supports; the Wyse 5070 has four.
pub const MAX_CORES: usize = 64;

// Selectors: byte offsets into the GDT.
pub const SEL_NULL: u16 = 0x00;
pub const SEL_KCODE: u16 = 0x08;
pub const SEL_KDATA: u16 = 0x10;
/// The null slot SYSCALL and SYSRET add 8 and 3 to, giving user data 0x23.
pub const SEL_USER_BASE: u16 = 0x18;
pub const SEL_UDATA: u16 = 0x20;
pub const SEL_UCODE: u16 = 0x28;
pub const SEL_TSS: u16 = 0x30;

/// IA32_STAR (MSR 0xC000_0081) as this GDT wants it: kernel CS in 47:32,
/// 0x18 in 63:48, so SYSRET gives CS 0x2B and SS 0x23.
pub const IA32_STAR: u64 = ((SEL_KCODE as u64) << 32) | ((SEL_USER_BASE as u64) << 48);

/// IA32_GS_BASE and IA32_KERNEL_GS_BASE, named here so the GDT code stands
/// alone next to whichever file brings the machine up.
pub const MSR_GS_BASE: u32 = 0xC000_0101;
pub const MSR_KERNEL_GS_BASE: u32 = 0xC000_0102;

// Descriptor bits. A code segment: type 0xA with the writable bit, present,
// at `dpl`; a data segment: type 0x2 with the writable bit. Both fill the
// limit and use the granularity bit, so the four real descriptors are the
// constants the boot code and the tests both name.
const ACCESS_CODE: u64 = 0x9A;
const ACCESS_DATA: u64 = 0x92;
const ACCESS_USER: u64 = 3 << 5;
/// G, 64-bit, and the top half of a full limit.
const FLAGS_CODE: u64 = 0xAF;
/// G, default big, and the top half of a full limit.
const FLAGS_DATA: u64 = 0xCF;

/// One 64-bit segment descriptor: full limit, zero base, access and flags
/// where the SDM puts them.
const fn segment(access: u64, flags: u64) -> u64 {
    0xFFFF | (access << 40) | (flags << 48)
}

/// 64-bit code at privilege `dpl`. The kernel's is 0x00AF9A000000FFFF.
pub const fn code64(dpl: u8) -> u64 {
    segment(ACCESS_CODE | ((dpl as u64) << 5), FLAGS_CODE)
}

/// Data at privilege `dpl`. The kernel's is 0x00CF92000000FFFF, the user's
/// 0x00CFF2000000FFFF.
pub const fn data64(dpl: u8) -> u64 {
    segment(ACCESS_DATA | ((dpl as u64) << 5), FLAGS_DATA)
}

/// The whole GDT of a core whose TSS descriptor is `tss` - the pairs come
/// from [`tss_desc`]. Slots 0 and 3 are null; slot 3 has to be, for STAR.
pub const fn gdt_entries(tss: [u64; 2]) -> [u64; 8] {
    [
        0,             // 0x00 null
        code64(0),     // 0x08 kernel code
        data64(0),     // 0x10 kernel data
        0,             // 0x18 null, so STAR bases user selectors from it
        data64(3),     // 0x20 user data
        code64(3),     // 0x28 user code
        tss[0],        // 0x30 the TSS, low quadword
        tss[1],        // 0x38 the TSS, high quadword
    ]
}

/// The size of a 64-bit TSS segment; the descriptor limit is one less.
pub const TSS_SIZE: usize = 104;
pub const TSS_LIMIT: u64 = (TSS_SIZE - 1) as u64;
/// System descriptor type 9: a 64-bit TSS, available; ltr marks it busy.
const TSS_ACCESS: u64 = 0x89;

/// The 16-byte TSS descriptor of the segment at `base`, split into the two
/// quadwords that fill GDT slots 6 and 7. The SDM scatters the base around
/// the access byte: 16 bits at 16, 8 at 32, 8 at 56, 32 at the start of the
/// second quadword; the limit is 20 bits, here under 64 KiB.
pub const fn tss_desc(base: u64) -> [u64; 2] {
    let lo = TSS_LIMIT
        | ((base & 0xFFFF) << 16)
        | (((base >> 16) & 0xFF) << 32)
        | (TSS_ACCESS << 40)
        | (((base >> 24) & 0xFF) << 56);
    let hi = (base >> 32) & 0xFFFF_FFFF;
    [lo, hi]
}

/// The task state segment as the SDM lays it out in 64-bit mode: packed,
/// with the reserved holes at their documented addresses. The I/O Map Base
/// Address is at 102, the last two bytes of the 104-byte segment; holding
/// the segment size there means no I/O bitmap: every IN and OUT from user
/// mode faults (#GP with no bitmap to consult).
#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
pub struct Tss {
    /// 0: reserved.
    _reserved0: u32,
    /// 4: the kernel stack an entry from user mode starts on.
    pub rsp0: u64,
    /// 12: stack for privilege 1, unused.
    pub rsp1: u64,
    /// 20: stack for privilege 2, unused.
    pub rsp2: u64,
    /// 28: reserved.
    _reserved1: u64,
    /// 36: stack for a double fault.
    pub ist1: u64,
    /// 44: stack for NMI and for a debug fault that finds one in progress.
    pub ist2: u64,
    /// 52: stack for a machine check.
    pub ist3: u64,
    /// 60: unused IST slot.
    pub ist4: u64,
    /// 68: unused IST slot.
    pub ist5: u64,
    /// 76: unused IST slot.
    pub ist6: u64,
    /// 84: unused IST slot.
    pub ist7: u64,
    /// 92: reserved (SDM 7.2.1: bytes 92-99).
    _reserved2: u64,
    /// 100: reserved (bytes 100-101).
    _reserved3: u16,
    /// 102: offset of the I/O permission bitmap; the size of the TSS means none.
    pub iomap_base: u16,
}

impl Tss {
    /// A TSS with this core's kernel stack and its three IST stacks, and no
    /// I/O bitmap.
    pub const fn new(rsp0: u64, ist: [u64; 3]) -> Self {
        Tss {
            _reserved0: 0,
            rsp0,
            rsp1: 0,
            rsp2: 0,
            _reserved1: 0,
            ist1: ist[0],
            ist2: ist[1],
            ist3: ist[2],
            ist4: 0,
            ist5: 0,
            ist6: 0,
            ist7: 0,
            _reserved2: 0,
            _reserved3: 0,
            iomap_base: TSS_SIZE as u16,
        }
    }
}

/// The eight descriptors of one core.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct Gdt {
    pub entries: [u64; 8],
}

/// One core's TSS and GDT, to live in a static array indexed by core. The
/// TSS comes first so that the segment address is the struct address, and
/// the GDT falls on the 16-byte boundary the tables like; both offsets are
/// fixed and named, and [`GdtTss::new`] writes the descriptor that points
/// back at the segment.
#[repr(C, align(16))]
pub struct GdtTss {
    pub tss: Tss,
    /// Pad the packed 104 bytes up so the GDT starts aligned.
    _pad: u64,
    pub gdt: Gdt,
}

/// The TSS is at the start of a GdtTss, the GDT 112 bytes in.
pub const GDTTSS_TSS: usize = 0;
pub const GDTTSS_GDT: usize = 112;

/// The limit for lgdt: every descriptor, the TSS pair included.
pub const GDT_LIMIT: u16 = (core::mem::size_of::<Gdt>() - 1) as u16;

impl GdtTss {
    /// The struct for a core whose kernel stack top is `rsp0` and whose IST
    /// stacks are `ist`, with its TSS descriptor pointing at `tss_base` -
    /// the address this copy will sit at when it is loaded, so the
    /// processor finds the segment it switches to by walking back from the
    /// descriptor.
    pub const fn new(tss_base: u64, rsp0: u64, ist: [u64; 3]) -> Self {
        GdtTss {
            tss: Tss::new(rsp0, ist),
            _pad: 0,
            gdt: Gdt { entries: gdt_entries(tss_desc(tss_base)) },
        }
    }

    /// Point the core's GDT register at this table and reload the segments.
    /// CS needs a far return to change while running; the data segments are
    /// plain loads, and FS and GS keep 0 selectors with their bases in the
    /// MSRs (see [`set_kernel_gs`]). Then ltr 0x30, which makes the
    /// processor start using this TSS: rsp0 for entries from user mode and
    /// the IST stacks for the faults that need them.
    ///
    /// # Safety
    /// For this core to call on its own struct, before another core can
    /// fault into it, and with the stacks the TSS names already valid. The
    /// current CS must allow the far return: call from kernel code.
    #[cfg(target_arch = "x86_64")]
    pub unsafe fn load(&'static self) {
        let dp = DtPointer {
            limit: GDT_LIMIT,
            base: core::ptr::addr_of!(self.gdt.entries) as u64,
        };
        unsafe {
            core::arch::asm!("lgdt [{}]", in(reg) &dp, options(preserves_flags));
            x86_reload_segments();
            core::arch::asm!("mov ax, {sel:x}; ltr ax", sel = in(reg) SEL_TSS as u64, options(preserves_flags));
        }
    }

    /// Nothing to load off Intel; the struct still holds the tables for the
    /// tests that check the layout.
    #[cfg(not(target_arch = "x86_64"))]
    pub unsafe fn load(&'static self) {}
}

/// The operand of lgdt and lidt: the limit and the base of the table,
/// packed the 10 bytes the instruction reads.
#[repr(C, packed(2))]
pub struct DtPointer {
    pub limit: u16,
    pub base: u64,
}

// Reload CS from the GDT just loaded, then DS, ES and SS. The far return is
// the only way to reload CS while running from it. Rax is scratch; the
// flags are not preserved across it; the stack comes back where it was.
//
// Zeroing FS, GS and KERNEL_GS is part of the same job. A 0 selector does not
// make a segment base zero - the base lives in the MSR, and firmware leaves
// values in all three - so without these writes gs:[0] on a booted core reads
// whatever address the bootloader or option ROM last used, and the first
// trap after this point swaps into it.
#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    fn x86_reload_segments();
}

#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    ".text
.p2align 4
.globl x86_reload_segments
x86_reload_segments:
    pushq $0x08
    leaq 1f(%rip), %rax
    pushq %rax
    lretq
1:
    movl $0x10, %eax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    xorl %eax, %eax
    xorl %edx, %edx
    movl $0xC0000100, %ecx
    wrmsr
    movl $0xC0000101, %ecx
    wrmsr
    movl $0xC0000102, %ecx
    wrmsr
    ret
",
    options(att_syntax)
);

/// Write both GS bases to `base`: the one kernel mode with a 0 selector uses
/// and the one a swapgs reveals. Setting both is what lets the trap entry
/// swap blindly, on every core the same way.
///
/// A task may run with any GS base it likes (CR4.FSGSBASE is on). While it
/// does, the inactive slot holds this core's area; each entry from ring 3
/// swaps that in, and each return to ring 3 swaps it out again and loads the
/// task's own value from its frame. The area is therefore live in GS_BASE
/// for the whole of every kernel episode, whatever the task wrote.
///
/// # Safety
/// Writes model-specific registers; GS must hold a 0 selector, as the
/// segment reload leaves it.
#[cfg(target_arch = "x86_64")]
pub unsafe fn set_kernel_gs(base: u64) {
    unsafe {
        core::arch::asm!("wrmsr", in("ecx") MSR_GS_BASE, in("eax") base as u32, in("edx") (base >> 32) as u32, options(preserves_flags));
        core::arch::asm!("wrmsr", in("ecx") MSR_KERNEL_GS_BASE, in("eax") base as u32, in("edx") (base >> 32) as u32, options(preserves_flags));
    }
}

/// The address of the per-core area of the core running this: one
/// gs-relative load, no memory the compiler may reorder, no lock. Zero off
/// Intel, where no GS base is ever set.
///
/// # Safety
/// Only correct after [`set_kernel_gs`] has run on this core.
#[cfg(target_arch = "x86_64")]
#[inline]
pub unsafe fn this_core() -> usize {
    let v: u64;
    unsafe {
        core::arch::asm!("mov {0}, qword ptr gs:[0]", out(reg) v, options(nostack, preserves_flags));
    }
    v as usize
}

/// The address of the per-core area of the core running this: one
/// gs-relative load on Intel. There is no such thing off Intel.
///
/// # Safety
/// Only correct after [`set_kernel_gs`] has run on this core.
#[cfg(not(target_arch = "x86_64"))]
#[inline]
pub unsafe fn this_core() -> usize {
    0
}

/// The kernel's view of one core, reached through the GS base and the only
/// thing the trap entry and the system call entry may read before they know
/// anything else. Every field is one gs-relative access at its documented
/// offset; whatever the scheduler adds hangs off `task`, not off here.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PerCore {
    /// 0: the address of this struct, so gs:[0] answers `this_core` and a
    /// nested entry can find the area again whatever swapgs has done.
    pub self_ptr: u64,
    /// 8: which core this is, 0..MAX_CORES. Written to IA32_TSC_AUX too, so
    /// RDPID and RDTSCP agree with it.
    pub core: u64,
    /// 16: top of this core's kernel stack: what a trap entry or a resuming
    /// thread starts from, and what the TSS carries in rsp0.
    pub stack_top: u64,
    /// 24: where the SYSCALL entry parks the user RSP before it switches to
    /// the kernel stack - there is nowhere else to put it before the kernel
    /// stack is known.
    pub syscall_rsp: u64,
    /// 32: the thread this core runs, or 0 when it runs the idle: a kernel
    /// pointer the scheduler owns, kept here so the trap entry can say who
    /// was interrupted.
    pub task: u64,
    /// 40..64: two words of room, so the next field costs no offset change,
    /// and a word to end on.
    pub _spare: [u64; 3],
}

/// gs offsets of the fields, for asm that cannot see the struct.
pub const PERCORE_SELF: usize = 0;
pub const PERCORE_CORE: usize = 8;
pub const PERCORE_STACK: usize = 16;
pub const PERCORE_SCRATCH: usize = 24;
pub const PERCORE_TASK: usize = 32;
pub const PERCORE_SIZE: usize = core::mem::size_of::<PerCore>();
