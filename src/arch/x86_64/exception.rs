//! Trap frame, fault and user-memory interface on x86_64. Stage 1: the SYSCALL
//! and fixup paths (step 6) replace the minima marked STAGE below; the shape
//! of the interface is docs/arch.md and is final. The entry stubs and the
//! gate tables are the gdt and idt modules' (other agents); this file owns
//! the per-core data (GDT/TSS/IST stacks, the table instance), the vector
//! plan, and `x86_trap` - the C callee the stubs jump to, which reports like
//! the ARM vector table does.

use super::{gdt, idt};
use core::mem::MaybeUninit;
use core::sync::atomic::Ordering;


unsafe extern "C" {
    static __stack_top: u8;
    static __ist1_core0: u8;
    static __ist2_core0: u8;
    static __ist3_core0: u8;
    static __fixup_start: u64;
    static __fixup_end: u64;
}

/// IST1: double fault, IST2: NMI, IST3: machine check. Faults that arrive on
/// a stack already exhausted must land somewhere mapped, so each is 16 KiB
/// of its own in `.stacks`, each directly above its own unmapped guard page
/// (link-wyse.ld): an IST stack that overflows trips #DF the same way a
/// core stack does.
const IST_BYTES: u64 = 0x4000;

/// One GDT+TSS per core (step 9 gives the APs their own copies); core 0's
/// here, runtime-initialised because the TSS descriptor must embed the
/// struct's own address.
static mut GDT0: MaybeUninit<gdt::GdtTss> = MaybeUninit::uninit();

/// One IDT for every core: the gates name code and privileges only, nothing
/// per-core lives in them (idt.rs).
static mut IDT0: idt::Idt = idt::Idt::empty();

fn ist_top(s: *const u8) -> u64 {
    s as u64 + IST_BYTES
}

/// The IST slot a vector runs on, 0 to keep the interrupted stack.
const fn ist_for(vector: usize) -> u8 {
    match vector {
        idt::EXC_DF => 1,
        idt::EXC_NMI => 2,
        idt::EXC_MC => 3,
        _ => 0,
    }
}

/// Load this core's GDT/TSS and the shared IDT. Called once per core, before
/// anything can trap, from the same place the ARM layer loads its vectors.
pub fn init() {
    unsafe {
        let gdt0 = core::ptr::addr_of_mut!(GDT0);
        let tss = gdt::GdtTss::new(
            gdt0 as u64,
            super::ap::entry_stack_top(0),
            [
                ist_top(core::ptr::addr_of!(__ist1_core0)),
                ist_top(core::ptr::addr_of!(__ist2_core0)),
                ist_top(core::ptr::addr_of!(__ist3_core0)),
            ],
        );
        (*gdt0).write(tss);
        (*gdt0).assume_init_ref().load();
        let table = &mut *core::ptr::addr_of_mut!(IDT0);
        for v in 0..32 {
            // DPL 3 exactly where a software INT n from ring 3 is legal
            // and wanted (#BP, #OF); see exception_gate_dpl. Hardware
            // faults reach their gates whatever this says.
            table.set(v, idt::stub(v), ist_for(v), super::user::exception_gate_dpl(v));
        }
        // Device vectors (step 8) and the spurious slot all enter the same
        // common stub; which is which is the frame's vector, not the gate.
        for v in idt::FIRST_DEVICE..=255 {
            table.set(v, idt::stub(v), 0, 0);
        }
        table.load();
    }
}

/// The vector state of the kernel code a ring-0 trap interrupted, held on the
/// trap's own stack and put back when the trap returns.
///
/// The kernel is built with SSE, so the code a trap interrupts may hold a live
/// value in an XMM register at any instruction: a 16-byte move of a `Vec`'s
/// capacity and pointer, a struct copy, a zeroing. The handlers that run next
/// are Rust built the same way, and the first one that zeroes or copies a
/// struct overwrites that register; the interrupted code then stores what the
/// handler left. That was the Wyse desktop crash of 14 Dec: a pty read's `Vec`
/// reached `Task::write` with a null pointer and a non-zero length, about one
/// login in eight in QEMU and four in ten with HD Audio's extra interrupts.
///
/// FXSAVE covers XMM0-15 and MXCSR (and the x87 state, which the kernel does
/// not use). The area is uninitialised on purpose: zeroing it would itself be
/// an SSE store before the save. Cost: one FXSAVE and one FXRSTOR per ring-0
/// trap, about 100 to 150 cycles together, under 0.1 us on the J5005.
#[repr(C, align(16))]
struct KernelFx([u8; 512]);

