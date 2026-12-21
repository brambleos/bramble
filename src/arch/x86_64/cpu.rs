//! Processor primitives: interrupt masking, idle, fences, core identity.
//! x86_64 counterpart of docs/arch.md's `cpu` section.

use core::arch::asm;

use super::msr;

const CPUID_HINT: u32 = 0x4000_0000;

// Neither may claim `nostack`: pushfq and push write below RSP. And
// `irq_restore` must not claim `preserves_flags`: popfq replaces the
// condition codes too, and with the claim the compiler was free to test
// a value before the restore and branch on it after - it did, in
// `block::poll`, which then walked an empty list as if it held entries
// (cr2 0x8 after the ready line). `irq_save` keeps its flags claim: cli
// changes IF only, which is not a condition code.
#[inline(always)]
pub fn irq_save() -> u64 {
    let flags: u64;
    unsafe { asm!("pushfq", "pop {0}", "cli", out(reg) flags, options(nomem, preserves_flags)) };
    flags
}

#[inline(always)]
pub fn irq_restore(flags: u64) {
    unsafe { asm!("push {0}", "popfq", in(reg) flags, options(nomem)) };
}

#[inline(always)]
pub fn irq_enable() {
    unsafe { asm!("sti", options(nomem, nostack, preserves_flags)) };
}

#[inline(always)]
pub fn irq_disable() {
    unsafe { asm!("cli", options(nomem, nostack, preserves_flags)) };
}

/// Mask this core's interruptable interrupts. x86 offers no FIQ/SError
/// equivalent a guest can mask; NMI and SMI stay as the firmware left them.
#[inline(always)]
pub fn mask_all() {
    irq_disable();
}

/// No pending-IRQ peek exists until the local APIC is up (stage 1 step 8);
/// until then nothing parks a core expecting device IRQs, so false is honest.
#[inline(always)]
pub fn irq_pending() -> bool {
    false
}

/// Stage 1 step 8: check the APIC IRR, deliver, re-mask. False until then,
/// which keeps park loops from counting service they cannot have done.
#[inline(always)]
pub fn irq_take() -> bool {
    irq_pending()
}

/// Sleep with interrupts on until an event or an interrupt, which is taken;
/// interrupts are off again afterwards.
///
/// `send_event` wakes a core that sleeps in MWAIT with a store and nothing else,
/// so a core must sleep in MWAIT here wherever the processor has it: a halted
/// core does not see the store and would sleep through the task it was given.
/// STI holds interrupts back for one more instruction, so one that is already
/// waiting ends the MWAIT, or the HLT, instead of slipping in before it.
///
/// Without MWAIT the parked flag asks `send_event` for an interrupt. It goes up
/// before the last look at the event, so a store that races the halt is either
/// seen by that look or answered by the interrupt. Interrupts are off from
/// before that look: a core that comes out of ring 3 has them on, and one taken
/// between the look and the HLT is over when the core halts. Its work was then
/// left until something else woke the core.
pub fn wait_event_irqs() {
    use core::sync::atomic::Ordering;
    let line = wake_line();
    if wake_caps() & CAP_INT_BREAK != 0 {
        if line.event.swap(0, Ordering::Relaxed) != 0 || mwait::<true>(line, 0) {
            return;
        }
    }
    irq_disable();
    line.parked.store(1, Ordering::SeqCst);
    if line.event.swap(0, Ordering::SeqCst) == 0 {
        unsafe { asm!("sti", "hlt", "cli", options(nomem, nostack)) };
    }
    line.parked.store(0, Ordering::Relaxed);
}

/// Take the interrupts that are waiting; the caller has them off, before and
/// after. STI holds them back for one instruction, so it needs the NOP.
pub fn irq_window() {
    unsafe { asm!("sti", "nop", "cli", options(nomem, nostack)) };
}

