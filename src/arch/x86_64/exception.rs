//! Trap frame, fault and user-memory interface on x86_64. Stage 1: the SYSCALL
//! and fixup paths (step 6) replace the minima marked STAGE below; the shape
//! of the interface is docs/arch.md and is final. The entry stubs and the
//! gate tables are the gdt and idt modules' (other agents); this file owns
//! the per-core data (GDT/TSS/IST stacks, the table instance), the vector
//! plan, and `x86_trap` - the C callee the stubs jump to, which reports like
//! the ARM vector table does.

use core::fmt::Write;
use core::mem::MaybeUninit;
use core::sync::atomic::Ordering;

use super::{gdt, idt, serial};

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
            core::ptr::addr_of!(__stack_top) as u64,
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

/// STAGE (step 6): hook for the XMM0-15 + MXCSR save the SSE rule from the
/// float ABI work requires on interrupt entry. The stub does not touch SSE
/// state, so nothing is destroyed yet; the exact rule lands with step 6.
fn save_xmm(_frame: &idt::TrapFrame) {}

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
pub unsafe extern "C" fn x86_trap(frame: *mut idt::TrapFrame) {
    let f = unsafe { &*frame };
    save_xmm(f);
    // Ring 3 in, ring 3 out: the user half of the vector table owns the
    // frame's state, saves the FPU image and answers with the kind the
    // resumer switches on. Until the process layer runs its own kill,
    // the answer after reporting is the fatal halt, so a user fault can
    // never take the kernel with it.
    if f.cs & 3 == 3 {
        let kind = super::user::user_trap(f);
        let mut com1 = serial::COM1;
        let _ = writeln!(com1, "bramble: user trap kind {} vector {} at {:#x} (err {:#x})", kind, f.vector, f.rip, f.error);
        super::entry::halt()
    }
    if f.vector == idt::EXC_BP as u64 {
        BP_COUNT.fetch_add(1, Ordering::Relaxed);
        arm_single_step(frame);
        return;
    }
    if f.vector == idt::EXC_NMI as u64 {
        arm_single_step(frame);
        return;
    }
    if f.vector == idt::EXC_DB as u64 {
        DB_COUNT.fetch_add(1, Ordering::Relaxed);
        unsafe { (*frame).rflags &= !0x100 };
        return;
    }
    // Step 8: everything from 0x20 up is an interrupt, not a fault: the
    // vector table runs its handler and ends interrupt, and an unclaimed
    // one is counted by the irq layer, not fatal. (A reserved-vector gate
    // never fires: the processor raises reserved as #UD.)
    if f.vector >= 0x20 {
        crate::irq::handle(f.vector as usize);
        return;
    }
    if let Some(to) = fixup_for(f.rip) {
        unsafe { (*frame).rip = to };
        return;
    }
    let cr2 = super::cr::cr2();
    let mut com1 = serial::COM1;
    if f.vector == idt::EXC_DF as u64 {
        // #DF arrives on IST1 by construction, so the report can always be
        // made: an exhausted core stack trips its guard, the #PF entry
        // pushes onto the same dead stack, and the processor escalates.
        let _ = writeln!(com1, "bramble: stack overflow on core {}", super::cpu::core_id());
        super::entry::halt()
    }
    let _ = writeln!(com1, "bramble: exception {} err {:#x} at {:#x} (cr2 {:#x})", f.vector, f.error, f.rip, cr2);
    super::entry::halt()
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

/// STAGE (step 5): SMAP-guarded copies with a fixup table. Refusing access is
/// the safe failure mode: callers see EFAULT, not a crash.
pub fn store_user(_addr: u64, _value: u64) -> bool {
    false
}

pub fn store_user32(_addr: u64, _value: u32) -> bool {
    false
}

pub fn store_user8(_addr: u64, _value: u8) -> bool {
    false
}

pub fn load_user(_addr: u64) -> Option<u64> {
    None
}

pub fn load_user32(_addr: u64) -> Option<u32> {
    None
}

pub fn load_user8(_addr: u64) -> Option<u8> {
    None
}

pub fn copy_to_user(_addr: u64, _data: &[u8]) -> bool {
    false
}

pub fn copy_from_user(_addr: u64, _out: &mut [u8]) -> bool {
    false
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
