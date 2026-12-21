//! Kernel fibers on x86_64: the cooperative threads core 0 runs a shell job,
//! a network-file call or a VFS wait on, so a wait parks the fiber instead of
//! spinning the core. The bookkeeping is the aarch64 module's, line for line;
//! only the switch and the first frame are this architecture's.
//!
//! The switch keeps the registers the SysV ABI says a callee preserves - RBX,
//! RBP and R12..R15 - plus RFLAGS, which carries the interrupt flag the way
//! DAIF does on the Pi. A fiber starts with interrupts on, as the aarch64 one
//! starts with IRQs unmasked. The MXCSR and x87 control words pass through
//! untouched, where the Pi saves FPCR: here the lazy FPU code owns the
//! hardware FP state (CR0.TS and FLAG_FPU_LOADED in user.rs), so a fiber that
//! ran a user task must not put an older MXCSR back under it, and the kernel
//! never changes the control bits itself.
//! Traps and SYSCALLs from ring 3 land on the per-core entry stacks
//! (`ap::entry_stack_top`), never on the stack that entered user mode, so a
//! fiber's heap stack is as good a place to run from as core 0's own.
//! Cost: one switch is 6 pushes, pushfq, the reverse, and a ret - tens of cycles, against the busy-wait loops every caller fell back to
//! while `Fiber::new` answered None.

use alloc::alloc::{Layout, alloc, dealloc};
use alloc::boxed::Box;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

use crate::{console, println, process, smp, timer};

pub const NEVER: u64 = u64::MAX;
const STACK: usize = 256 << 10;
const ALIGN: usize = 512 << 10;
/// The switch frame, lowest address first: RFLAGS, R15, R14, R13, R12, RBX,
/// RBP, and the return address.
const FRAME: usize = 64;
/// Room above the first frame, so the `ret` into `fiber_entry` leaves RSP
/// 16-byte aligned for its call, as the ABI wants at a call.
const TOP_PAD: usize = 16;
const CANARY: u64 = 0x6669_6265_725f_6f6b;
const SLICE_US: u64 = 2_000;
/// IF set, and bit 1, which always reads as one.
const START_RFLAGS: u64 = 0x202;

core::arch::global_asm!(
    r#"
.text
.p2align 4
.globl fiber_switch
fiber_switch:
    pushq %rbp
    pushq %rbx
    pushq %r12
    pushq %r13
    pushq %r14
    pushq %r15
    pushfq
    movq  %rsp, (%rdi)
    movq  %rsi, %rsp
    popfq
    popq  %r15
    popq  %r14
    popq  %r13
    popq  %r12
    popq  %rbx
    popq  %rbp
    ret

.p2align 4
.globl fiber_entry
fiber_entry:
    movq  %rbx, %rdi
    andq  $-16, %rsp
    call  fiber_main
    ud2
"#,
    options(att_syntax)
);

unsafe extern "C" {
    fn fiber_switch(save: *mut usize, to: usize);
    fn fiber_entry();
}

struct Inner {
    sp: usize,
    back: usize,
    base: *mut u8,
    entry: Option<Box<dyn FnOnce()>>,
    done: bool,
    sink: usize,
    pid: u32,
    from: u64,
    wake: u64,
    cores: u64,
    parent: *mut Inner,
}

static CURRENT: AtomicPtr<Inner> = AtomicPtr::new(null_mut());
static LEAKED: AtomicUsize = AtomicUsize::new(0);

pub struct Fiber(Box<Inner>);

fn layout() -> Layout {
    Layout::from_size_align(STACK, ALIGN).unwrap()
}

#[unsafe(no_mangle)]
extern "C" fn fiber_main(inner: *mut Inner) -> ! {
    let inner = unsafe { &mut *inner };
    if let Some(f) = inner.entry.take() {
        f();
    }
    inner.done = true;
    unsafe { fiber_switch(&mut inner.sp, inner.back) };
    unreachable!()
}

