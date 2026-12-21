use alloc::alloc::{Layout, alloc, dealloc};
use alloc::boxed::Box;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

use crate::cpu::sysreg;
use crate::{console, println, process, smp, timer};

pub const NEVER: u64 = u64::MAX;
const STACK: usize = 256 << 10;
const ALIGN: usize = 512 << 10;
const FRAME: usize = 176;
const CANARY: u64 = 0x6669_6265_725f_6f6b;
const SLICE_US: u64 = 2_000;

core::arch::global_asm!(
    r#"
.balign 16
.global fiber_switch
fiber_switch:
    sub     sp, sp, #{frame}
    stp     x19, x20, [sp]
    stp     x21, x22, [sp, #16]
    stp     x23, x24, [sp, #32]
    stp     x25, x26, [sp, #48]
    stp     x27, x28, [sp, #64]
    stp     x29, x30, [sp, #80]
    stp     d8, d9, [sp, #96]
    stp     d10, d11, [sp, #112]
    stp     d12, d13, [sp, #128]
    stp     d14, d15, [sp, #144]
    mrs     x2, fpcr
    mrs     x3, daif
    stp     x2, x3, [sp, #160]
    mov     x2, sp
    str     x2, [x0]
    mov     sp, x1
    ldp     x2, x3, [sp, #160]
    msr     fpcr, x2
    ldp     d14, d15, [sp, #144]
    ldp     d12, d13, [sp, #128]
    ldp     d10, d11, [sp, #112]
    ldp     d8, d9, [sp, #96]
    ldp     x29, x30, [sp, #80]
    ldp     x27, x28, [sp, #64]
    ldp     x25, x26, [sp, #48]
    ldp     x23, x24, [sp, #32]
    ldp     x21, x22, [sp, #16]
    ldp     x19, x20, [sp]
    add     sp, sp, #{frame}
    msr     daif, x3
    ret

.global fiber_entry
fiber_entry:
    mov     x0, x19
    bl      fiber_main
    brk     #0
"#,
    frame = const FRAME,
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
        let frame = base as usize + STACK - FRAME;
        let (fpcr, daif) = (sysreg!(fpcr), sysreg!(daif) & !(1 << 7));
        unsafe {
            (base as *mut u64).write(CANARY);
            let words = frame as *mut u64;
            core::ptr::write_bytes(words, 0, FRAME / 8);
            words.write(&mut *inner as *mut Inner as u64);
            words.add(11).write(fiber_entry as *const () as u64);
            words.add(20).write(fpcr);
            words.add(21).write(daif);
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
