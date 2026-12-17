//! Cores 1-3: everything between "the BSP has its own page tables and
//! traps" and "this core runs `secondary_main`" (stage 1 step 9).
//!
//! smpboot.rs is the trampoline and the INIT-SIPI-SIPI sequence; this file
//! is what surrounds it:
//!
//! - [`reserve`]: one 4 KiB page of conventional memory below 1 MiB - the
//!   only memory a core leaving reset can reach - picked from the UEFI map
//!   and taken out of the free ranges before anything else can be handed it.
//! - [`init_boot_core`] / [`init_core`]: the per-core state every core needs
//!   and the BSP sets for itself: GS bases on the core's [`gdt::PerCore`],
//!   IA32_TSC_AUX = the kernel core number (what `cpu::core_id` reads).
//! - [`prepare`] (`start::snapshot`): copy the blob, patch the page, make it
//!   executable, record the BSP's CR0/CR4/EFER/XCR0 and IDTR for the cores
//!   to copy.//! - [`wake`] (`start::wake`): the first call starts every target at once
//!   (one 10 ms INIT gap for all of them, smpboot's module docs) and waits
//!   until each started core has left the page; then the page goes back to
//!   RW and non-executable.
//! - `x86_secondary_entry`: the 64-bit entry the trampoline jumps to. It
//!   makes the core look like the BSP (control registers, PAT, its own
//!   GDT/TSS/IST stacks, the shared IDT, GS and TSC_AUX) and calls the
//!   kernel's `secondary_main(core)` - smp_early.rs during stage 1, the
//!   shared smp.rs once the scheduler is on.
//!
//! Which cores: the MADT's (stage 1 step 7 calls [`set_targets`] with the
//! usable APIC ids other than the BSP's). Until it does, [`wake`] starts
//! "all excluding self" with the shorthand: the trampoline's claim counter
//! numbers cores in arrival order either way, and a fourth claimant parks.
//!
//! Costs, all on core 0 once per boot: ~10.2 ms of bounded spinning in the
//! SIPI sequence (smpboot), the check-in wait (microseconds once a core is
//! up), two 4 KiB TLB-flushed protection changes. Nothing here runs again.

use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use super::{apic, cpu, cr, gdt, idt, memmap, msr, paging, smpboot};

/// Kernel cores: the 5070 has four, and the shared smp.rs agrees.
pub const MAX_CORES: usize = 4;

/// Guard + stack, per stack: the `.stacks` layout's stride (link-wyse.ld).
const STACK_STRIDE: u64 = 0x1_1000;

unsafe extern "C" {
    static __core_stacks: u8;
    static __entry_stacks: u8;
    static __ist_area: u8;
    static __core0_guard: u8;
    static __core0_main_guard: u8;
    static __ist2_core0_guard: u8;
    static __ist3_core0_guard: u8;
    static __emergency_guard: u8;
    static __emergency_stack_top: u8;
    static __stack_top: u8;
    /// The kernel's per-core entry: smp_early.rs in stage 1, smp.rs after.
    fn secondary_main(core: u64) -> !;
}

/// One GDT+TSS per secondary core; core 0's lives in exception.rs.
static mut GDTS: [MaybeUninit<gdt::GdtTss>; MAX_CORES - 1] = [const { MaybeUninit::uninit() }; MAX_CORES - 1];

/// Every core's GS area, core 0 included: gs:[0] is the area's own address,
/// gs:[8] the core number, gs:[16] the stack top (gdt.rs offsets).
static mut PERCORE: [gdt::PerCore; MAX_CORES] = [gdt::PerCore {
    self_ptr: 0,
    core: 0,
    stack_top: 0,
    syscall_rsp: 0,
    task: 0,
    _spare: [0; 3],
}; MAX_CORES];