impl Fiber {
    pub fn new(entry: Box<dyn FnOnce()>) -> Option<Self> {
        let base = unsafe { alloc(layout()) };
        if base.is_null() {
            return None;
        }
        let mut inner = Box::new(Inner {
            sp: 0,
            back: 0,
            base,
            entry: Some(entry),
            done: false,
            sink: console::sink(),
            pid: process::current(),
            from: 0,
            wake: 0,
            cores: NEVER,
            parent: null_mut(),
        });
        let frame = base as usize + STACK - TOP_PAD - FRAME;
        unsafe {
            (base as *mut u64).write(CANARY);
            let words = frame as *mut u64;
            core::ptr::write_bytes(words, 0, (FRAME + TOP_PAD) / 8);
            words.write(START_RFLAGS);
            // words 1..=4 are R15..R12, zero; 5 is RBX, which `fiber_entry`
            // hands to `fiber_main`; 6 is RBP, zero, ending frame-pointer walks.
            words.add(5).write(&mut *inner as *mut Inner as u64);
            words.add(7).write(fiber_entry as *const () as u64);
        }
        inner.sp = frame;
        Some(Self(inner))
    }

    pub fn resume(&mut self) -> bool {
        if self.0.done || smp::core_id() != 0 {
            return self.0.done;
        }
        let inner: *mut Inner = &mut *self.0;
        unsafe {
            (*inner).parent = CURRENT.swap(inner, Ordering::AcqRel);
            let sink = console::swap_sink((*inner).sink);
            let pid = process::current();
            process::set_current((*inner).pid);
            (*inner).from = timer::now();
            (*inner).wake = NEVER;
            (*inner).cores = NEVER;
            fiber_switch(&mut (*inner).back, (*inner).sp);
            (*inner).pid = process::current();
            process::set_current(pid);
            (*inner).sink = console::swap_sink(sink);
            CURRENT.store((*inner).parent, Ordering::Release);
            if ((*inner).base as *const u64).read() != CANARY {
                panic!("kernel stack overflow in a fiber (stack at {:#x})", (*inner).base as usize);
            }
            (*inner).done
        }
    }

    pub fn done(&self) -> bool {
        self.0.done
    }

    pub fn ready(&self, now: u64) -> bool {
        !self.0.done && (now >= self.0.wake || (self.0.cores != NEVER && smp::finished() != self.0.cores))
    }

    pub fn wake(&self) -> u64 {
        if self.0.done { NEVER } else { self.0.wake }
    }
}

impl Drop for Fiber {
    fn drop(&mut self) {
        if self.0.done || self.0.entry.is_some() {
            unsafe { dealloc(self.0.base, layout()) };
        } else {
            let n = LEAKED.fetch_add(1, Ordering::Relaxed) + 1;
            let sink = console::to_dmesg();
            println!("fiber: a fiber was dropped while paused; keeping its stack ({n} so far)");
            console::restore_sink(sink);
        }
    }
}

fn pause(wake: u64, cores: u64) -> bool {
    let inner = CURRENT.load(Ordering::Acquire);
    if inner.is_null() || smp::core_id() != 0 {
        return false;
    }
    unsafe {
        (*inner).wake = wake;
        (*inner).cores = cores;
        fiber_switch(&mut (*inner).sp, (*inner).back);
    }
    true
}

pub fn wait(until: u64) -> bool {
    pause(until, NEVER)
}

pub fn rest(until: u64) -> bool {
    pause(until, smp::finished())
}

/// Whether [`wait`] can hand the core on: not before the desktop is up, and not in the
/// serial console's own commands.
pub fn running() -> bool {
    !CURRENT.load(Ordering::Acquire).is_null() && smp::core_id() == 0
}

pub fn due() -> bool {
    let inner = CURRENT.load(Ordering::Acquire);
    !inner.is_null() && smp::core_id() == 0 && timer::now().saturating_sub(unsafe { (*inner).from }) >= timer::us_to_ticks(SLICE_US)
}

pub fn share() {
    if due() {
        wait(timer::now());
    }
}