/// Halt until the next interrupt, with ARM's WFI semantics: it wakes on a
/// pending interrupt even when the caller has interrupts masked, and returns
/// with the caller's interrupt state unchanged.
///
/// Shared code uses the ARM idiom - mask, check for work, arm the wake timer,
/// wfi, unmask - and a bare HLT with IF clear never wakes for a maskable
/// interrupt. That froze core 0's run loop after the ready line: `idle` and
/// `netfs` sleep this way, so the run loop passed once in 40 s, and only a
/// keystroke on another path woke it; DHCP retries, network timers and the
/// USB poll never ran. Here the interrupt window opens for exactly the halt.
/// STI's one-instruction shadow makes it race-free (an interrupt arriving
/// after STI ends the HLT), the handler runs inside the window, and IF is
/// put back before returning. A caller with interrupts already on gets the
/// same plain halt as before.
#[inline(always)]
pub fn wfi() {
    let flags = irq_save();
    unsafe { asm!("sti", "hlt", "cli", options(nomem, nostack)) };
    irq_restore(flags);
}

/// The x86 counterpart of ARM's event register and wake-up path.
///
/// One cache line per core carries an event word and a parked flag; the
/// event word is also the MONITOR line, so a store to it breaks MWAIT on
/// that core with no IPI at all. Gemini Lake implements MONITOR/MWAIT
/// (CPUID.1:ECX.3) and the "break even on masked interrupts" extension
/// (CPUID.5:ECX.1); with both, MWAIT with ECX=1 is WFE exactly: an event
/// store or a masked interrupt wakes the core, and a masked interrupt is
/// not taken. Where the extension is missing (a hypervisor that hides
/// MWAIT, or exposes it without the break semantics), parking goes through
/// the classic path: the caller's IF is preserved, a core with interrupts
/// enabled parks with the wake IPI armed by a parked flag, and a core with
/// interrupts masked only ever pauses and returns, which the scheduler
/// loop already handles. Cost: one atomic store per sleeping core to wake
/// all, one load when the event is pending, and on the IPI fallback one
/// fence plus a parked-flag scan (~40 cycles) when nobody is parked.
#[repr(C, align(64))]
struct WakeLine {
    event: core::sync::atomic::AtomicU64,
    parked: core::sync::atomic::AtomicU64,
    _keep: [u64; 14],
}

static WAKE: [WakeLine; crate::irq::x86::MAX_CORES] = [const {
    WakeLine {
        event: core::sync::atomic::AtomicU64::new(0),
        parked: core::sync::atomic::AtomicU64::new(0),
        _keep: [0; 14],
    }
}; crate::irq::x86::MAX_CORES];

/// bit0: MONITOR/MWAIT exist. bit1: MWAIT breaks on masked interrupts
/// (the only condition under which parking there is legal for a masked
/// core). 0xFF until first probed.
static WAKE_CAP: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0xFF);

pub(super) const CAP_MWAIT: u8 = 1;
pub(super) const CAP_INT_BREAK: u8 = 2;

pub(super) fn wake_caps() -> u8 {
    let c = WAKE_CAP.load(core::sync::atomic::Ordering::Relaxed);
    if c != 0xFF {
        return c;
    }
    let ecx1 = cpuid(1, 0).2;
    let ecx5 = cpuid(5, 0).2;
    let mut cap = 0u8;
    if ecx1 & (1 << 3) != 0 {
        cap |= CAP_MWAIT;
    }
    if cap & CAP_MWAIT != 0 && cpuid_max() >= 5 && ecx5 & (1 << 1) != 0 {
        cap |= CAP_INT_BREAK;
    }
    WAKE_CAP.store(cap, core::sync::atomic::Ordering::Relaxed);
    cap
}

fn wake_line() -> &'static WakeLine {
    &WAKE[core_id().min(crate::irq::x86::MAX_CORES - 1)]
}

