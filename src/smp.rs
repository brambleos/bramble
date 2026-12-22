use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::cpu;
use crate::shell::fast::{self, Fast, Polled, Step};
use crate::task::{Task, Trap};
use crate::{futex, mmu, println, syscall, timer};

pub const MAX_CORES: usize = 4;

pub use crate::arch::cpu::core_id;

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
static QUICK_CALLS: AtomicU64 = AtomicU64::new(0);
static QUICK_FAULTS: AtomicU64 = AtomicU64::new(0);
static NOTES: AtomicU64 = AtomicU64::new(0);
static DEMAND: AtomicU64 = AtomicU64::new(0);
static RECLAIMS: AtomicU64 = AtomicU64::new(0);
const PARK_US: u64 = 50_000;
static SVC_ENDS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

pub fn svc_ends() -> [u64; 8] {
    SVC_ENDS.each_ref().map(|c| c.load(Ordering::Relaxed))
}
static RECLAIM_UNTIL: AtomicU64 = AtomicU64::new(0);
/// The cores a refused window app has asked for, until when, and when it last got one. The
/// groups collect and repost their threads in one step, before the window apps are looked at,
/// so with every core busy a window app that only tried would never find one free.
static SEAT: AtomicU64 = AtomicU64::new(0);
static SEAT_END: AtomicU64 = AtomicU64::new(0);
static SEAT_GIVEN: AtomicU64 = AtomicU64::new(0);
/// A kept core and a group's thread take turns, so neither side starves the other.
static SEAT_TURN: AtomicBool = AtomicBool::new(true);
static SEATS: AtomicU64 = AtomicU64::new(0);
/// Longer than one slice (4 ms), so the claim lives until some core comes free.
const SEAT_US: u64 = 5_000;
static PARKS: AtomicU64 = AtomicU64::new(0);
static HANDED: AtomicU64 = AtomicU64::new(0);
static SERVE: AtomicU64 = AtomicU64::new(0);
static SERVED: [AtomicU64; MAX_CORES] = [const { AtomicU64::new(0) }; MAX_CORES];

const IDLE: u32 = 0;
const POSTED: u32 = 1;
const FINISHED: u32 = 2;

const CLOCK_GETTIME: u64 = 113;
const TIMESPEC_END: u64 = mmu::USER_BASE + mmu::USER_SPAN - 16;
const NO_PARK: u32 = 0;
const PARK_FUTEX: u32 = 1;
const PARK_SLEEP: u32 = 2;
const PARK_POLL: u32 = 3;

pub enum Parked {
    Futex(u64),
    Sleep(u64),
    Poll(u64, u64),
}

struct Slot {
    state: AtomicU32,
    task: AtomicUsize,
    deadline: AtomicU64,
    trap: AtomicU64,
    busy: AtomicU64,
    release: AtomicU64,
    posted: AtomicU64,
    lag: AtomicU64,
    ended: AtomicU64,
    waited: AtomicU64,
    quick: AtomicBool,
    fast: AtomicUsize,
    kick: AtomicBool,
    parked: AtomicU32,
    until: AtomicU64,
    seen: AtomicU64,
    resting: AtomicBool,
}

static SLOTS: [Slot; MAX_CORES] = [const {
    Slot {
        state: AtomicU32::new(IDLE),
        task: AtomicUsize::new(0),
        deadline: AtomicU64::new(0),
        trap: AtomicU64::new(0),
        busy: AtomicU64::new(0),
        release: AtomicU64::new(0),
        posted: AtomicU64::new(0),
        lag: AtomicU64::new(0),
        ended: AtomicU64::new(0),
        waited: AtomicU64::new(0),
        quick: AtomicBool::new(false),
        fast: AtomicUsize::new(0),
        kick: AtomicBool::new(false),
        parked: AtomicU32::new(NO_PARK),
        until: AtomicU64::new(0),
        seen: AtomicU64::new(0),
        resting: AtomicBool::new(false),
    }
}; MAX_CORES];