struct SavedXmm(core::mem::MaybeUninit<KernelFx>);

impl SavedXmm {
    /// Must run before any vector instruction in the trap path, and with
    /// CR0.TS clear (FXSAVE raises #NM otherwise).
    #[inline(always)]
    fn save() -> Self {
        let mut area = core::mem::MaybeUninit::<KernelFx>::uninit();
        unsafe { core::arch::asm!("fxsave64 [{}]", in(reg) area.as_mut_ptr(), options(nostack, preserves_flags)) };
        SavedXmm(area)
    }
}

impl Drop for SavedXmm {
    #[inline(always)]
    fn drop(&mut self) {
        unsafe { core::arch::asm!("fxrstor64 [{}]", in(reg) self.0.as_ptr(), options(nostack, preserves_flags)) };
    }
}

/// The user register frame, the trap kinds and the resumer all live in
/// `user.rs` (Stage 3 step 1): the frame is the AArch64-shaped `Regs` with
/// an x86 tail the entry assembly reads at fixed offsets, the kinds are
/// the two the resumer switches on for a user trap, and `enter` leaves by
/// SYSRET or IRETQ however the task got in. Re-exported under the names
/// the shared code already uses (docs/arch.md).
pub use super::user::{enter, kind_name, Regs, KIND_IRQ_EL0, KIND_SYNC_EL0};

/// STAGE (step 6): the IDT handler counts INT3 like the ARM vector table
/// does; the self-test reads this count.
static BP_COUNT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static DB_COUNT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn breakpoints() -> u64 {
    BP_COUNT.load(Ordering::Relaxed)
}

/// A device interrupt taken in ring 3, waiting for `x86_user_irq_drain`:
/// the vector plus one, 0 for none. Interrupts stay masked from the trap
/// to the drain, so a core holds at most one.
static USER_IRQ: [core::sync::atomic::AtomicU64; crate::smp::MAX_CORES] =
    [const { core::sync::atomic::AtomicU64::new(0) }; crate::smp::MAX_CORES];

/// One interrupt vector, answered: the shootdown is the one vector the
/// memory management answers itself (the ranges it names are in the mmu's
/// own boxes, and the flush must be done before the end of interrupt so the
/// core that removed the mappings can release the frames on this core's
/// answer; the irq layer's table is not asked, so it is not counted among
/// the unclaimed ones). Everything else goes to the irq layer, which runs
/// the handler and ends the interrupt; an unclaimed one is counted there,
/// not fatal. (A reserved-vector gate never fires: the processor raises
/// reserved as #UD.)
fn dispatch_irq(vector: u64) {
    if vector == crate::irq::x86::VEC_SHOOTDOWN as u64 {
        super::mmu::on_shootdown();
        super::apic::eoi();
        return;
    }
    crate::irq::handle(vector as usize);
}

/// Called by `x86_user_trap_exit` on the scheduler's stack, interrupts
/// masked, after a ring-3 trap and before the resumer sees its kind: runs
/// the device interrupt that trap took, if it was one. Costs one atomic
/// swap when there is none.
///
/// # Safety
/// Called only from `x86_user_trap_exit`, on this core, interrupts masked.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn x86_user_irq_drain() {
    let v = USER_IRQ[super::cpu::core_id()].swap(0, Ordering::Relaxed);
    if v != 0 {
        dispatch_irq(v - 1);
    }
}