/// The trampoline page, 0 until [`reserve`] finds one.
static PAGE: AtomicU64 = AtomicU64::new(0);
/// What the BSP runs with, for the secondaries to copy (see [`prepare`]).
static BSP_CR0: AtomicU64 = AtomicU64::new(0);
static BSP_CR4: AtomicU64 = AtomicU64::new(0);
static BSP_EFER: AtomicU64 = AtomicU64::new(0);
/// IA32_APIC_BASE as the boot core left it, carried to every AP: a core
/// coming out of INIT has the enable and (for x2APIC) extension bits clear,
/// and an MSR access to the 0x8xx range without them is a #GP.
static BSP_APIC_BASE: AtomicU64 = AtomicU64::new(0);
static BSP_XCR0: AtomicU64 = AtomicU64::new(0);
static BSP_IDT_BASE: AtomicU64 = AtomicU64::new(0);
static BSP_IDT_LIMIT: AtomicU32 = AtomicU32::new(0);
/// APIC ids from the MADT (step 7); empty means "all excluding self".
static TARGETS: [AtomicU32; MAX_CORES - 1] = [const { AtomicU32::new(u32::MAX) }; MAX_CORES - 1];
static N_TARGETS: AtomicUsize = AtomicUsize::new(0);
/// Cores that reached `x86_secondary_entry` and left the page.
static ARRIVED: AtomicUsize = AtomicUsize::new(0);
/// Cores whose trampoline ready flag rose; the result of the one start.
static STARTED: AtomicUsize = AtomicUsize::new(0);
/// 0 not yet started, 1 started (whatever came up).
static DONE: AtomicUsize = AtomicUsize::new(0);
static STRAGGLERS: AtomicUsize = AtomicUsize::new(0);

/// Highest 4 KiB page of conventional memory in [0x1000, 0x9F000); pure,
/// host-tested in tools/x86paging-host.
pub use super::tramp_page::pick_page;

/// Pick the trampoline page from the UEFI map and take it out of `map`'s
/// free ranges, so neither the boot slab nor the heap can be handed it.
/// Call from the entry, before the free ranges are given to anyone.
pub fn reserve(bytes: &[u8], stride: usize, map: &mut memmap::MemoryMap) -> Option<u64> {
    let page = pick_page(bytes, stride)?;
    map.exclude(page, page + 0x1000);
    PAGE.store(page, Ordering::Relaxed);
    Some(page)
}

/// The MADT's usable APIC ids, the BSP's own excluded (stage 1 step 7).
pub fn set_targets(ids: &[u32]) {
    let n = ids.len().min(MAX_CORES - 1);
    for (slot, &id) in TARGETS.iter().zip(ids.iter()) {
        slot.store(id, Ordering::Relaxed);
    }
    N_TARGETS.store(n, Ordering::Release);
}

/// The entry stack: what a trap or SYSCALL from ring 3 switches to, and
/// what the TSS carries in rsp0 for the same purpose. It cannot be the
/// core's running kernel stack: a ring-3 entry happens with the
/// scheduler parked on that stack above the point that entered user
/// mode, and pushing the entry frame at the stack top would overwrite
/// exactly those frames. 8 KiB per core, guard page below, in `.stacks`.
pub fn entry_stack_top(core: usize) -> u64 {
    core::ptr::addr_of!(__entry_stacks) as u64 + core as u64 * ENTRY_STRIDE + ENTRY_STRIDE
}

/// The guard page below entry stack `core`.
fn entry_stack_guard(core: usize) -> u64 {
    core::ptr::addr_of!(__entry_stacks) as u64 + core as u64 * ENTRY_STRIDE
}

/// One entry stack slot: a 4 KiB guard page and 8 KiB of stack. It must
/// be a whole number of pages: KernelMap.holes unmaps every page a guard
/// range touches, so a guard that does not start on a page boundary takes
/// out the first page of the stack above it (the old 0x2100 stride left
/// cores 1..3 with a stack whose live page was unmapped, and the first
/// SYSCALL on core 1 double-faulted as "stack overflow on core 1").
/// Must match `4 * 0x3000` in link-wyse.ld.
const ENTRY_STRIDE: u64 = 0x3000;
const _: () = assert!(ENTRY_STRIDE.is_multiple_of(GUARD) && ENTRY_STRIDE > GUARD);