pub const LAP_NAMES: [&str; LAP_COUNT] = ["usb", "sound", "input", "bluetooth", "net", "fan", "health", "vfs", "session", "services", "winserver", "share", "console", "idle", "irq", "other", "calls", "faults", "slices", "rest", "local", "collect", "pick", "upkeep", "dispatch", "service_tail", "dl_read", "dl_sink", "dl_write", "dl_name"];
const LAP_COUNT: usize = 30;
pub const LAP_USB: usize = 0;
pub const LAP_SOUND: usize = 1;
pub const LAP_INPUT: usize = 2;
pub const LAP_BLUETOOTH: usize = 3;
pub const LAP_NET: usize = 4;
#[cfg_attr(not(feature = "pi5"), allow(dead_code))]
pub const LAP_FAN: usize = 5;
pub const LAP_HEALTH: usize = 6;
pub const LAP_VFS: usize = 7;
pub const LAP_SESSION: usize = 8;
pub const LAP_SERVICES: usize = 9;
pub const LAP_WINSERVER: usize = 10;
pub const LAP_SHARE: usize = 11;
pub const LAP_CONSOLE: usize = 12;
pub const LAP_IDLE: usize = 13;
pub const LAP_IRQ: usize = 14;
pub const LAP_OTHER: usize = 15;
pub const LAP_CALLS: usize = 16;
pub const LAP_FAULTS: usize = 17;
pub const LAP_SLICES: usize = 18;
pub const LAP_REST: usize = 19;
pub const LAP_LOCAL: usize = 20;
pub const LAP_COLLECT: usize = 21;
pub const LAP_PICK: usize = 22;
pub const LAP_UPKEEP: usize = 23;
pub const LAP_DISPATCH: usize = 24;
pub const LAP_SERVICE_TAIL: usize = 25;
/// The four inside a downloading built-in, so a long pass says which of them made
/// it long: the read, the piece given to the sink, the write, the name.
pub const LAP_DL_READ: usize = 26;
pub const LAP_DL_SINK: usize = 27;
pub const LAP_DL_WRITE: usize = 28;
pub const LAP_DL_NAME: usize = 29;

static LAPS: [AtomicU64; LAP_COUNT] = [const { AtomicU64::new(0) }; LAP_COUNT];
static LAP_MARK: AtomicU64 = AtomicU64::new(0);
static LAP_NOW: AtomicUsize = AtomicUsize::new(LAP_OTHER);
static PASSES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The rule the loop works to: no pass may work for longer than this. Everything
/// answered inside a frame - the desktop, the network, the scheduler - is answered
/// on this core, and a mean over a window says nothing about a rule like that.
pub const PASS_BUDGET_US: u64 = 10_000;
/// `LAPS` at the top of the pass in progress, so a pass costs `LAP_COUNT` loads
/// here and nothing at all in `section`.
static PASS_MARK: [AtomicU64; LAP_COUNT] = [const { AtomicU64::new(0) }; LAP_COUNT];
static PASS_WORST: AtomicU64 = AtomicU64::new(0);
static PASS_WORK: AtomicU64 = AtomicU64::new(0);
static PASS_BUCKETS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
/// What ran in the passes over the budget since the last look, per lap.
static OVER_LAP: [AtomicU64; LAP_COUNT] = [const { AtomicU64::new(0) }; LAP_COUNT];
/// The longest one stretch since the last look inside each lap, which says where a
/// long pass went. A lap that runs another carries the other's time too.
static LAP_WORST: [AtomicU64; LAP_COUNT] = [const { AtomicU64::new(0) }; LAP_COUNT];

fn pass_bucket(us: u64) -> usize {
    match us {
        0..10 => 0,
        10..100 => 1,
        100..1_000 => 2,
        1_000..10_000 => 3,
        _ => 4,
    }
}

/// Measure passes from here: what ran before the main loop, the clock re-armed at
/// the end of the firmware above all, is not a pass of it.
pub fn pass_start() {
    for i in 0..LAP_COUNT {
        PASS_MARK[i].store(LAPS[i].load(Ordering::Relaxed), Ordering::Relaxed);
    }
    PASS_WORST.store(0, Ordering::Relaxed);
    PASS_WORK.store(0, Ordering::Relaxed);
    for row in [PASS_BUCKETS.as_slice(), OVER_LAP.as_slice(), LAP_WORST.as_slice()] {
        for v in row {
            v.store(0, Ordering::Relaxed);
        }
    }
}

/// Called at the top of every pass of the main loop: the work charged to a lap since
/// the last call is the length of the pass that has just finished. Only core 0 writes
/// the marks, so they are read and written plainly: thirty exchanges a pass would be
/// thirty locked instructions.
pub fn note_pass() {
    let mut part = [0u64; LAP_COUNT];
    let mut work = 0u64;
    for i in 0..LAP_COUNT {
        let now = LAPS[i].load(Ordering::Relaxed);
        part[i] = now.wrapping_sub(PASS_MARK[i].load(Ordering::Relaxed));
        if part[i] == 0 {
            continue;
        }
        PASS_MARK[i].store(now, Ordering::Relaxed);
        if i != LAP_IDLE {
            work += part[i];
        }
    }
    let us = crate::timer::ticks_to_us(work);
    PASS_WORK.fetch_add(work, Ordering::Relaxed);
    PASS_BUCKETS[pass_bucket(us)].fetch_add(1, Ordering::Relaxed);
    if work > PASS_WORST.load(Ordering::Relaxed) {
        PASS_WORST.store(work, Ordering::Relaxed);
    }
    if us > PASS_BUDGET_US {
        for i in 0..LAP_COUNT {
            if part[i] != 0 {
                OVER_LAP[i].fetch_add(part[i], Ordering::Relaxed);
            }
        }
    }
}

