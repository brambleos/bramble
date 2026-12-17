//! Starting the application processors: cores 1-3 on the 5070.
//!
//! The processor reset leaves one core (the BSP) running and the others
//! parked, waiting for two machine signals: INIT, which resets their view of
//! themselves, and STARTUP (SIPI), which makes one begin executing 16-bit
//! real-mode code at a page the sender picks, below 1 MiB - the only memory
//! a freshly started core can reach. So this file is a small real-mode
//! trampoline, a fixed layout of parameters inside the same page, and the
//! BSP-side handshake around them.
//!
//! The page: the caller passes the physical address of a 4 KiB page the
//! UEFI map marked free and the kernel has reserved and identity-mapped,
//! below 1 MiB. Into it the caller copies [`blob`] (this file's
//! `.code16/.code32/.code64` assembly, 0xE1 bytes assembled) and calls
//! [`patch`], which writes the CR3, the entry address, the stack table and
//! the four-descriptor flat GDT at the offsets below - plain byte writes at
//! documented offsets, so a host test does exactly the same over an array.
//!
//! Mode switches follow SDM Vol. 3 "Initializing IA-32e Mode" exactly:
//! protected mode first with paging off (the 16-bit leg sets CR0.PE only and
//! far-jumps to a flat descriptor), then, in 32-bit mode, CR4 with PAE and the
//! two SSE enables, the page directory pointer in CR3, EFER LME|NXE, then
//! CR0.PG|WP, then the far jump that lands in long mode. The documented
//! sequence, not the real-to-long shortcut: the shortcut works on some cores
//! and this must work on the first one it meets. NXE rides with LME because
//! Bramble's page tables use the execute-disable bit, and an IA-32e core
//! without NXE takes a reserved-bit #PF on the first NX page table entry it
//! walks.
//!
//! SSE is switched on in the 32-bit leg, before paging, following SDM Vol. 3
//! 11.6.3: CR0.EM clear, CR0.MP set, CR4.OSFXSR and CR4.OSXMMEXCPT set, then
//! FNINIT, then LDMXCSR with the reset value. The kernel is compiled for a
//! hard-float target, so SSE and FXSAVE appear in its instructions from the
//! first one; with OSFXSR clear every one of them is #UD and the core dies
//! before it reports anything.
//!
//! The same CR0 write clears `CD` and `NW`. INIT leaves CR0 at `60000010H`
//! (SDM Vol. 3A 9.1.1, Table 9-1, whose INIT column matches the power-up and
//! reset columns), so a leg that only ORs bits turns paging on with caching
//! disabled: `CD=1,NW=1` forces every mapping uncached whatever PAT and the
//! MTRRs say (Intel SDM, cache-control chapter), and the core runs its own
//! kernel stack, page tables and frame-buffer writes uncached for the rest of
//! its life. On
//! three of the four cores of a 5070 that is not a slowdown, it is the whole
//! machine.
//!
//! Why the trampoline carries its own GDT instead of loading the kernel's:
//! the leg that enables paging cannot depend on kernel segments being
//! reachable, and flat descriptors need nothing but their address. CR3 and
//! the entry are below 4 GiB: the 32-bit legs can only express 32-bit
//! linear targets, which Bramble's low-boot identity map satisfies by
//! construction; [`patch`] refuses otherwise.
//!
//! The handshake, from the SDM's MP-initialisation sequence: INIT, 10 ms,
//! SIPI, 200 us, SIPI again. The second SIPI goes to every target: a core
//! already started or already in long mode discards it (SDM: STARTUP is
//! only acted on in the wait-for-SIPI state), and a core that missed the
//! first one - which happens - is precisely what the second is for. All
//! cores are signalled without serialising between them - the 10 ms pause
//! is a property of the sequence, not of a core - so the whole set costs
//! one 10 ms pause plus a 200 us gap plus the check-in wait, about 10.2 ms,
//! against 41 ms done one core at a time. Each core claims its kernel index
//! from an atomic counter in the page, so no BSP step sits between their
//! starts.

#[cfg(target_arch = "x86_64")]
use super::apic;
#[cfg(target_arch = "x86_64")]
use super::hpet;

/// Cores the kernel boots; the 5070 has four. Also the claim limit the
/// trampoline enforces: [`TRAMP_MAX`] spells it for the assembly and the
/// tests tie it to the table sizes.
pub const MAX_AP: usize = 4;