/// The stack top of kernel core `core` (1..MAX_CORES): `.stacks` packs
/// guard + 64 KiB per secondary in claim order.
pub fn stack_top(core: usize) -> u64 {
    core::ptr::addr_of!(__core_stacks) as u64 + (core as u64 - 1) * STACK_STRIDE + STACK_STRIDE
}

/// The guard page below kernel core `core`'s stack: unmapped in the kernel
/// map (KernelMap.holes), so a runaway stack faults cleanly instead of
/// eating the neighbouring core's stack. Core 0's guard carries the 512 KiB
/// alignment the trap code identifies it by.
pub fn stack_guard(core: usize) -> u64 {
    match core {
        0 => core::ptr::addr_of!(__core0_main_guard) as u64,
        1.. => core::ptr::addr_of!(__core_stacks) as u64 + (core as u64 - 1) * STACK_STRIDE,
    }
}

/// Top of IST stack `slot` (0 = DF, 1 = NMI, 2 = MC) of core `core`.
pub fn ist_top(core: usize, slot: usize) -> u64 {
    core::ptr::addr_of!(__ist_area) as u64
        + ((core - 1) * 3 + slot) as u64 * STACK_STRIDE
        + STACK_STRIDE
}

/// Every guard page the `.stacks` region holds, as (start, end) ranges:
/// the four core stacks, the emergency stack, and all fifteen IST stacks.
/// Entry hands these to KernelMap.holes; the linker script owns the order.
pub fn guard_holes() -> [(u64, u64); 21] {
    let g = |s: *const u8| s as u64;
    let mut out = [(0u64, 0u64); 21];
    out[0] = (g(&raw const __core0_main_guard), g(&raw const __core0_main_guard) + GUARD);
    out[1] = (g(&raw const __core0_guard), g(&raw const __core0_guard) + GUARD);
    out[2] = (g(&raw const __ist2_core0_guard), g(&raw const __ist2_core0_guard) + GUARD);
    out[3] = (g(&raw const __ist3_core0_guard), g(&raw const __ist3_core0_guard) + GUARD);
    for core in 1..MAX_CORES {
        out[4 + core - 1] = (stack_guard(core), stack_guard(core) + GUARD);
    }
    out[7] = (g(&raw const __emergency_guard), g(&raw const __emergency_guard) + GUARD);
    let ist = g(&raw const __ist_area);
    for i in 0..9 {
        out[8 + i] = (ist + i as u64 * STACK_STRIDE, ist + i as u64 * STACK_STRIDE + GUARD);
    }
    for i in 0..4 {
        out[17 + i] = (entry_stack_guard(i), entry_stack_guard(i) + GUARD);
    }
    out
}

const GUARD: u64 = 0x1000;

/// Per-core state the BSP sets for itself: GS bases and TSC_AUX = 0.
///
/// # Safety
/// Core 0 only, after its GDT is loaded (the segment reload zeroes the GS
/// bases this then sets).
pub unsafe fn init_boot_core() {
    unsafe { init_core(0, entry_stack_top(0)) };
}

/// GS bases on this core's [`gdt::PerCore`], and IA32_TSC_AUX = `core` so
/// `rdtscp`/`rdpid` answer the kernel core number.
///
/// # Safety
/// On core `core` itself, once, after its GDT is loaded.
pub unsafe fn init_core(core: usize, stack_top: u64) {
    unsafe {
        let area = core::ptr::addr_of_mut!(PERCORE[core]);
        (*area).self_ptr = area as u64;
        (*area).core = core as u64;
        (*area).stack_top = stack_top;
        // The IST stub's GS compare finds this address without GS (idt.rs).
        // Written before the GS bases so no IST vector can arrive with the
        // table not yet holding this core's entry.
        idt::X86_PERCORE_BASES[core].store(area as u64, Ordering::Relaxed);
        // The IST stub's base table is as wide as the core count.
        const _IST_TABLE: () = assert!(idt::X86_PERCORE_BASES.len() == MAX_CORES);
        gdt::set_kernel_gs(area as u64);
        if cpu::cpuid(0x8000_0001, 0).3 & (1 << 27) != 0 || cpu::has_rdpid() {
            msr::wrmsr(msr::IA32_TSC_AUX, core as u64);
        }
    }
}

