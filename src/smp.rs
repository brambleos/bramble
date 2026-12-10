use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::cpu::{self, set_sysreg, sysreg};
use crate::task::{Task, Trap};
use crate::{cache, mmu, println, timer};

pub const MAX_CORES: usize = 4;

#[unsafe(no_mangle)]
#[allow(non_upper_case_globals)]
static mut secondary_boot: [u64; 4] = [0; 4];

static ONLINE: AtomicUsize = AtomicUsize::new(1);
static GEN: AtomicU32 = AtomicU32::new(0);
static CLAIM: AtomicU64 = AtomicU64::new(0);
static COUNT: AtomicUsize = AtomicUsize::new(0);
static DONE: AtomicUsize = AtomicUsize::new(0);
static FUNC: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
static BUSY: AtomicBool = AtomicBool::new(false);
static TABLE_OF: [AtomicU64; MAX_CORES] = [const { AtomicU64::new(0) }; MAX_CORES];
static RUNNERS: AtomicUsize = AtomicUsize::new(0);
static WORK: AtomicU64 = AtomicU64::new(0);
static CORE_WORK: [AtomicU64; MAX_CORES] = [const { AtomicU64::new(0) }; MAX_CORES];
static FINISHED_SLICES: AtomicU64 = AtomicU64::new(0);
static LOCAL: AtomicBool = AtomicBool::new(false);

const IDLE: u32 = 0;
const POSTED: u32 = 1;
const FINISHED: u32 = 2;
const ISR_IRQ: u64 = 1 << 7;

struct Slot {
    state: AtomicU32,
    task: AtomicUsize,
    deadline: AtomicU64,
    trap: AtomicU64,
    busy: AtomicU64,
    release: AtomicU64,
}

static SLOTS: [Slot; MAX_CORES] = [const {
    Slot {
        state: AtomicU32::new(IDLE),
        task: AtomicUsize::new(0),
        deadline: AtomicU64::new(0),
        trap: AtomicU64::new(0),
        busy: AtomicU64::new(0),
        release: AtomicU64::new(0),
    }
}; MAX_CORES];

unsafe extern "C" {
    fn _secondary();
}

pub fn online() -> usize {
    ONLINE.load(Ordering::Acquire)
}

pub fn core_id() -> usize {
    let m = sysreg!(mpidr_el1);
    (((m & 0xff) | ((m >> 8) & 0xff)) as usize) % MAX_CORES
}

#[cfg(any(feature = "pi3", feature = "pi4"))]
fn wake(core: usize, entry: u64) -> bool {
    crate::mmu::write_low(0xd8 + core as u64 * 8, entry);
    true
}

#[cfg(any(feature = "pi5", feature = "virt"))]
fn wake(core: usize, entry: u64) -> bool {
    const CPU_ON: u64 = 0xC400_0003;
    let target = if cfg!(feature = "pi5") { (core as u64) << 8 } else { core as u64 };
    let mut r = CPU_ON;
    #[cfg(feature = "pi5")]
    unsafe {
        core::arch::asm!("smc #0", inout("x0") r, in("x1") target, in("x2") entry, in("x3") 0u64, clobber_abi("C"), options(nostack))
    };
    #[cfg(feature = "virt")]
    unsafe {
        core::arch::asm!("hvc #0", inout("x0") r, in("x1") target, in("x2") entry, in("x3") 0u64, clobber_abi("C"), options(nostack))
    };
    r == 0
}

pub fn start() {
    let regs = [sysreg!(mair_el1), sysreg!(tcr_el1), sysreg!(ttbr0_el1), sysreg!(sctlr_el1)];
    unsafe {
        let p = &raw mut secondary_boot;
        p.write_volatile(regs);
        cache::clean_invalidate(p as usize, 32);
    }
    for (core, table) in TABLE_OF.iter().enumerate().skip(1) {
        table.store(mmu::make_core_table(core), Ordering::Release);
    }
    crate::irq::enable(crate::irq::Source::Wake);
    let entry = _secondary as *const () as usize as u64;
    let mut asked = 1;
    for core in 1..MAX_CORES {
        if wake(core, entry) {
            asked += 1;
        }
    }
    cpu::dsb_sy();
    unsafe { core::arch::asm!("sev", options(nostack, preserves_flags)) };
    let deadline = timer::deadline_us(200_000);
    while online() < asked && timer::now() < deadline {
        core::hint::spin_loop();
    }
    println!("smp: {} of {} cores online, {} run apps", online(), asked, runners());
}