/// EFER bits the AP's trampoline sets with LME, and the reason both travel
/// together: NXE must be on the first IA-32e instruction fetch on a core
/// whose page tables mark pages non-executable.
pub const EFER_AP_BITS: u64 = 0x100 | 0x800; // LME | NXE
/// CR4.PAE.
pub const CR4_PAE: u64 = 1 << 5;
/// CR4.PAE, and the SSE enables, in the one CR4 write the 32-bit leg does.
/// OSFXSR (bit 9) is what makes SSE instructions and FXSAVE/FXRSTOR legal at
/// all; OSXMMEXCPT (bit 10) is what makes an unmasked SSE exception exception
/// 17 rather than the x87 math fault 16, which is the vector the kernel's
/// table has a handler for.
pub const CR4_AP_ON: u64 = 1 << 5 | 1 << 9 | 1 << 10;
/// CR0.MP, set with EM cleared: with EM clear the instructions are already
/// legal, and MP is what makes the legacy wait-state form of the FPU store
/// instructions take the processor-initiated exception the kernel expects.
pub const CR0_AP_FPU: u64 = 1 << 1;
/// The CR0 mask for the one write the 32-bit leg does before paging: it
/// clears CR0.EM (bit 2) and, with it, the `CD` and `NW` pair (29, 30) that
/// INIT left set - see [`CR0_AP_FPU`] and the module docs. Every other bit
/// is left alone, so PE from the 16-bit leg and ET from INIT survive.
pub const CR0_AP_INIT_OFF: u64 = !(1 << 2 | 1 << 29 | 1 << 30);
/// MXCSR's power-up value (all exceptions masked, no flags raised). Firmware
/// or SMM may have left something in it, so the leg writes it back explicitly.
pub const MXCSR_RESET: u32 = 0x1F80;
/// CR0.PE alone, the 16-bit leg's only CR0 write.
pub const CR0_PE: u64 = 1;
/// CR0.PG|WP, the 32-bit leg's only CR0 write; WP matches the BSP, which
/// runs with write-protect on.
pub const CR0_AP_ON: u64 = 1 << 31 | 1 << 16;

// Offsets inside the trampoline page. The blob is 0xE1 bytes assembled (0x100
// reserved, and the SSE enablement above is what spent the margin); the
// parameters start on the next line so copying the blob never touches them.
// These constants and the assembly's displacements are the contract the
// host tests check.

/// 0x100: the kernel CR3 to load; [`patch`] refuses 4 GiB and above.
pub const P_CR3: usize = 0x100;
/// 0x108: the 64-bit entry: `x86_secondary_entry(core_index)`, C ABI, the
/// claimed index in EDI, declared by the kernel's start code; it returns
/// nothing.
pub const P_ENTRY: usize = 0x108;
/// 0x110: the 6-byte lgdt operand: 16-bit limit, 32-bit base. Written by
/// [`patch`].
pub const P_GDT_PTR: usize = 0x110;
/// 0x118: 6-byte far-jump scratch of the 16-bit leg, written by the code itself.
/// Every core writes the same bytes here, and nothing else ever does: the
/// 32-bit leg has its own, [`P_FAR2`]. The cores run these legs at the same
/// time, and a pointer shared by both legs let one core's second-leg write
/// (selector 0x18, the 64-bit entry) land between another core's write and its
/// far jump; that core then ran the 64-bit leg as 32-bit code, took #UD on the
/// `lock` of a register operand, and the machine triple-faulted (one start in
/// about forty in QEMU).
pub const P_FAR: usize = 0x118;
/// 0x120: the atomic claim counter for kernel indexes.
pub const P_NEXT: usize = 0x120;
/// 0x140: 6-byte far-jump scratch of the 32-bit leg (see [`P_FAR`]).
pub const P_FAR2: usize = 0x140;
/// 0x180: stack tops, one u64 per claimable index, 64 slots to 0x380.
pub const P_STACKS: usize = 0x180;
/// 0x380: ready flags, one u64 per claimable index, 64 slots to 0x580; the
/// trampoline sets its own on entry to long mode with its stack live. A
/// BSP polling one sees "this core is running kernel code on its own stack".
pub const P_READY: usize = 0x380;
/// 0x5A0: one dword of scratch, just past the GDT. LDMXCSR has no register
/// form, so the blob writes [`MXCSR_RESET`] here and reads it back; paging is
/// still off when it does, so the page is reached physically. [`patch`] never
/// writes it - from here on the starting core owns it.
pub const P_XCSR: usize = GDT_OFF + 32;
/// End of the parameter block; the GDT follows.
pub const P_END: usize = P_READY + TABLE_SLOTS * 8;
/// Claimable slots: the stack and flag tables are this deep, and the
/// trampoline's claim guard must never exceed it. 64, one cache line pair.
pub const TABLE_SLOTS: usize = (P_READY - P_STACKS) / 8;
/// The claim limit as the assembly spells it.
pub const TRAMP_MAX: u64 = MAX_AP as u64;