/// A frame pool for the one protection change: a 2 MiB or 1 GiB mapping
/// covering the page is split with these, never with the heap. The kernel
/// image is identity-mapped, so a static's address is its physical address.
#[repr(C, align(4096))]
struct Frame([u64; 512]);
const FRAME_COUNT: usize = 2;
static mut FRAMES: [Frame; FRAME_COUNT] = [const { Frame([0; 512]) }; FRAME_COUNT];
/// One bit per static table, set while it is part of the walk. A bit and not the
/// counter this used to be: a table that came back was thrown away, so the third
/// split of a boot had no table left and `protect` failed with nothing to say.
/// Two is enough because `protect` never has two splits live at once, and a
/// table stays in the tree only while the split it made does.
static FRAMES_USED: AtomicUsize = AtomicUsize::new(0);

struct Pool;

impl paging::Backend for Pool {
    fn take(&mut self) -> Option<u64> {
        for i in 0..FRAME_COUNT {
            let bit = 1usize << i;
            // A set bit we did not set is somebody else's table; the OR leaves it
            // set, so this neither claims it nor clears it.
            if FRAMES_USED.fetch_or(bit, Ordering::AcqRel) & bit != 0 {
                continue;
            }
            return Some(unsafe { core::ptr::addr_of!(FRAMES[i]) } as u64);
        }
        None
    }
    fn give(&mut self, _frame: u64) {
        // Frames are never recycled. The mapper calls `give` for any table it
        // decides has emptied, and it cannot know that this pool's frames are
        // statics that a split in the kernel's own root still links: clearing the
        // bit let the next `take` hand back a live table, `protect` zeroed it, and
        // the 2 MiB region holding BOOT_SLAB - the kernel root's own page - went
        // not-present in every table that cloned it. That is the 12-second triple
        // fault of 14 Dec, seen as `#PF IP=Task::resume CR2=entry::BOOT_SLAB+0x7f8`.
        // Two splits are never live at once (see `FRAME_COUNT`), so the pool does
        // not need the frames back; a `protect` that really does need a third gets
        // `NoFrames` and says so.
    }
    fn page(&self, frame: u64) -> *mut u64 {
        frame as *mut u64
    }
}

/// Change the rights of the trampoline page in the kernel map on this core.
///
/// The root is the kernel's own table, read by name, and never `cr3()`: a core
/// can be running a program when a rights change is asked for, and a mapper on
/// that CR3 would change the rights in the program's *clone* of the kernel half.
/// The boot entry would stay read-only where the cores must execute, and the
/// program would gain an executable mapping onto firmware memory it never asked
/// for. Both are wrong in a way no later check catches.
fn protect(page: u64, prot: paging::Prot) -> bool {
    let gigabyte = cpu::cpuid(0x8000_0001, 0).3 & (1 << 26) != 0;
    let root = super::entry::KERNEL_CR3.load(Ordering::Relaxed) & !0xFFF;
    if root == 0 {
        crate::println!("ap: no kernel root yet, trampoline at {page:#x} stays as it is");
        return false;
    }
    let mut pool = Pool;
    let mut m = paging::Mapper::new(&mut pool, root, gigabyte);
    if let Err(e) = m.protect(page, prot) {
        // NoFrames here means both static tables are live in a split, which is
        // the failure the old code hid by returning a bare false.
        crate::println!("ap: trampoline at {page:#x} not writable: {e:?}");
        return false;
    }
    true
}