/// Called from the assembly stub with the frame it built, on the interrupted
/// kernel stack (or the IST stack for DF/NMI/MC). Everything here runs with
/// interrupts still masked by the interrupt-gate entry.
///
/// A fault whose RIP is in the .fixup table was asked for by a guarded
/// access (probe_faults): the saved rip moves to the recovery label and the
/// stub returns normally. Every other fault is reported and stops, matching
/// the ARM vector table's fatal path.
///
/// # Safety
/// Called only from the assembly stub with a pointer to the live frame it
/// built; editing the frame changes the registers and rip the stub restores.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn x86_trap(frame: *mut idt::TrapFrame) -> u64 {
    let f = unsafe { &*frame };
    // Ring 3 first, before any code that may use a vector register: the
    // kernel is built with SSE. Either the task's FP state is live in the
    // hardware (it used FP since `enter`, TS is clear), and `user_trap`
    // saves it as its first act, or it is still in the task's image (TS is
    // set), and clearing TS is all the kernel needs.
    if f.cs & 3 == 3 {
        // #NM is the first FPU use since the last switch, not an event to
        // report: load the task's image and let the IRETQ retry the
        // instruction, which is now a normal SSE instruction on a live
        // area. The resumer never sees it, and no Rust code may touch a
        // vector register between the restore and the IRETQ.
        if f.vector == 7 {
            let r = super::user::running_task();
            if !r.is_null() {
                unsafe { super::user::fpu_activate(r) };
            } else {
                unsafe { core::arch::asm!("clts", options(nomem, nostack)) };
            }
            return 0;
        }
        // An NMI interrupts whatever runs and is not the program's event. TS
        // stays as it was: if it is set the program's registers are not loaded
        // yet, and its first use of them has to trap.
        if f.vector == idt::EXC_NMI as u64 {
            return 0;
        }
        unsafe { core::arch::asm!("clts", options(nomem, nostack)) };
        // Everything else goes back to the resumer, as on the Pi: the
        // stub leaves through `x86_user_trap_exit` into the scheduler.
        // A device interrupt is answered there, on the scheduler's stack
        // with interrupts still masked, before the resumer sees the kind:
        // until its end of interrupt the local APIC holds every vector at
        // or below its priority on this core.
        let kind = unsafe { super::user::user_trap(f) };
        if f.vector >= 0x20 {
            USER_IRQ[super::cpu::core_id()].store(f.vector + 1, Ordering::Relaxed);
        }
        return kind;
    }
    // Lazy FPU means a kernel trap can arrive with CR0.TS set only in the
    // instants between `enter` setting it and ring 3, where no vector code
    // runs; a kernel SSE access there is a bug, but it is re-executable:
    // load the task's image (TS clear) and retry it.
    if super::cr::cr0() & super::cr::CR0_TS != 0 {
        // An NMI in those instants has nothing to do here, and loading anything
        // now would be loading it for the wrong task.
        if f.vector == idt::EXC_NMI as u64 {
            return 0;
        }
        unsafe { core::arch::asm!("clts", options(nomem, nostack)) };
        let r = super::user::running_task();
        if !r.is_null() {
            unsafe { super::user::fpu_activate(r) };
        }
        // A #NM from ring 0 is a vector access that raced the lazy window —
        // a kernel `println` taking an interrupt-trap or a scheduler hop
        // before ring 3 executed its first FP instruction. It is by
        // definition re-executable, and the area is live now, so retry it.
        if f.vector == 7 {
            return 0;
        }
    }
    // From here on Rust code may use vector registers: keep the interrupted
    // code's until the trap returns (the guard's drop restores them).
    let _xmm = SavedXmm::save();
    if f.vector == idt::EXC_BP as u64 {
        BP_COUNT.fetch_add(1, Ordering::Relaxed);
        arm_single_step(frame);
        return 0;
    }
    if f.vector == idt::EXC_NMI as u64 {
        arm_single_step(frame);
        return 0;
    }
    if f.vector == idt::EXC_DB as u64 {
        DB_COUNT.fetch_add(1, Ordering::Relaxed);
        unsafe { (*frame).rflags &= !0x100 };
        return 0;
    }
    // Step 8: everything from 0x20 up is an interrupt, not a fault
    // (see `dispatch_irq`).
    if f.vector >= 0x20 {
        dispatch_irq(f.vector);
        return 0;
    }
    if let Some(to) = fixup_for(f.rip) {
        unsafe { (*frame).rip = to };
        return 0;
    }
    let cr2 = super::cr::cr2();
    if f.vector == idt::EXC_DF as u64 {
        // #DF arrives on IST1 by construction, so the report can always be
        // made: an exhausted core stack trips its guard, the #PF entry
        // pushes onto the same dead stack, and the processor escalates.
        crate::console::print_unlocked(format_args!(
            "bramble: stack overflow on core {}\n",
            super::cpu::core_id()
        ));
        stop()
    }
    // Name the core and its data segments, page table root and stack in the
    // fatal line, so an entry path that left the wrong selector shows itself.
    let (es, ds, cr3, rsp): (u16, u16, u64, u64) = unsafe {
        let mut es: u32 = 0;
        let mut ds: u32 = 0;
        let mut cr3: u64 = 0;
        let mut rsp: u64 = 0;
        core::arch::asm!("movw %es, %ax", "movw %ds, %dx", out("ax") es, out("dx") ds, options(nomem, nostack, att_syntax));
        core::arch::asm!("mov rax, cr3", out("rax") cr3, options(nomem, nostack));
        core::arch::asm!("mov rax, rsp", out("rax") rsp, options(nomem, nostack));
        (es as u16, ds as u16, cr3, rsp)
    };
    crate::console::print_unlocked(format_args!(
        "bramble: exception {} err {:#x} at {:#x} (cr2 {:#x}) core {} es {:#x} ds {:#x} cr3 {:#x} rsp {:#x}\n",
        f.vector, f.error, f.rip, cr2, super::cpu::core_id(), es, ds, cr3, rsp
    ));
    fatal_trail(f);
    stop()
}