/// Sleep in MWAIT state `hint` until this core's event, an interrupt or a
/// spurious end. True when the wait is over, also when the event was there
/// already; false when the processor refuses MWAIT, which is remembered.
///
/// An event that arrives before the MWAIT is the answer to the wait. It says
/// nothing about the processor: until 0.154.0 it was taken for a refusal, and
/// the first such event put every core on the fallback until the next start,
/// where a core with interrupts off does not sleep at all.
///
/// With `OPEN` interrupts are on during the sleep and off after it; otherwise
/// they stay as they are, and one that is held back ends the sleep untaken.
#[inline(always)]
fn mwait<const OPEN: bool>(line: &WakeLine, hint: u32) -> bool {
    use core::sync::atomic::Ordering::Relaxed;
    unsafe {
        // MONITOR takes the line's address in RAX (ECX extensions, EDX
        // hints). With the address in RDI and EAX zero it armed linear
        // address 0, which real silicon checks like a load: #PF with
        // CR2 0 on the Wyse's secondaries (14 Dec card). QEMU TCG never
        // checks, so only hardware showed it.
        asm!("monitor", in("rax") core::ptr::addr_of!(line.event), in("ecx") 0u32, in("edx") 0u32, options(nostack, preserves_flags));
    }
    // A store after the MONITOR ends the MWAIT, so only one that came before it
    // has to be looked for. TSO orders them. Looked for, not swapped out: the
    // line is being watched, and a store of our own into it would end the sleep
    // before it began.
    if line.event.load(Relaxed) != 0 {
        line.event.swap(0, Relaxed);
        return true;
    }
    let refused: u64;
    // A hypervisor may advertise the extension and still reject MWAIT (QEMU TCG
    // raises #GP): the .fixup entry turns the first such trap into a capability
    // clear, so the probe costs one handled fault per core at most.
    unsafe {
        if OPEN {
            asm!(
                "sti",
                "2: mwait",
                "   mov {v}, 0",
                "   jmp 3f",
                "5: mov {v}, 1",
                "3: cli",
                ".pushsection .fixup,\"a\"",
                ".quad 2b, 5b",
                ".popsection",
                in("eax") hint,
                in("ecx") 1u32,
                v = lateout(reg) refused,
                options(nostack)
            );
        } else {
            asm!(
                "2: mwait",
                "   mov {v}, 0",
                "   jmp 3f",
                "5: mov {v}, 1",
                "3:",
                ".pushsection .fixup,\"a\"",
                ".quad 2b, 5b",
                ".popsection",
                in("eax") hint,
                in("ecx") 1u32,
                v = lateout(reg) refused,
                options(nostack)
            );
        }
    }
    if refused != 0 {
        WAKE_CAP.fetch_and(!(CAP_MWAIT | CAP_INT_BREAK), Relaxed);
        return false;
    }
    // The event that ended the sleep is answered by it. Left standing it would
    // end the next one too, and every wake would cost two turns. The caller looks
    // at its conditions after this, so nothing stored before the event is missed:
    // that takes the swap, because a plain store could still be on its way out while
    // the conditions are read, and then land on top of the next event.
    if line.event.load(Relaxed) != 0 {
        line.event.swap(0, Relaxed);
    }
    true
}

/// How an idle core sleeps, for the speed report.
pub fn sleeps_in() -> &'static str {
    if wake_caps() & CAP_INT_BREAK != 0 { "mwait" } else { "halt" }
}

/// ARM's wait-for-event: returns at once if an event landed since the last
/// call, else sleeps until the next one. Never takes an interrupt the
/// caller had masked.
pub fn wfe() {
    wfe_hint(0);
}

/// The same in a deeper MWAIT state, see `idle`. What ends it is the same too.
pub fn wfe_hint(hint: u32) {
    use core::sync::atomic::Ordering::Relaxed;
    let line = wake_line();
    if line.event.swap(0, Relaxed) != 0 {
        return;
    }
    if wake_caps() & CAP_INT_BREAK != 0 && mwait::<false>(line, hint) {
        return;
    }
    {
        // Fallback park. Save the caller's IF: with interrupts masked the
        // only faithful stand-in for a masked-interrupt event break is
        // pause-and-return; the caller loops, and the event it waits for
        // is already stored by the time it checks again.
        let flags = irq_save();
        if flags & (1 << 9) != 0 {
            line.parked.store(1, Relaxed);
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            if line.event.load(Relaxed) == 0 {
                // STI's shadow window makes this race-free: an IPI that
                // arrives after STI is delivered and ends the halt.
                unsafe { asm!("sti", "hlt", options(nomem, nostack)) };
            }
            line.parked.store(0, Relaxed);
        }
        irq_restore(flags);
    }
}