/// Read-write-execute for the few milliseconds the cores run from the page:
/// they execute its 64-bit leg and write its claim counter and ready flags
/// with paging on, under the kernel's CR3.
const TRAMPOLINE: paging::Prot = paging::Prot::new(paging::Cache::WriteBack, true, true);

/// `start::snapshot`: copy and patch the page, make it executable, record
/// what the secondaries copy from the BSP. Returns false (and nothing can
/// be woken) without a page, with a CR3 at or above 4 GiB, or when the
/// APIC is not running.
pub fn prepare() -> bool {
    let page = PAGE.load(Ordering::Relaxed);
    if page == 0 || DONE.load(Ordering::Acquire) != 0 {
        return false;
    }
    if apic::kind() == apic::Kind::Disabled {
        // The ICR is how cores are started; step 8 brings the APIC up. A
        // boot without it is a one-core boot, not a hang.
        let caps = apic::TimerCaps::from_cpuid(cpu::cpuid(1, 0).2, cpu::cpuid(6, 0).0);
        if unsafe { apic::init(caps) } == apic::Kind::Disabled {
            return false;
        }
    }
    let cr3 = cr::cr3() & !0xFFF;
    let blob = smpboot::blob();
    // Core 1..3 stacks in claim order, the shared emergency stack for a
    // fourth claimant (which parks at once in x86_secondary_entry). Each is
    // the top minus 8: the trampoline jumps, it does not call, and the SysV
    // ABI wants RSP + 8 16-byte aligned at a function's first instruction.
    let stacks = [
        stack_top(1) - 8,
        stack_top(2) - 8,
        stack_top(3) - 8,
        core::ptr::addr_of!(__emergency_stack_top) as u64 - 8,
    ];
    let entry = x86_secondary_entry as *const () as u64;
    let bytes = unsafe { core::slice::from_raw_parts_mut(page as *mut u8, 0x1000) };
    bytes.fill(0);
    bytes[..blob.len()].copy_from_slice(blob);
    if !smpboot::patch(bytes, page, cr3, entry, &stacks) {
        return false;
    }
    unsafe {
        BSP_CR0.store(cr::cr0(), Ordering::Relaxed);
        {
            // APs boot through a trampoline that loads CR3 untagged, so
            // they must not run with PCIDE; the per-core probe in the mm
            // layer reads the live bit and keeps each core consistent.
            let mut v = cr::cr4();
            v &= !cr::CR4_PCIDE;
            BSP_CR4.store(v, Ordering::Relaxed);
        }
        BSP_EFER.store(msr::rdmsr(msr::IA32_EFER), Ordering::Relaxed);
        BSP_APIC_BASE.store(msr::rdmsr(msr::IA32_APIC_BASE), Ordering::Relaxed);
        if cr::cr4() & cr::CR4_OSXSAVE != 0 {
            BSP_XCR0.store(cr::xgetbv(0), Ordering::Relaxed);
        }
        let mut idtr = gdt::DtPointer { limit: 0, base: 0 };
        core::arch::asm!("sidt [{}]", in(reg) &mut idtr, options(nostack, preserves_flags));
        BSP_IDT_BASE.store(idtr.base, Ordering::Relaxed);
        BSP_IDT_LIMIT.store(idtr.limit as u32, Ordering::Relaxed);
    }
    // Published before the page is made executable and before any IPI.
    core::sync::atomic::fence(Ordering::SeqCst);
    let ok = protect(page, TRAMPOLINE);
    PREPARED.store(ok, Ordering::Release);
    ok
}

/// Set once the page holds a patched trampoline and is executable; no core
/// is ever signalled without it.
static PREPARED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// `start::wake(core)`: the first call starts every target and waits for
/// them; every call answers whether `core` came up to its entry.
pub fn wake(core: usize) -> bool {
    if core == 0 || core >= MAX_CORES || !PREPARED.load(Ordering::Acquire) {
        return false;
    }
    if DONE.swap(1, Ordering::AcqRel) == 0 {
        start_all();
    }
    core <= STARTED.load(Ordering::Acquire)
}