/// The end of a fatal report. The serial line has it by now; with the desktop
/// up the screen shows windows, so the console takes it back and draws the log
/// with the report in it. Once: a fault in the drawing must not come round.
fn stop() -> ! {
    static SHOWN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    if !SHOWN.swap(true, core::sync::atomic::Ordering::Relaxed) {
        crate::splash::stopped(format_args!("a fault in the kernel"));
        crate::console::restore_screen();
        crate::console::flush();
    }
    super::entry::halt()
}

/// The fatal line's second half: the argument registers (a fault inside a
/// shared routine such as memcpy is otherwise anonymous) and the kernel-text
/// words found on the interrupted stack, newest first, for addr2line. Runs
/// only on the way to a halt; a kernel-mode fault's stack is the core's own
/// mapped stack, and the scan stays within 32 words of it.
fn fatal_trail(f: &idt::TrapFrame) {
    unsafe extern "C" {
        static __kernel_start: u8;
        static __text_end: u8;
    }
    crate::console::print_unlocked(format_args!(
        "bramble: regs rdi {:#x} rsi {:#x} rdx {:#x} rcx {:#x} rbp {:#x} sp {:#x}\n",
        f.rdi, f.rsi, f.rdx, f.rcx, f.rbp, f.rsp
    ));
    if f.cs & 3 != 0 || f.rsp == 0 || f.rsp & 7 != 0 {
        return;
    }
    let lo = core::ptr::addr_of!(__kernel_start) as u64;
    let hi = core::ptr::addr_of!(__text_end) as u64;
    let mut found = [0u64; 12];
    let mut n = 0;
    // Read no further than the end of the page rsp is in: the page above may
    // be a stack's guard (or the next stack's), and a fault here would bury
    // the report it is writing. A page-aligned rsp is an empty stack whose
    // top word lies in the page above, so that case reads nothing.
    let in_page = f.rsp & 0xFFF;
    let room = if in_page == 0 { 0 } else { (0x1000 - in_page) / 8 };
    for i in 0..room.min(32) {
        let word = unsafe { core::ptr::read_volatile((f.rsp + i * 8) as *const u64) };
        if (lo..hi).contains(&word) && n < found.len() {
            found[n] = word;
            n += 1;
        }
    }
    crate::console::print_unlocked(format_args!("bramble: stack text {:x?}\n", &found[..n]));
}