pub fn core_work(core: usize) -> u64 {
    CORE_WORK.get(core).map_or(0, |w| w.load(Ordering::Relaxed))
}

fn add_work(core: usize, ticks: u64) {
    WORK.fetch_add(ticks, Ordering::Relaxed);
    if let Some(w) = CORE_WORK.get(core) {
        w.fetch_add(ticks, Ordering::Relaxed);
    }
}

pub fn rest(wake: u64) {
    if crate::fiber::rest(wake) {
        return;
    }
    let start = timer::now();
    if start >= wake {
        return;
    }
    timer::wake_at(wake);
    cpu::wfe();
    timer::add_idle(timer::now().saturating_sub(start));
}

pub fn finished() -> u64 {
    FINISHED_SLICES.load(Ordering::Acquire)
}

pub fn waiting() -> bool {
    SLOTS.iter().skip(1).any(|s| s.state.load(Ordering::Acquire) != IDLE)
}

pub fn runners() -> usize {
    RUNNERS.load(Ordering::Acquire).count_ones() as usize
}

pub fn runner_mask() -> u64 {
    RUNNERS.load(Ordering::Acquire) as u64
}

pub fn usable() -> u64 {
    1 | runner_mask()
}

pub fn free(mask: u64) -> bool {
    let mask = runner_mask() & mask;
    (1..MAX_CORES).any(|c| mask & (1 << c) != 0 && SLOTS[c].state.load(Ordering::Acquire) == IDLE)
}

fn finished_any(mask: u64) -> bool {
    SLOTS.iter().enumerate().skip(1).any(|(c, s)| mask & (1 << c) != 0 && s.state.load(Ordering::SeqCst) == FINISHED)
}

pub fn run_local(task: &mut Task, deadline: u64, mine: u64) -> (Trap, bool) {
    if !SLOTS.iter().skip(1).any(|s| s.state.load(Ordering::Relaxed) == POSTED) {
        return (task.run_until(deadline), false);
    }
    LOCAL.store(true, Ordering::SeqCst);
    let trap = if finished_any(mine) { Trap::Irq } else { task.run_until(deadline) };
    LOCAL.store(false, Ordering::SeqCst);
    let cut = matches!(trap, Trap::Irq) && finished_any(mine) && timer::now() < deadline;
    (trap, cut)
}

fn signal() {
    unsafe { core::arch::asm!("dsb ish", "sev", options(nostack, preserves_flags)) };
}

pub fn post(task: &mut Task, deadline: u64) -> Option<usize> {
    let mask = RUNNERS.load(Ordering::Acquire) as u64 & task.affinity();
    let free = |c: &usize| mask & (1 << c) != 0 && SLOTS[*c].state.load(Ordering::Acquire) == IDLE;
    let home = task.space_id();
    let core = (1..MAX_CORES).filter(free).find(|&c| crate::task::window(c) == home).or_else(|| (1..MAX_CORES).find(free))?;
    let slot = &SLOTS[core];
    slot.task.store(task as *mut Task as usize, Ordering::Relaxed);
    slot.deadline.store(deadline, Ordering::Relaxed);
    slot.state.store(POSTED, Ordering::Release);
    signal();
    Some(core)
}

pub fn poll(core: usize) -> Option<(Trap, u64)> {
    let slot = &SLOTS[core];
    if slot.state.load(Ordering::Acquire) != FINISHED {
        return None;
    }
    let trap = match slot.trap.load(Ordering::Relaxed) {
        0 => Trap::Irq,
        1 => Trap::Svc,
        k => Trap::Fault(k - 2),
    };
    let busy = slot.busy.load(Ordering::Relaxed);
    slot.state.store(IDLE, Ordering::Release);
    Some((trap, busy))
}

pub fn release(l2: u64) -> bool {
    for (core, slot) in SLOTS.iter().enumerate().skip(1) {
        if crate::task::window(core) != l2 {
            continue;
        }
        slot.release.store(l2, Ordering::Release);
        signal();
        let end = timer::deadline_us(100_000);
        while crate::task::window(core) == l2 {
            if timer::now() >= end {
                println!("smp: core {core} did not let go of an app's memory; keeping it");
                return false;
            }
            core::hint::spin_loop();
        }
    }
    true
}