fn start_all() {
    let page = PAGE.load(Ordering::Relaxed);
    if page == 0 {
        return;
    }
    let tsc_hz = super::timer::freq();
    let n = N_TARGETS.load(Ordering::Acquire);
    let up = if n > 0 {
        let mut ids = [0u32; MAX_CORES - 1];
        for (d, s) in ids.iter_mut().zip(TARGETS.iter()) {
            *d = s.load(Ordering::Relaxed);
        }
        let flags = cpu::irq_save();
        let up = unsafe { smpboot::start_all(&ids[..n], page, tsc_hz, 100_000) };
        cpu::irq_restore(flags);
        up as usize
    } else {
        let flags = cpu::irq_save();
        let up = unsafe { start_broadcast(page, tsc_hz, 100_000) };
        cpu::irq_restore(flags);
        up
    };
    let up = up.min(MAX_CORES - 1);
    // Every started core leaves the page within a few instructions of its
    // ready flag; wait for that (bounded) before taking execute away.
    let deadline = super::timer::now().saturating_add(tsc_hz / 100);
    while ARRIVED.load(Ordering::Acquire) < up && super::timer::now() < deadline {
        core::hint::spin_loop();
    }
    let arrived = ARRIVED.load(Ordering::Acquire);
    STARTED.store(arrived.min(up), Ordering::Release);
    // Execute comes off the page only once every core that was sent the
    // start-up signal has left it. A core whose thread the host stalls past
    // the bounds above (seen under heavy emulator load) can still be running
    // the trampoline, and with paging on and the page no-execute its next
    // fetch faults before it has an IDT: a triple fault, which takes the
    // whole machine down. Such a core is left to arrive late instead (it
    // joins the scheduler when it does), and the page stays as it is for this
    // boot. The targeted start knows how many it signalled; the broadcast
    // fallback only knows the ready flags. Cost: none on the normal path.
    let signalled = if n > 0 { n } else { up };
    if arrived >= signalled {
        protect(page, paging::Prot::RAM);
    } else {
        STRAGGLERS.store(signalled - arrived, Ordering::Relaxed);
    }
}

/// Cores sent the start-up signal that had not reached the kernel when
/// [`start_all`] finished waiting; non-zero means the start-up page was
/// left executable for this boot (see there).
pub fn stragglers() -> usize {
    STRAGGLERS.load(Ordering::Relaxed)
}

/// The SDM sequence with the "all excluding self" shorthand, for a boot
/// that has not read the MADT yet. Counts ready flags until `timeout_us`
/// passes or MAX_CORES - 1 are up.
///
/// # Safety
/// As [`smpboot::start_all`].
unsafe fn start_broadcast(page: u64, tsc_hz: u64, timeout_us: u64) -> usize {
    let page_no = (page >> 12) as u32;
    core::sync::atomic::fence(Ordering::SeqCst);
    apic::send_init_others();
    spin_us(10_000, tsc_hz);
    apic::send_startup_others(page_no);
    spin_us(200, tsc_hz);
    apic::send_startup_others(page_no);
    let ready = |i: usize| unsafe {
        core::ptr::read_volatile((page + smpboot::P_READY as u64 + i as u64 * 8) as *const u64) != 0
    };
    let deadline = super::timer::now().saturating_add(timeout_us.saturating_mul(tsc_hz) / 1_000_000);
    loop {
        let up = (0..MAX_CORES - 1).filter(|&i| ready(i)).count();
        if up == MAX_CORES - 1 || super::timer::now() > deadline {
            return up;
        }
        core::hint::spin_loop();
    }
}

/// Bounded TSC spin, as smpboot's.
fn spin_us(us: u64, tsc_hz: u64) {
    let want = us.saturating_mul(tsc_hz) / 1_000_000;
    let t0 = super::timer::now();
    while super::timer::now().wrapping_sub(t0) < want {
        core::hint::spin_loop();
    }
}