/// The four flat descriptors [`patch`] writes at [`GDT_OFF`] and the code
/// selects: null, 32-bit flat code (0x08), flat data (0x10), 64-bit flat
/// code (0x18). The same encodings as the kernel GDT's first pair, plus a
/// 32-bit code for the middle leg; bases and limits are ignored by the
/// processor in 64-bit mode.
pub const GDT_OFF: usize = P_END;
pub const GDT_NULL: u64 = 0;
pub const GDT_CODE32: u64 = 0x00CF_9A00_0000_FFFF;
pub const GDT_DATA: u64 = 0x00CF_9200_0000_FFFF;
pub const GDT_CODE64: u64 = 0x00AF_9A00_0000_FFFF;
/// lgdt limit for four descriptors.
pub const GDT_LIMIT: u16 = 4 * 8 - 1;

// ---- the blob -------------------------------------------------------------

macro_rules! tramp_asm {
    ($lit:literal) => {
        /// The trampoline as assembler text, exposed so the host tests can
        /// read exactly what the kernel assembles.
        pub const TRAMP_ASM: &str = $lit;
        #[cfg(target_arch = "x86_64")]
        core::arch::global_asm!($lit, options(att_syntax));
    };
}

tramp_asm!(r#"
.section .tramp, "ax", @progbits
.code16
.globl x86_tramp_entry
x86_tramp_entry:
    cli
    // Real-mode CS came from SIPI as page >> 4, so CS << 4 is the page's
    // physical base. The page is below 1 MiB, so the shift loses nothing.
    // EBX keeps the base for the 32- and 64-bit legs, which run flat.
    movw %cs, %ax
    movw %ax, %ds
    movzwl %ax, %ebx
    shll $4, %ebx
    // Real-mode data accesses are offsets inside DS, whose limit is 64 KiB:
    // an EBX-based operand with DS = 0 is 0x9E110 and faults on hardware
    // (TCG skips the limit check). With DS = CS every parameter is its page
    // offset alone. A20: UEFI leaves it enabled. No stack yet, and none
    // needed: the legs jump through memory, never through calls.
    // lgdtl: the 32-bit base; a 16-bit lgdt keeps only 24 bits of it.
    lgdtl (0x110)
    // Build the far pointer for the first leg before touching CR0: the
    // target is the page plus the code's own label difference, so the blob
    // is position independent inside its page, selector the flat 32-bit code.
    movl $(tramp32 - x86_tramp_entry), %eax
    addl %ebx, %eax
    movl %eax, (0x118)
    movw $0x08, (0x11C)
    // Protected mode first, paging off, exactly as "Initializing IA-32e
    // Mode" asks: CR0.PE alone.
    movl %cr0, %eax
    orl $0x1, %eax
    movl %eax, %cr0
    // ljmpl: m16:32, offset at 0x118 and selector at 0x11C. A 16-bit ljmp
    // reads m16:16 and takes the selector from 0x11A (the address's high
    // half), which is #GP. DS still holds its real-mode cache, base = page.
    ljmpl *(0x118)

.code32
tramp32:
    movw $0x10, %ax
    movw %ax, %ds
    movw %ax, %es
    movw %ax, %ss
    // SSE and the x87 state first, while paging is still off so the scratch
    // slot is reached physically: SDM Vol. 3 11.6.3 - EM clear, MP set, then
    // OSFXSR with OSXMMEXCPT, then FNINIT, then LDMXCSR with the reset value.
    // The kernel is hard-float, so SSE and FXSAVE are in its instructions from
    // the first one; OSFXSR clear makes every one of them #UD. The same mask
    // drops CD and NW, which INIT left set: paging on with them set would run
    // this core uncached forever.
    movl %cr0, %eax
    orl $0x2, %eax
    andl $0x9FFFFFFB, %eax
    movl %eax, %cr0
    // The rest of the documented sequence, now from protected mode:
    // PAE with the SSE enables in the same write, the kernel's page tables,
    // LME with NXE (the tables use the execute-disable bit; without NXE the
    // first NX entry faults), and paging with write-protect on.
    movl %cr4, %eax
    orl $0x620, %eax
    movl %eax, %cr4
    fninit
    movl $0x1F80, (0x5a0)(%ebx)
    ldmxcsr (0x5a0)(%ebx)
    movl (0x100)(%ebx), %eax
    movl %eax, %cr3
    movl $0xC0000080, %ecx
    rdmsr
    orl $0x900, %eax
    wrmsr
    movl %cr0, %eax
    orl $0x80010000, %eax
    movl %eax, %cr0
    // Selector 0x18 makes the next jump land in long mode: the code's own
    // 64-bit leg, still inside the identity-mapped page, which is what
    // reads the kernel entry once this core has a stack.
    movl $(tramp64 - x86_tramp_entry), %eax
    addl %ebx, %eax
    // Its own pointer, not the 16-bit leg's: the cores are in the two legs at
    // once, and a write here to the first leg's pointer redirects a core that
    // has built its own and not yet jumped.
    movl %eax, (0x140)(%ebx)
    movw $0x18, (0x144)(%ebx)
    ljmp *(0x140)(%ebx)

.code64
tramp64:
    // rbx still holds the page base, zero-extended. Claim this core's
    // kernel index from the atomic counter; a claim at or past the limit
    // parks the core: the tables are only MAX_AP deep in claim order.
    // xadd adds the register and returns the old value: the increment is
    // 1, not 0, or every core claims index 0 and they share one stack and
    // one TSS (the second ltr then faults on the busy descriptor).
    movl $1, %eax
    lock xaddq %rax, (0x120)(%rbx)
    cmpq $4, %rax
    jae .Ltramp_dead
    // Its stack, then its ready flag, then the kernel entry: index in EDI,
    // and the entry does not return.
    movq (0x180)(%rbx, %rax, 8), %rsp
    movq $1, %rcx
    movq %rcx, (0x380)(%rbx, %rax, 8)
    movq (0x108)(%rbx), %r8
    movl %eax, %edi
    jmp *%r8
.Ltramp_dead:
    // A claim past the limit: the page has no stack for it; park the core
    // rather than corrupt one.
    cli
    hlt
    jmp .Ltramp_dead
.globl x86_tramp_end
x86_tramp_end:
"#);

// ---- BSP side -------------------------------------------------------------

/// Where [`patch`] puts the lgdt limit and base.
pub const GDT_LIMIT_OFF: usize = P_GDT_PTR;
pub const GDT_PTR_OFF: usize = P_GDT_PTR + 2;

/// Write everything the trampoline reads into a zeroed copy of the page.
/// Pure, host-tested, and on the machine the caller does these same writes
/// through the identity map before signalling.
///
/// `page` must be at least [`P_XCSR`] + 4 bytes - a full 4 KiB page is
/// what the trampoline expects; `page_phys` its physical address, used for
/// the GDT pointer; `cr3` below 4 GiB (module docs); `entry` the 64-bit
/// address of the kernel's secondary entry; `stacks` one stack top per core
/// to start, claim order as little anyone's as the core's own. Every slot
/// past the given stacks, and every ready flag, is written zero: a reused
/// page cannot fake a check-in. Returns false without writing anything if
/// the inputs do not fit.
pub fn patch(page: &mut [u8], page_phys: u64, cr3: u64, entry: u64, stacks: &[u64]) -> bool {
    if page.len() < P_XCSR + 4 || cr3 >= 1 << 32 || entry >= 1 << 32 || stacks.len() > MAX_AP {
        return false;
    }
    page[P_CR3..P_CR3 + 8].copy_from_slice(&cr3.to_le_bytes());
    page[P_ENTRY..P_ENTRY + 8].copy_from_slice(&entry.to_le_bytes());
    for i in 0..TABLE_SLOTS {
        let stack = stacks.get(i).copied().unwrap_or(0);
        page[P_STACKS + i * 8..P_STACKS + i * 8 + 8].copy_from_slice(&stack.to_le_bytes());
        page[P_READY + i * 8..P_READY + i * 8 + 8].copy_from_slice(&0u64.to_le_bytes());
    }
    page[P_NEXT..P_NEXT + 8].copy_from_slice(&0u64.to_le_bytes());
    page[GDT_LIMIT_OFF..GDT_LIMIT_OFF + 2].copy_from_slice(&GDT_LIMIT.to_le_bytes());
    let gdt_base = (page_phys + GDT_OFF as u64) as u32;
    page[GDT_PTR_OFF..GDT_PTR_OFF + 4].copy_from_slice(&gdt_base.to_le_bytes());
    for (i, d) in [GDT_NULL, GDT_CODE32, GDT_DATA, GDT_CODE64].iter().enumerate() {
        page[GDT_OFF + i * 8..GDT_OFF + i * 8 + 8].copy_from_slice(&d.to_le_bytes());
    }
    true
}

/// Read one ready flag from a page copy.
pub fn ready(page: &[u8], core: usize) -> bool {
    core < MAX_AP && u64::from_le_bytes(page[P_READY + core * 8..P_READY + core * 8 + 8].try_into().unwrap()) != 0
}

/// The blob: the trampoline's own bytes. On x86 these are the bytes between
/// the two global symbols the assembly emits - position independent, and the
/// caller copies them to offset 0 of its reserved page.
#[cfg(target_arch = "x86_64")]
pub fn blob() -> &'static [u8] {
    unsafe extern "C" {
        static x86_tramp_entry: u8;
        static x86_tramp_end: u8;
    }
    let start = core::ptr::addr_of!(x86_tramp_entry) as usize;
    let end = core::ptr::addr_of!(x86_tramp_end) as usize;
    unsafe { core::slice::from_raw_parts(start as *const u8, end - start) }
}