/// ARM sets its own event register so the next wfe falls through.
#[inline]
pub fn sevl() {
    let me = core_id().min(crate::irq::x86::MAX_CORES - 1);
    WAKE[me].event.store(1, core::sync::atomic::Ordering::Relaxed);
}

/// Broadcast the event to every other core.
#[inline]
pub fn sev() {
    send_event();
}

/// Order preceding stores and wake every core that can park on an event.
/// Under MWAIT with the break extension this is stores only - x86-TSO
/// already orders them behind the caller's; on the fallback the fence and
/// the parked scan keep a masked sender from missing a parked core, and
/// only cores that actually parked take the IPI on the wake vector.
#[inline]
pub fn send_event() {
    use core::sync::atomic::Ordering::Relaxed;
    let me = core_id().min(crate::irq::x86::MAX_CORES - 1);
    for (i, line) in WAKE.iter().enumerate() {
        if i != me {
            line.event.store(1, Relaxed);
        }
    }
    if wake_caps() & CAP_INT_BREAK != 0 {
        return;
    }
    core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
    for (i, line) in WAKE.iter().enumerate() {
        if i != me && line.parked.load(Relaxed) != 0 {
            crate::irq::x86::wake_core(i);
        }
    }
}

/// Instruction-stream serialisation. x86 self-modifying code is coherent on
/// the writing core; elsewhere an LFENCE orders what the ARM isb guarded.
#[inline(always)]
pub fn isb() {
    unsafe { asm!("lfence", options(nomem, nostack, preserves_flags)) };
}

#[inline(always)]
pub fn dsb_sy() {
    unsafe { asm!("mfence", options(nomem, nostack, preserves_flags)) };
}

#[inline(always)]
pub fn dmb_ish() {
    unsafe { asm!("mfence", options(nomem, nostack, preserves_flags)) };
}

/// sev and sevl have no x86 meaning until the wake word exists.
/// This core's index: IA32_TSC_AUX, written by `_start` (core 0) and by each
/// secondary's trampoline from step 9. RDTSCP is one instruction and does not
/// disturb the timestamp counter's ordering.
#[inline(always)]
pub fn core_id() -> usize {
    let aux: u32;
    unsafe { asm!("rdtscp", out("eax") _, out("ecx") aux, out("edx") _, options(nomem, preserves_flags)) };
    aux as usize & 3
}

/// The user thread pointer, FS base (docs/arch.md).
pub fn thread_pointer() -> u64 {
    unsafe { msr::rdmsr(msr::IA32_FS_BASE) }
}

/// # Safety
/// The value becomes the running task's FS base; a kernel pointer here lets
/// user code read kernel memory.
pub unsafe fn set_thread_pointer(value: u64) {
    unsafe { msr::wrmsr(msr::IA32_FS_BASE, value) }
}

/// INT3; the IDT (stage 1 step 6) counts it the way the vector table does.
#[inline(always)]
pub fn breakpoint() {
    unsafe { asm!("int3", options(nomem)) };
}

/// CPUID leaf `leaf`, sub-leaf `sub`. RBX is reserved by LLVM, so the value
/// is shuffled through a general register between a push/pop. Private to
/// this port until the shared CPUID module lands (stage 1 step 8).
pub fn cpuid(leaf: u32, sub: u32) -> (u32, u32, u32, u32) {
    let (a, b, c, d);
    unsafe {
        asm!(
            "push rbx",
            "cpuid",
            "mov {b:e}, ebx",
            "pop rbx",
            b = out(reg) b,
            inout("eax") leaf => a,
            inout("ecx") sub => c,
            lateout("edx") d,
            options(preserves_flags)
        );
    }
    (a, b, c, d)
}