/// The trampoline's jump target: `claim` (EDI) is the arrival order, so the
/// kernel core number is `claim + 1`. Runs on the core's own stack with the
/// trampoline's flat GDT, the kernel's CR3 and interrupts off.
#[unsafe(no_mangle)]
extern "C" fn x86_secondary_entry(claim: u64) -> ! {
    let core = claim as usize + 1;
    if core >= MAX_CORES {
        park();
    }
    unsafe {
        // Look like the BSP: CR4 first (PGE, FSGSBASE, OSXSAVE, SMEP, ...),
        // then XCR0 if XSAVE is on, then EFER (SCE), then CR0 (NE, ...).
        cr::write_cr4(BSP_CR4.load(Ordering::Relaxed));
        if BSP_CR4.load(Ordering::Relaxed) & cr::CR4_OSXSAVE != 0 {
            cr::xsetbv(0, BSP_XCR0.load(Ordering::Relaxed));
        }
        msr::wrmsr(msr::IA32_EFER, BSP_EFER.load(Ordering::Relaxed));
        // Carry the BSP's LAPIC base (in case the firmware relocated it) but
        // leave both enable bits down: x2APIC mode is per logical processor
        // and the SDM forbids jumping from disabled straight to extended -
        // apic::init_core raises EN, then EXTCD, in order, on this core.
        msr::wrmsr(msr::IA32_APIC_BASE, BSP_APIC_BASE.load(Ordering::Relaxed) & !0xC00);
        cr::write_cr0(BSP_CR0.load(Ordering::Relaxed));
        paging::load_pat();
        // Its own GDT/TSS and IST stacks; the IDT is everyone's. The IST
        // stacks live in `.stacks`, each behind its own guard page: two
        // cores taking an NMI at once must not share a stack.
        let i = core - 1;
        let slot = core::ptr::addr_of_mut!(GDTS[i]);
        let ist = [ist_top(core, 0), ist_top(core, 1), ist_top(core, 2)];
        (*slot).write(gdt::GdtTss::new(
            slot as u64,
            entry_stack_top(core),
            [ist[0], ist[1], ist[2]],
        ));
        (*slot).assume_init_ref().load();
        let idtr = gdt::DtPointer {
            limit: BSP_IDT_LIMIT.load(Ordering::Relaxed) as u16,
            base: BSP_IDT_BASE.load(Ordering::Relaxed),
        };
        core::arch::asm!("lidt [{}]", in(reg) &idtr, options(nostack, preserves_flags));
        init_core(core, entry_stack_top(core));
        super::user::init_user();
        super::pstate::begin(core);
        // This core never touches the page again: drop its translation
        // before the BSP takes execute away, so no stale one survives here.
        cr::invlpg(PAGE.load(Ordering::Relaxed));
    }
    // Publish this core's own APIC id under its kernel index before it
    // counts as arrived: the index is arrival order, which need not be the
    // MADT order the boot core assumed (see `entry::record_apic_id`).
    super::entry::record_apic_id(core, own_apic_id());
    ARRIVED.fetch_add(1, Ordering::AcqRel);
    unsafe { secondary_main(core as u64) }
}

/// This core's APIC id from CPUID, which needs no enabled local APIC: leaf
/// 0Bh's x2APIC id where the leaf answers, else leaf 1's initial APIC id. The
/// MADT lists the same ids, and the interrupt tables keep the low eight bits.
fn own_apic_id() -> u8 {
    if cpu::cpuid(0, 0).0 >= 0xB {
        let (_, ebx, _, edx) = cpu::cpuid(0xB, 0);
        if ebx & 0xffff != 0 {
            return edx as u8;
        }
    }
    (cpu::cpuid(1, 0).1 >> 24) as u8
}

/// A core with no kernel slot: masked, halted for good.
fn park() -> ! {
    loop {
        unsafe { core::arch::asm!("cli", "hlt", options(nomem, nostack)) };
    }
}