/// Since the last look: the worst pass, the buckets, the work of all of them, what
/// ran in the passes over the budget, and the worst stretch of each lap. Clears.
pub fn pass_report() -> (u64, [u64; 5], u64, [u64; LAP_COUNT], [u64; LAP_COUNT]) {
    let worst = PASS_WORST.swap(0, Ordering::Relaxed);
    let hist = core::array::from_fn(|i| PASS_BUCKETS[i].swap(0, Ordering::Relaxed));
    let work = PASS_WORK.swap(0, Ordering::Relaxed);
    let over = core::array::from_fn(|i| OVER_LAP[i].swap(0, Ordering::Relaxed));
    let laps = core::array::from_fn(|i| LAP_WORST[i].swap(0, Ordering::Relaxed));
    (worst, hist, work, over, laps)
}

pub fn count_pass(kind: usize) {
    PASSES[kind % PASSES.len()].fetch_add(1, Ordering::Relaxed);
}

pub fn passes() -> [u64; 3] {
    core::array::from_fn(|i| PASSES[i].load(Ordering::Relaxed))
}

pub struct Section(usize);

pub fn section(part: usize) -> Section {
    if core_id() != 0 {
        return Section(usize::MAX);
    }
    charge();
    Section(LAP_NOW.swap(part % LAP_COUNT, Ordering::Relaxed))
}

impl Drop for Section {
    fn drop(&mut self) {
        if self.0 != usize::MAX {
            charge();
            LAP_NOW.store(self.0, Ordering::Relaxed);
        }
    }
}

fn charge() {
    let now = crate::timer::now();
    let last = LAP_MARK.swap(now, Ordering::Relaxed);
    if last != 0 && now > last {
        let part = LAP_NOW.load(Ordering::Relaxed) % LAP_COUNT;
        let spent = now - last;
        LAPS[part].fetch_add(spent, Ordering::Relaxed);
        if part != LAP_IDLE && spent > LAP_WORST[part].load(Ordering::Relaxed) {
            LAP_WORST[part].store(spent, Ordering::Relaxed);
        }
    }
}

pub fn lap_irq(ticks: u64) {
    LAPS[LAP_IRQ].fetch_add(ticks, Ordering::Relaxed);
    LAP_MARK.fetch_add(ticks, Ordering::Relaxed);
}

pub fn laps() -> [u64; LAP_COUNT] {
    core::array::from_fn(|i| LAPS[i].load(Ordering::Relaxed))
}

pub fn online() -> usize {
    ONLINE.load(Ordering::Acquire)
}

pub fn start() {
    crate::arch::start::snapshot();
    for (core, table) in TABLE_OF.iter().enumerate().skip(1) {
        table.store(mmu::make_core_table(core), Ordering::Release);
    }
    crate::irq::enable(crate::irq::Source::Wake);
    let mut asked = 1;
    for core in 1..MAX_CORES {
        if crate::arch::start::wake(core) {
            asked += 1;
        }
    }
    cpu::dsb_sy();
    cpu::sev();
    let deadline = timer::deadline_us(200_000);
    while online() < asked && timer::now() < deadline {
        core::hint::spin_loop();
    }
    println!("smp: {} of {} cores online, {} run apps", online(), asked, runners());
    if online() < asked {
        println!("smp: WARNING: {} processor core(s) did not start; the machine runs slower, on the cores that did", asked - online());
    }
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
    let _rest = section(LAP_REST);
    if crate::fiber::rest(wake) {
        return;
    }
    let start = timer::now();
    if start >= wake {
        return;
    }
    timer::wake_at(wake);
    #[cfg(not(feature = "wyse"))]
    cpu::wfe();
    #[cfg(feature = "wyse")]
    crate::idle::park(core_id(), start, Some(wake));
    timer::add_idle(timer::now().saturating_sub(start));
}

#[cfg_attr(not(any(feature = "pi5", feature = "wyse")), allow(dead_code))]
pub fn serve_irqs(core: usize) {
    SERVE.fetch_or(1 << core, Ordering::AcqRel);
    signal();
}

#[cfg_attr(not(feature = "pi5"), allow(dead_code))]
pub fn served(core: usize) -> u64 {
    SERVED.get(core).map_or(0, |s| s.load(Ordering::Relaxed))
}

fn serving(core: usize) -> bool {
    SERVE.load(Ordering::Relaxed) & (1 << core) != 0
}

fn take_irqs(core: usize) {
    if serving(core) && cpu::irq_take() {
        SERVED[core].fetch_add(1, Ordering::Relaxed);
    }
}