/// Guard-table lookup: pairs of (faulting rip, recovery rip), 4 KiB max.
fn fixup_for(rip: u64) -> Option<u64> {
    let start = core::ptr::addr_of!(__fixup_start) as u64;
    let end = core::ptr::addr_of!(__fixup_end) as u64;
    let mut at = start;
    while at + 16 <= end {
        let from = unsafe { core::ptr::read_unaligned(at as *const u64) };
        let to = unsafe { core::ptr::read_unaligned((at + 8) as *const u64) };
        if from == rip {
            return Some(to);
        }
        at += 16;
    }
    None
}

/// Any trap may be the return a caller has been waiting for: if a step was
/// armed, set TF on this frame so exactly the next instruction traps #DB.
fn arm_single_step(frame: *mut idt::TrapFrame) {
    if SS_ARMED.swap(false, Ordering::Relaxed) {
        unsafe { (*frame).rflags |= 0x100 };
    }
}

/// The access was a deliberate probe with a fixups registered: recover and
/// report, do not stop. Returns true when it faulted, like the ARM layer:
/// callers use it to decide a device is not there. The write probe stores
/// back what it loaded, so it is non-destructive, at byte width when the
/// address is not qword aligned, like ARM's does.
pub fn probe_faults(addr: u64, write: bool) -> bool {
    let mut faulted: u64;
    if write && addr & 7 == 0 {
        unsafe {
            core::arch::asm!(
                "2: mov {t}, qword ptr [{p}]",
                "3: mov qword ptr [{p}], {t}",
                "   mov {v}, 0",
                "   jmp 6f",
                "5: mov {v}, 1",
                "6:",
                ".pushsection .fixup,\"a\"",
                ".quad 2b, 5b",
                ".quad 3b, 5b",
                ".popsection",
                p = in(reg) addr,
                t = lateout(reg) _,
                v = lateout(reg) faulted,
                options(nostack)
            )
        }
    } else if write {
        unsafe {
            core::arch::asm!(
                "2: mov al, byte ptr [{p}]",
                "3: mov byte ptr [{p}], al",
                "   mov {v}, 0",
                "   jmp 6f",
                "5: mov {v}, 1",
                "6:",
                ".pushsection .fixup,\"a\"",
                ".quad 2b, 5b",
                ".quad 3b, 5b",
                ".popsection",
                p = in(reg) addr,
                lateout("rax") _,
                v = lateout(reg) faulted,
                options(nostack)
            )
        }
    } else {
        unsafe {
            core::arch::asm!(
                "2: mov {t}, qword ptr [{p}]",
                "   mov {v}, 0",
                "   jmp 4f",
                "3: mov {v}, 1",
                "4:",
                ".pushsection .fixup,\"a\"",
                ".quad 2b, 3b",
                ".popsection",
                p = in(reg) addr,
                t = lateout(reg) _,
                v = lateout(reg) faulted,
                options(nostack)
            )
        }
    }
    faulted != 0
}

/// Whether the running program may itself read (or write) every page of
/// `addr .. addr + len`. The Pi's `ldtr`/`sttr` ask the processor that question;
/// x86 has no such instruction, and a ring-0 access would reach kernel memory and
/// pages the program made unreadable, so the walk asks it. Cost: four loads a page.
fn user_may(addr: u64, len: u64, write: bool) -> bool {
    let Some(last) = addr.checked_add(len.max(1) - 1) else { return false };
    let mut page = addr & !0xfff;
    loop {
        if !super::user::may_access(page, write) {
            return false;
        }
        if page == last & !0xfff {
            return true;
        }
        page += 0x1000;
    }
}