/// Off-Intel there is no assembled blob to hand out; the host checks the
/// text and the parameter layout instead.
#[cfg(not(target_arch = "x86_64"))]
pub fn blob() -> &'static [u8] {
    &[]
}

/// The kernel index the next started core will claim, from a page copy.
pub fn claimed(page: &[u8]) -> u64 {
    u64::from_le_bytes(page[P_NEXT..P_NEXT + 8].try_into().unwrap())
}

/// Drive the start-up of the listed APIC ids. `page` is the physical
/// address of the patched trampoline page, `tsc_hz` the calibrated rate the
/// waits use. The return counts the cores whose ready flag rose within
/// `timeout_us`; the rest are left down, and the boot line says so.
///
/// The sequence is the SDM's: INIT to all, 10 ms, SIPI to all, 200 us, SIPI
/// again to all - a core already out of wait-for-SIPI discards the repeat,
/// a core that missed the first takes it. Costs about 10.2 ms of bounded
/// BSP spinning plus the check-in wait: module docs.
///
/// # Safety
/// BSP only, interrupts masked across the sequence (a handler delaying the
/// BSP between SIPI and its 200 us window stretches exactly the thing the
/// window bounds), after [`apic::init`] and [`apic::init_core`] here, and
/// with the page [`patch`]ed and the blob copied.
#[cfg(target_arch = "x86_64")]
pub unsafe fn start_all(apics: &[u32], page: u64, tsc_hz: u64, timeout_us: u64) -> u32 {
    let page_no = (page >> 12) as u32;
    let ready_count = |page: u64| -> u32 { (0..apics.len()).filter(|&i| ready_from_page(page, i)).count() as u32 };
    // Publish the page before ringing the bell. The ICR write is UC and is
    // not ordered with the WB stores of `patch` and the blob copy by the bus
    // (Intel SDM, memory-ordering chapter: writes to uncacheable memory are not
    // ordered with writes to write-back memory), and the AP's first fetch is
    // what reads them. TSO
    // plus the 10 ms gap makes it work today; say it in the code instead of
    // leaving it to luck, because it costs one instruction once per boot.
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    for &id in apics {
        apic::send_init(id);
    }
    spin_us(10_000, tsc_hz);
    for &id in apics {
        apic::send_startup(id, page_no);
    }
    spin_us(200, tsc_hz);
    for &id in apics {
        apic::send_startup(id, page_no);
    }
    let deadline = hpet::rdtsc() + timeout_us.saturating_mul(tsc_hz) / 1_000_000;
    let mut up = ready_count(page);
    loop {
        if up == apics.len() as u32 || hpet::rdtsc() > deadline {
            break;
        }
        core::hint::spin_loop();
        up = ready_count(page);
    }
    up
}

/// Off-Intel refusal.
#[cfg(not(target_arch = "x86_64"))]
pub unsafe fn start_all(_apics: &[u32], _page: u64, _tsc_hz: u64, _timeout_us: u64) -> u32 {
    0
}

/// A live ready flag through the identity map: RAM, cache-coherent, and
/// volatile only so the wait loop reloads.
#[cfg(target_arch = "x86_64")]
fn ready_from_page(page: u64, core: usize) -> bool {
    core < MAX_AP && unsafe { core::ptr::read_volatile((page + P_READY as u64 + core as u64 * 8) as *const u64) } != 0
}

/// Bounded TSC spin. The bound is a hundred times the wait plus a fixed
/// allowance, so a nonsense `tsc_hz` slows boot instead of stopping it.
#[cfg(target_arch = "x86_64")]
fn spin_us(us: u64, tsc_hz: u64) {
    let want = us.saturating_mul(tsc_hz) / 1_000_000;
    let t0 = hpet::rdtsc();
    let mut spins = 0u64;
    while hpet::rdtsc().wrapping_sub(t0) < want {
        core::hint::spin_loop();
        spins += 1;
        if spins > want.saturating_mul(100) + 1_000_000 {
            break;
        }
    }
}