/// Highest CPUID leaf this CPU answers.
pub fn cpuid_max() -> u32 {
    cpuid(0, 0).0
}

/// RDPID (CPUID.(EAX=7,ECX=0):ECX[22]): the instruction that reads
/// IA32_TSC_AUX into a register without an MSR round trip. Not every
/// CPU has it; the IST stub's GS compare needs it (idt.rs).
pub fn has_rdpid() -> bool {
    cpuid(7, 0).2 & (1 << 22) != 0
}

/// True on a hypervisor, whose CPUID leaves QEMU may not fill the way the
/// real Gemini Lake does (stage 1 step 8 measures the TSC as a fallback).
pub fn under_hypervisor() -> bool {
    cpuid(0, 0).1 >> 31 & 1 == 1 && (CPUID_HINT..CPUID_HINT + 0x100).contains(&cpuid_max())
}

/// Family 6, model 0x7A is Gemini Lake; the name is what the boot line shows.
pub fn model() -> &'static str {
    match identity(cpuid(1, 0).0) {
        (6, 0x7a, _) => "Intel Gemini Lake",
        (6, ..) => "Intel family 6",
        _ => "x86_64 CPU",
    }
}

/// x86 has no part numbers in the Arm sense.
pub fn part() -> Option<u32> {
    None
}

/// (model, stepping) so a silicon revision can still be reported.
pub fn stepping() -> Option<(u32, u32)> {
    let (family, model, stepping) = identity(cpuid(1, 0).0);
    (family == 6).then_some((model, stepping))
}

/// (family, model, stepping) out of leaf 1's EAX, as the SDM adds them up: the
/// extended model counts for family 6 and 15 and is their high digit.
const fn identity(eax: u32) -> (u32, u32, u32) {
    (((eax >> 8) & 0xf) + ((eax >> 20) & 0xff), ((eax >> 4) & 0xf) | ((eax >> 12) & 0xf0), eax & 0xf)
}

// The Pentium J5005 of the Wyse 5070 answers 0x706A1 or 0x706A8.
const _: () = assert!(matches!(identity(0x706A8), (6, 0x7a, 8)));

/// The instruction set extensions a person looks for, in words. Two CPUIDs,
/// run only when System Information asks.
pub fn features() -> alloc::string::String {
    let (_, _, c, d) = cpuid(1, 0);
    let b7 = if cpuid_max() >= 7 { cpuid(7, 0).1 } else { 0 };
    let held: alloc::vec::Vec<&str> = [
        (d & 1 << 26 != 0, "SSE2"),
        (c & 1 << 20 != 0, "SSE4.2"),
        (c & 1 << 28 != 0, "AVX"),
        (b7 & 1 << 5 != 0, "AVX2"),
        (c & 1 << 25 != 0, "AES"),
        (b7 & 1 << 29 != 0, "SHA"),
        (c & 1 << 30 != 0, "RDRAND"),
    ]
    .iter()
    .filter_map(|&(has, name)| has.then_some(name))
    .collect();
    held.join(", ")
}

/// AT_HWCAP and AT_HWCAP2 for x86_64 programs: Linux puts CPUID.1:EDX in
/// AT_HWCAP, so a program reads the same feature words it would on Linux.
/// AT_HWCAP2 stays 0: its bit 1 is ring-3 FSGSBASE, which Bramble never
/// enables, and the rest (AVX512, WAITPKG, ...) Gemini Lake does not have.
/// CPUID is a few cycles on the calling core, with no lock and no core 0, and
/// runs once per exec; when cpuid.rs is wired in, take the leaf from there.
pub fn hwcap() -> (u64, u64) {
    (cpuid(1, 0).3 as u64, 0)
}