fn run(slot: &Slot) {
    let task = unsafe { &mut *(slot.task.load(Ordering::Relaxed) as *mut Task) };
    unsafe {
        set_sysreg!(cntp_cval_el0, slot.deadline.load(Ordering::Relaxed));
        set_sysreg!(cntp_ctl_el0, 1);
    }
    let before = timer::now();
    let trap = task.resume();
    unsafe { set_sysreg!(cntp_ctl_el0, 0) };
    let busy = timer::now().saturating_sub(before);
    add_work(core_id(), busy);
    slot.busy.store(busy, Ordering::Relaxed);
    let code = match trap {
        Trap::Irq => 0,
        Trap::Svc => 1,
        Trap::Fault(k) => k + 2,
    };
    slot.trap.store(code, Ordering::Relaxed);
    slot.state.store(FINISHED, Ordering::SeqCst);
    FINISHED_SLICES.fetch_add(1, Ordering::AcqRel);
    if LOCAL.load(Ordering::SeqCst) {
        crate::irq::wake_main();
    }
    signal();
}

fn irq_seen(on: bool, us: u64) -> bool {
    let end = timer::deadline_us(us);
    loop {
        if (sysreg!(isr_el1) & ISR_IRQ != 0) == on {
            return true;
        }
        if timer::now() >= end {
            return false;
        }
        core::hint::spin_loop();
    }
}

fn timer_irq_works() -> bool {
    unsafe {
        set_sysreg!(cntp_cval_el0, timer::now());
        set_sysreg!(cntp_ctl_el0, 1);
    }
    let fired = irq_seen(true, 2000);
    unsafe { set_sysreg!(cntp_ctl_el0, 0) };
    fired && irq_seen(false, 2000)
}

#[unsafe(no_mangle)]
extern "C" fn secondary_main(core: u64) -> ! {
    let core = core as usize % MAX_CORES;
    unsafe { core::arch::asm!("msr daifset, #0xf", options(nostack, preserves_flags)) };
    mmu::use_core_table(TABLE_OF[core].load(Ordering::Acquire));
    crate::irq::init_core(core);
    if timer_irq_works() {
        RUNNERS.fetch_or(1 << core, Ordering::AcqRel);
    }
    ONLINE.fetch_add(1, Ordering::AcqRel);
    let slot = &SLOTS[core];
    let mut seen = GEN.load(Ordering::Acquire);
    loop {
        let g = GEN.load(Ordering::Acquire);
        if g != seen {
            seen = g;
            let before = timer::now();
            run_claims(g);
            add_work(core, timer::now().saturating_sub(before));
            continue;
        }
        let gone = slot.release.swap(0, Ordering::AcqRel);
        if gone != 0 {
            crate::task::release_window(gone);
        }
        if slot.state.load(Ordering::Acquire) == POSTED {
            run(slot);
            continue;
        }
        cpu::wfe();
    }
}

fn run_claims(round: u32) {
    loop {
        let c = CLAIM.load(Ordering::Acquire);
        if (c >> 32) as u32 != round {
            return;
        }
        let i = (c & 0xffff_ffff) as usize;
        if i >= COUNT.load(Ordering::Acquire) {
            return;
        }
        if CLAIM.compare_exchange_weak(c, c + 1, Ordering::AcqRel, Ordering::Relaxed).is_err() {
            continue;
        }
        let raw = [FUNC[0].load(Ordering::Acquire), FUNC[1].load(Ordering::Acquire)];
        let f: &(dyn Fn(usize) + Sync) = unsafe { core::mem::transmute::<[usize; 2], &(dyn Fn(usize) + Sync)>(raw) };
        f(i);
        DONE.fetch_add(1, Ordering::AcqRel);
    }
}

pub fn parallel(n: usize, f: &(dyn Fn(usize) + Sync)) {
    if n == 0 {
        return;
    }
    if n == 1 || online() <= 1 || BUSY.swap(true, Ordering::Acquire) {
        (0..n).for_each(f);
        return;
    }
    let round = GEN.load(Ordering::Relaxed).wrapping_add(1);
    let raw = unsafe { core::mem::transmute::<&(dyn Fn(usize) + Sync), [usize; 2]>(f) };
    FUNC[0].store(raw[0], Ordering::Release);
    FUNC[1].store(raw[1], Ordering::Release);
    COUNT.store(n, Ordering::Release);
    DONE.store(0, Ordering::Release);
    CLAIM.store((round as u64) << 32, Ordering::Release);
    GEN.store(round, Ordering::Release);
    unsafe { core::arch::asm!("dsb ish", "sev", options(nostack, preserves_flags)) };
    run_claims(round);
    while DONE.load(Ordering::Acquire) < n {
        core::hint::spin_loop();
    }
    BUSY.store(false, Ordering::Release);
}