fn idle_wait(core: usize) {
    #[cfg(feature = "wyse")]
    if crate::splash::watching() {
        // The boot picture is up: look at the clock four times a second, in
        // case core 0 hangs. The tick is taken before interrupts go off again;
        // one left waiting would end every later MWAIT at once.
        timer::wake_at(timer::deadline_us(250_000));
        cpu::wait_event_irqs();
        timer::disarm();
        cpu::irq_window();
        crate::splash::check_step();
        return;
    }
    if serving(core) {
        cpu::wait_event_irqs();
        return;
    }
    #[cfg(not(feature = "wyse"))]
    cpu::wfe();
    #[cfg(feature = "wyse")]
    crate::idle::park(core, timer::now(), None);
}

pub fn finished() -> u64 {
    FINISHED_SLICES.load(Ordering::Acquire).wrapping_add(NOTES.load(Ordering::Acquire))
}

pub fn notes() -> u64 {
    NOTES.load(Ordering::Acquire)
}

pub fn note() {
    NOTES.fetch_add(1, Ordering::AcqRel);
    if core_id() != 0 {
        crate::irq::wake_main();
    }
}

pub fn want() {
    DEMAND.fetch_add(1, Ordering::AcqRel);
    signal();
}

pub fn kick(core: usize) {
    if let Some(slot) = SLOTS.get(core).filter(|_| core != 0) {
        slot.kick.store(true, Ordering::SeqCst);
        signal();
    }
}