/// One guarded access: false when it faulted. The page may go away between the
/// walk above and the access, so the access itself goes through the program's own
/// address (which also sets its accessed and dirty bits) with a `.fixup` entry.
macro_rules! guarded_store {
    ($addr:expr, $value:expr, $ins:literal, $class:ident) => {{
        let failed: u32;
        unsafe {
            core::arch::asm!(
                $ins,
                "   xor {f:e}, {f:e}",
                "   jmp 4f",
                "3: mov {f:e}, 1",
                "4:",
                ".pushsection .fixup,\"a\"",
                ".quad 2b, 3b",
                ".popsection",
                p = in(reg) $addr,
                v = in($class) $value,
                f = out(reg) failed,
                options(nostack)
            )
        };
        failed == 0
    }};
}

macro_rules! guarded_load {
    ($addr:expr, $ins:literal) => {{
        let (failed, value): (u32, u64);
        unsafe {
            core::arch::asm!(
                $ins,
                "   xor {f:e}, {f:e}",
                "   jmp 4f",
                "3: mov {f:e}, 1",
                "   xor {v:e}, {v:e}",
                "4:",
                ".pushsection .fixup,\"a\"",
                ".quad 2b, 3b",
                ".popsection",
                p = in(reg) $addr,
                v = out(reg) value,
                f = out(reg) failed,
                options(nostack, readonly)
            )
        };
        (failed == 0).then_some(value)
    }};
}

pub fn store_user(addr: u64, value: u64) -> bool {
    user_may(addr, 8, true) && guarded_store!(addr, value, "2: mov qword ptr [{p}], {v}", reg)
}

pub fn store_user32(addr: u64, value: u32) -> bool {
    user_may(addr, 4, true) && guarded_store!(addr, value, "2: mov dword ptr [{p}], {v:e}", reg)
}

pub fn store_user8(addr: u64, value: u8) -> bool {
    user_may(addr, 1, true) && guarded_store!(addr, value, "2: mov byte ptr [{p}], {v}", reg_byte)
}

pub fn load_user(addr: u64) -> Option<u64> {
    if !user_may(addr, 8, false) {
        return None;
    }
    guarded_load!(addr, "2: mov {v}, qword ptr [{p}]")
}

pub fn load_user32(addr: u64) -> Option<u32> {
    if !user_may(addr, 4, false) {
        return None;
    }
    guarded_load!(addr, "2: mov {v:e}, dword ptr [{p}]").map(|v| v as u32)
}

pub fn load_user8(addr: u64) -> Option<u8> {
    if !user_may(addr, 1, false) {
        return None;
    }
    guarded_load!(addr, "2: movzx {v:e}, byte ptr [{p}]").map(|v| v as u8)
}

/// `rep movsb` with a fixup: a fault leaves the count of bytes not copied.
fn guarded_copy(to: u64, from: u64, len: usize) -> bool {
    let left: u64;
    unsafe {
        core::arch::asm!(
            "2: rep movsb",
            "3:",
            ".pushsection .fixup,\"a\"",
            ".quad 2b, 3b",
            ".popsection",
            inout("rcx") len as u64 => left,
            inout("rdi") to => _,
            inout("rsi") from => _,
            options(nostack, preserves_flags)
        )
    };
    left == 0
}

pub fn copy_to_user(addr: u64, data: &[u8]) -> bool {
    data.is_empty() || (user_may(addr, data.len() as u64, true) && guarded_copy(addr, data.as_ptr() as u64, data.len()))
}

pub fn copy_from_user(addr: u64, out: &mut [u8]) -> bool {
    out.is_empty() || (user_may(addr, out.len() as u64, false) && guarded_copy(out.as_mut_ptr() as u64, addr, out.len()))
}

/// STAGE (step 4): the MSR writes that make ring 3 usable (SYSCALL setup,
/// SMAP). Nothing is permitted to user mode yet.
pub fn init_user() {}

/// Arm one instruction step on the next return from a trap: the self-test
/// runs a kernel instruction and expects one #DB, counted above. User-mode
/// single-step arrives with enter() in a later stage.
///
/// # Safety
/// The IDT must be loaded, so the step trap has somewhere to go.
pub unsafe fn set_single_step(on: bool) {
    SS_ARMED.store(on, Ordering::Relaxed);
}

static SS_ARMED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