pub fn parks() -> (u64, u64) {
    (PARKS.load(Ordering::Relaxed), HANDED.load(Ordering::Relaxed))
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

/// Whether a group's thread may take a core of the mask now.
pub fn free(mask: u64) -> bool {
    let mask = runner_mask() & mask;
    idle_cores() & mask & !kept() != 0
}

fn idle_cores() -> u64 {
    let runners = runner_mask();
    (1..MAX_CORES).filter(|&c| runners & (1 << c) != 0 && SLOTS[c].state.load(Ordering::Acquire) == IDLE).fold(0, |m, c| m | 1 << c)
}

/// The idle core kept for a refused window app, as a mask; none when it has a choice of two.
fn kept() -> u64 {
    let seat = SEAT.load(Ordering::Relaxed);
    if seat == 0 || timer::now() >= SEAT_END.load(Ordering::Relaxed) {
        return 0;
    }
    let idle = idle_cores() & seat;
    if idle.count_ones() == 1 { idle } else { 0 }
}

/// Whether the window apps are short of cores: one has asked, or was given one within the last
/// slice. A long-running thread then waits for its turn; on core 0 it would hold up the apps'
/// calls, which are answered there.
pub fn short() -> bool {
    let now = timer::now();
    SEAT.load(Ordering::Relaxed) != 0 && now < SEAT_END.load(Ordering::Relaxed)
        || now.saturating_sub(SEAT_GIVEN.load(Ordering::Relaxed)) < timer::us_to_ticks(SEAT_US)
}

pub fn seats() -> u64 {
    SEATS.load(Ordering::Relaxed)
}

/// Whether a thread on one of these cores is waiting there rather than
/// running: it keeps its place for a while after it blocks.
pub fn resting(mask: u64) -> bool {
    let mask = runner_mask() & mask;
    (1..MAX_CORES).any(|c| mask & (1 << c) != 0 && SLOTS[c].resting.load(Ordering::Acquire))
}

/// Whether the thread on this core waits in a call: it rests there, or it was
/// just given back to core 0 still waiting. For what `/proc` shows.
pub fn waits(core: usize) -> bool {
    let s = &SLOTS[core];
    s.resting.load(Ordering::Acquire) || (s.state.load(Ordering::Acquire) == FINISHED && s.parked.load(Ordering::Relaxed) != NO_PARK)
}

fn finished_any(mask: u64) -> bool {
    SLOTS.iter().enumerate().skip(1).any(|(c, s)| mask & (1 << c) != 0 && s.state.load(Ordering::SeqCst) == FINISHED)
}

pub fn finished_outside(mine: u64) -> bool {
    finished_any(!mine)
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

static WAKE_SEQ: AtomicU64 = AtomicU64::new(0);
#[cfg(not(feature = "wyse"))]
static RESTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub fn signal() {
    WAKE_SEQ.fetch_add(1, Ordering::Release);
    cpu::send_event();
}

#[cfg(not(feature = "wyse"))]
pub fn core0_rest(wake: u64) {
    RESTS[0].fetch_add(1, Ordering::Relaxed);
    let seq = WAKE_SEQ.load(Ordering::Acquire);
    let irqs = crate::irq::handled();
    let states: [u32; MAX_CORES] = core::array::from_fn(|c| SLOTS[c].state.load(Ordering::Acquire));
    let mut spins = 0u64;
    cpu::clear_event();
    loop {
        let changed = (0..MAX_CORES).any(|c| SLOTS[c].state.load(Ordering::Acquire) != states[c]);
        if changed || timer::now() >= wake || WAKE_SEQ.load(Ordering::Acquire) != seq || crate::irq::handled() != irqs {
            break;
        }
        cpu::wfe();
        spins += 1;
    }
    RESTS[1].fetch_add(spins.saturating_sub(1), Ordering::Relaxed);
}

#[cfg(not(feature = "wyse"))]
pub fn rest_counts() -> [u64; 2] {
    RESTS.each_ref().map(|c| c.load(Ordering::Relaxed))
}

pub fn quick_calls() -> u64 {
    QUICK_CALLS.load(Ordering::Relaxed)
}

pub fn slot_ages() -> [(u32, u64, u64); MAX_CORES] {
    let now = timer::now();
    core::array::from_fn(|c| {
        let s = &SLOTS[c];
        (s.state.load(Ordering::Acquire), now.saturating_sub(s.posted.load(Ordering::Relaxed)), now.saturating_sub(s.deadline.load(Ordering::Relaxed)))
    })
}

pub fn quick_faults() -> u64 {
    QUICK_FAULTS.load(Ordering::Relaxed)
}

pub fn post(task: &mut Task, deadline: u64, quick: bool) -> Option<usize> {
    let core = place(task, deadline, quick, None, 0);
    let mask = runner_mask() & task.affinity();
    if core.is_some() {
        if SEAT.swap(0, Ordering::Relaxed) != 0 {
            SEAT_GIVEN.store(timer::now(), Ordering::Relaxed);
            SEAT_TURN.store(false, Ordering::Relaxed);
            SEATS.fetch_add(1, Ordering::Relaxed);
        }
    } else if mask != 0 {
        if SEAT_TURN.load(Ordering::Relaxed) {
            SEAT_END.store(timer::deadline_us(SEAT_US), Ordering::Relaxed);
            SEAT.store(mask, Ordering::Relaxed);
        }
        want();
    }
    core
}

pub fn post_fast(task: &mut Task, deadline: u64, fast: Option<&Fast>) -> Option<usize> {
    let _slices = section(LAP_SLICES);
    let core = place(task, deadline, false, fast, kept());
    if core.is_some() {
        SEAT_TURN.store(true, Ordering::Relaxed);
    }
    core
}

pub fn reclaim(mask: u64, until: u64) -> bool {
    let mask = runner_mask() & mask;
    let parked = (1..MAX_CORES).find(|&c| mask & (1 << c) != 0 && SLOTS[c].resting.load(Ordering::Acquire) && !SLOTS[c].kick.load(Ordering::Acquire));
    match parked {
        Some(core) => {
            RECLAIMS.fetch_add(1, Ordering::Relaxed);
            RECLAIM_UNTIL.fetch_max(until, Ordering::Relaxed);
            kick(core);
            true
        }
        None => {
            if mask != 0 {
                want();
            }
            false
        }
    }
}

pub fn reclaiming() -> bool {
    timer::now() < RECLAIM_UNTIL.load(Ordering::Relaxed)
}

pub fn reclaims() -> u64 {
    RECLAIMS.load(Ordering::Relaxed)
}

fn place(task: &mut Task, deadline: u64, quick: bool, fast: Option<&Fast>, kept: u64) -> Option<usize> {
    let mask = runner_mask() & task.affinity() & !kept;
    let free = |c: &usize| mask & (1 << c) != 0 && SLOTS[*c].state.load(Ordering::Acquire) == IDLE;
    let home = task.space_id();
    let core = (1..MAX_CORES).filter(free).find(|&c| crate::task::window(c) == home).or_else(|| (1..MAX_CORES).find(free))?;
    let slot = &SLOTS[core];
    slot.task.store(task as *mut Task as usize, Ordering::Relaxed);
    slot.deadline.store(deadline, Ordering::Relaxed);
    slot.quick.store(quick, Ordering::Relaxed);
    slot.fast.store(fast.map_or(0, |f| f as *const Fast as usize), Ordering::Relaxed);
    slot.kick.store(false, Ordering::Relaxed);
    slot.parked.store(NO_PARK, Ordering::Relaxed);
    slot.posted.store(timer::now(), Ordering::Relaxed);
    slot.state.store(POSTED, Ordering::Release);
    signal();
    Some(core)
}

pub fn poll(core: usize) -> Option<(Trap, u64)> {
    let slot = &SLOTS[core];
    if slot.state.load(Ordering::Acquire) != FINISHED {
        return None;
    }
    let _slices = section(LAP_SLICES);
    let trap = match slot.trap.load(Ordering::Relaxed) {
        0 => Trap::Irq,
        1 => Trap::Svc,
        k => Trap::Fault(k - 2),
    };
    let busy = slot.busy.load(Ordering::Relaxed);
    slot.waited.store(timer::now().saturating_sub(slot.ended.load(Ordering::Relaxed)), Ordering::Relaxed);
    slot.state.store(IDLE, Ordering::Release);
    if reclaiming() {
        NOTES.fetch_add(1, Ordering::AcqRel);
    }
    Some((trap, busy))
}

pub fn parked(core: usize) -> Option<Parked> {
    let slot = SLOTS.get(core)?;
    let until = slot.until.load(Ordering::Relaxed);
    match slot.parked.load(Ordering::Acquire) {
        PARK_FUTEX => Some(Parked::Futex(until)),
        PARK_SLEEP => Some(Parked::Sleep(until)),
        PARK_POLL => Some(Parked::Poll(until, slot.seen.load(Ordering::Relaxed))),
        _ => None,
    }
}

pub fn waited(core: usize) -> (u64, u64) {
    SLOTS.get(core).map_or((0, 0), |s| (s.waited.load(Ordering::Relaxed), s.lag.load(Ordering::Relaxed)))
}

/// Ask every core still running `l2` to let it go, and answer only
/// whether the directory can be freed right now. Never wait.
///
/// The contract with the paging side is ownership, and it is exact:
/// `Space::drop` frees the tables below the directory and the directory
/// page; `ctx::teardown` frees only the root and writes the directory's
/// own words. So no core may still hold the directory - in its CR3, in
/// its row's claim, or parked for a later teardown - when the space
/// drops, and every core that does hold it must let go on its own
/// core: a CR3 write lands where it is issued.
///
/// [`release_prepare`] does what the calling core can do itself: it
/// takes the window claims of the other cores, parks the directory on
/// every paging row that still runs it, steps this core's row off and
/// drains it. What it returns is the set of other cores that still hold
/// the directory, core 0 included - core 0 runs programs too, and a
/// mask built from the runner slots alone once freed a directory that
/// core 0's row still had parked, whose later teardown then read a root
/// out of a page somebody else owned. An empty set means the space can
/// drop now. Otherwise the caller lists the space with that mask and
/// only then calls [`release_ask`]: a core asked before the space is
/// listed could answer first and leave its bit set for ever.
/// No spinning anywhere, least of all on core 0 (CLAUDE.md).
pub fn release_prepare(l2: u64) -> u16 {
    let me = core_id();
    let mut mask: u16 = 0;
    for core in 1..SLOTS.len() {
        if core == me || crate::task::window(core) != l2 {
            continue;
        }
        // The window slot is only a claim, so it can stop claiming now:
        // the core's next resume sees a stale slot and reloads.
        crate::task::clear_window(core);
        mask |= 1 << core;
    }
    // Our own row is ours to step off right here, and the parked
    // teardown it leaves behind must drain in this same call.
    if crate::mmu::eject(l2) {
        crate::mmu::drain_parked_here();
    }
    mask | (crate::mmu::held_by(l2) as u16 & !(1u16 << me))
}

/// Ask every core in `mask` to let go of `l2`, after the caller has
/// listed the space. A runner core answers from its slot loop; core 0
/// from its main loop, woken for it.
pub fn release_ask(l2: u64, mask: u16) {
    for (core, slot) in SLOTS.iter().enumerate().skip(1) {
        if mask & (1 << core) != 0 {
            slot.release.store(l2, Ordering::Release);
        }
    }
    if mask & !1 != 0 {
        signal();
    }
    #[cfg(feature = "wyse")]
    if mask & 1 != 0 {
        CORE0_RELEASE.store(l2, Ordering::Release);
        crate::irq::wake_main();
    }
}

/// Core 0's release request. Core 0 has no slot loop, so its main loop
/// reads this word once a pass - one load when nothing is asked.
#[cfg(feature = "wyse")]
static CORE0_RELEASE: AtomicU64 = AtomicU64::new(0);

/// Core 0's answer to a release request, from the main loop.
#[cfg(feature = "wyse")]
pub fn take_release_core0() {
    if CORE0_RELEASE.load(Ordering::Relaxed) == 0 {
        return;
    }
    let gone = CORE0_RELEASE.swap(0, Ordering::AcqRel);
    if gone != 0 {
        answer_release(0, gone);
    }
}

/// Let go of `gone` on this core and clear this core's bit on every
/// listed space its row no longer holds. The request word holds one
/// directory, so a second request can overwrite the first; the sweep
/// in `free_deferred` reads the row itself, so nothing is lost by that.
fn answer_release(core: usize, gone: u64) {
    crate::task::release_window(gone);
    // Drain before the space drops: the parked teardown writes into
    // the directory page, and dropping the space frees that page.
    crate::mmu::drain_parked_here();
    crate::task::free_deferred(core);
}

fn run(slot: &Slot) {
    let task = unsafe { &mut *(slot.task.load(Ordering::Relaxed) as *mut Task) };
    let mut deadline = slot.deadline.load(Ordering::Relaxed);
    timer::arm_deadline(deadline);
    let before = timer::now();
    let slice = deadline.saturating_sub(before);
    slot.lag.store(before.saturating_sub(slot.posted.load(Ordering::Relaxed)), Ordering::Relaxed);
    let quick = slot.quick.load(Ordering::Relaxed);
    let fast = unsafe { (slot.fast.load(Ordering::Relaxed) as *const Fast).as_ref() };
    let demand = DEMAND.load(Ordering::Acquire);
    let mut idle = 0;
    let mut parked = NO_PARK;
    let mut trap = task.resume();
    let mut faulted = u64::MAX;
    let mut why = 3;
    loop {
        if let Trap::Fault(kind) = trap {
            let page = task.regs().far >> 12;
            if fast.is_none() || page == faulted || kicked(slot) || !task.quick_fault(kind) {
                break;
            }
            faulted = page;
            QUICK_FAULTS.fetch_add(1, Ordering::Relaxed);
            trap = task.resume();
            continue;
        }
        if !matches!(trap, Trap::Svc) {
            break;
        }
        faulted = u64::MAX;
        if let Some(f) = fast {
            if kicked(slot) {
                why = 1;
                break;
            }
            match fast::call(task, f, DEMAND.load(Ordering::Acquire) != demand) {
                Step::Core0 => {
                    why = 2;
                    break;
                }
                Step::Answered => {}
                Step::Yield => {
                    trap = Trap::Irq;
                }
                Step::Futex(until) => parked = park(slot, task, f, (PARK_FUTEX, 0), until, (&mut deadline, slice), &mut idle),
                Step::Sleep(until) => parked = park(slot, task, f, (PARK_SLEEP, 0), until, (&mut deadline, slice), &mut idle),
                Step::Poll(until, seen) => parked = park(slot, task, f, (PARK_POLL, seen), until, (&mut deadline, slice), &mut idle),
            }
            QUICK_CALLS.fetch_add(1, Ordering::Relaxed);
            if parked != NO_PARK || matches!(trap, Trap::Irq) || kicked(slot) {
                trap = Trap::Irq;
                break;
            }
        } else if quick && clock_here(task) {
            QUICK_CALLS.fetch_add(1, Ordering::Relaxed);
        } else {
            break;
        }
        trap = task.resume();
    }
    timer::disarm();
    let after = timer::now();
    let busy = after.saturating_sub(before).saturating_sub(idle);
    slot.ended.store(after, Ordering::Relaxed);
    add_work(core_id(), busy);
    slot.busy.store(busy, Ordering::Relaxed);
    if matches!(trap, Trap::Svc) {
        match task.regs().x[8] {
            73 => SVC_ENDS[why].fetch_add(1, Ordering::Relaxed),
            22 => SVC_ENDS[why + 4].fetch_add(1, Ordering::Relaxed),
            _ => 0,
        };
    }
    let code = match trap {
        Trap::Irq => 0,
        Trap::Svc => 1,
        Trap::Fault(k) => k + 2,
    };
    slot.trap.store(code, Ordering::Relaxed);
    slot.parked.store(parked, Ordering::Relaxed);
    slot.state.store(FINISHED, Ordering::SeqCst);
    FINISHED_SLICES.fetch_add(1, Ordering::AcqRel);
    if LOCAL.load(Ordering::SeqCst) {
        crate::irq::wake_main();
    }
    signal();
}

fn kicked(slot: &Slot) -> bool {
    cpu::dmb_ish();
    slot.kick.load(Ordering::Acquire)
}

fn park(slot: &Slot, task: &mut Task, fast: &Fast, (kind, mut seen): (u32, u64), until: u64, (deadline, slice): (&mut u64, u64), idle: &mut u64) -> u32 {
    let start = timer::now();
    let hold = (*deadline).max(start + timer::us_to_ticks(PARK_US));
    let demand = DEMAND.load(Ordering::Acquire);
    let sleeper = fast.sleeper();
    PARKS.fetch_add(1, Ordering::Relaxed);
    // On the Arm ports the event stream ends every wfe nap in a few
    // microseconds, so a core with no timer armed still reaches its deadline.
    // x86 has no event stream: a parked core halts until an interrupt or an
    // event store, and with the timer disarmed nothing came, so a timed sleep
    // or poll whose process had no other live process to kick the core
    // never ended (every sleep under a waiting parent hung). Arm the wake for
    // whichever of the sleep's end or the hold time is first. Cost: two
    // local-APIC deadline writes per park, on the parking core only, and
    // no core 0 work; a parked core wakes once at the deadline instead of
    // never.
    #[cfg(target_arch = "x86_64")]
    timer::arm_deadline(until.min(hold));
    #[cfg(not(target_arch = "x86_64"))]
    timer::disarm();
    slot.resting.store(true, Ordering::Release);
    timer::event_stream(true);
    let outcome = loop {
        if kind == PARK_FUTEX && sleeper.woken() {
            futex::finish(sleeper);
            break NO_PARK;
        }
        if kind == PARK_POLL && fast::events() != seen {
            let now = fast::events();
            match fast::repoll(task, fast) {
                Polled::Ready => break NO_PARK,
                Polled::Waiting => seen = now,
                Polled::Core0 => {
                    slot.until.store(until, Ordering::Relaxed);
                    slot.seen.store(seen, Ordering::Relaxed);
                    HANDED.fetch_add(1, Ordering::Relaxed);
                    break kind;
                }
            }
        }
        let now = timer::now();
        if now >= until {
            if kind == PARK_FUTEX && !futex::finish(sleeper) {
                fast::put_result(task, syscall::ETIMEDOUT as u64);
            }
            if kind == PARK_POLL {
                if !fast::expire(task) {
                    slot.until.store(until, Ordering::Relaxed);
                    slot.seen.store(seen, Ordering::Relaxed);
                    HANDED.fetch_add(1, Ordering::Relaxed);
                    break kind;
                }
                fast::put_result(task, 0);
            }
            break NO_PARK;
        }
        if now >= hold || kicked(slot) || DEMAND.load(Ordering::Acquire) != demand {
            if kind == PARK_FUTEX && !sleeper.hand_to_core0() {
                futex::finish(sleeper);
                break NO_PARK;
            }
            slot.until.store(until, Ordering::Relaxed);
            slot.seen.store(seen, Ordering::Relaxed);
            HANDED.fetch_add(1, Ordering::Relaxed);
            break kind;
        }
        take_irqs(core_id());
        cpu::wfe();
    };
    timer::event_stream(false);
    slot.resting.store(false, Ordering::Release);
    let now = timer::now();
    *idle += now.saturating_sub(start);
    if outcome == NO_PARK {
        if now >= *deadline {
            *deadline = now + slice;
            slot.deadline.store(*deadline, Ordering::Relaxed);
        }
        timer::arm_deadline(*deadline);
    }
    outcome
}

fn clock_here(task: &mut Task) -> bool {
    let regs = task.regs();
    let tp = regs.x[1];
    if regs.x[8] != CLOCK_GETTIME || !(mmu::USER_BASE..=TIMESPEC_END).contains(&tp) {
        return false;
    }
    let Some(ts) = crate::syscall::clock(regs.x[0]) else { return false };
    let (secs, nanos) = ts.split_at(8);
    let word = |b: &[u8]| u64::from_le_bytes(b.try_into().unwrap_or([0; 8]));
    if !crate::exception::store_user(tp, word(secs)) || !crate::exception::store_user(tp + 8, word(nanos)) {
        return false;
    }
    fast::put_result(task, 0);
    true
}

#[unsafe(no_mangle)]
extern "C" fn secondary_main(core: u64) -> ! {
    let core = core as usize % MAX_CORES;
    cpu::mask_all();
    mmu::use_core_table(TABLE_OF[core].load(Ordering::Acquire));
    crate::irq::init_core(core);
    // After `init_core` and not before: until then this core's local APIC is
    // off, and an x2APIC register write stops the core with a #GP.
    #[cfg(all(feature = "wyse", target_arch = "x86_64"))]
    crate::thermal::init(core);
    if timer::irq_works() {
        RUNNERS.fetch_or(1 << core, Ordering::AcqRel);
    }
    #[cfg(all(feature = "wyse", target_arch = "x86_64"))]
    crate::irq::x86::set_up(core);
    ONLINE.fetch_add(1, Ordering::AcqRel);
    let slot = &SLOTS[core];
    let mut seen = GEN.load(Ordering::Acquire);
    loop {
        // The thermal cap: one relaxed load per pass and a compare; a
        // register write only when the shared generation moved. Nothing while
        // cool. Off the Wyse (no pstate cap) this compiles to nothing.
        #[cfg(all(feature = "wyse", target_arch = "x86_64"))]
        crate::thermal::cap_check(core);
        take_irqs(core);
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
            answer_release(core, gone);
        }
        if slot.state.load(Ordering::Acquire) == POSTED {
            run(slot);
            continue;
        }
        idle_wait(core);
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
    signal();
    run_claims(round);
    while DONE.load(Ordering::Acquire) < n {
        core::hint::spin_loop();
    }
    BUSY.store(false, Ordering::Release);
}
