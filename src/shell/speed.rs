use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::sync::SpinLock;
use crate::timer;

const CALLS: usize = 1152;
const THREADS_MAX: usize = 2048;
/// How many threads the report lists: the ones that took the most time. Writing a line for
/// each of 2048 kept core 0 for 27 ms.
const THREADS_SHOWN: usize = 256;
const BUCKETS: [u64; 5] = [10, 100, 1_000, 10_000, u64::MAX];

#[derive(Clone, Copy, Default)]
struct Count {
    n: u64,
    ticks: u64,
}

#[derive(Clone, Copy, Default)]
struct Thread {
    tgid: u32,
    window: bool,
    calls: u64,
    call_ticks: u64,
    away: u64,
    local: u64,
    slices: u64,
    wait: u64,
    lag: u64,
    /// The same buckets as the global `wait_hist`, for this thread alone: a
    /// sum and a count give a mean, and only a histogram says how many of
    /// the waits were the long ones. `wmax` is the worst single wait.
    whist: [u64; BUCKETS.len()],
    wmax: u64,
    lhist: [u64; BUCKETS.len()],
    lmax: u64,
    blocked: u64,
    retried: u64,
    wasted: u64,
    faults: u64,
    fault_ticks: u64,
    last: u64,
    last_args: [u64; 3],
    last_blocked: bool,
}

struct Stats {
    since: u64,
    calls: [Count; CALLS],
    callers: BTreeMap<(u64, u32), u64>,
    threads: BTreeMap<u32, Thread>,
    waits: [u64; BUCKETS.len()],
    wait_ticks: u64,
    lags: [u64; BUCKETS.len()],
    lag_ticks: u64,
}

static STATS: SpinLock<Option<Stats>> = SpinLock::new(None);
static PRESENTS: AtomicU64 = AtomicU64::new(0);
static PRESENT_BYTES: AtomicU64 = AtomicU64::new(0);
static SWAPS: AtomicU64 = AtomicU64::new(0);
static SWAP_PIXELS: AtomicU64 = AtomicU64::new(0);
static FILE_PAGES: AtomicU64 = AtomicU64::new(0);
static FILE_TICKS: AtomicU64 = AtomicU64::new(0);
static WATCHING: AtomicBool = AtomicBool::new(false);
const HOT: [u64; 8] = [72, 113, 211, 212, 73, 22, 63, 98];
static ORIGINS: [AtomicU64; HOT.len() * 4] = [const { AtomicU64::new(0) }; HOT.len() * 4];
static CLOCKS: [AtomicU64; 14] = [const { AtomicU64::new(0) }; 14];

fn hot(number: u64) -> Option<usize> {
    HOT.iter().position(|&h| h == number)
}

pub(super) fn origin(number: u64, class: usize) {
    if let Some(h) = hot(number) {
        ORIGINS[h * 4 + class.min(3)].fetch_add(1, Ordering::Relaxed);
    }
}

pub(super) fn clock_id(id: u64) {
    let slot = if (id as i64) < 0 { 12 } else if id < 12 { id as usize } else { 13 };
    CLOCKS[slot].fetch_add(1, Ordering::Relaxed);
}

pub fn presented(bytes: u64) {
    PRESENTS.fetch_add(1, Ordering::Relaxed);
    PRESENT_BYTES.fetch_add(bytes, Ordering::Relaxed);
}

pub fn paged_in(ticks: u64) {
    FILE_PAGES.fetch_add(1, Ordering::Relaxed);
    FILE_TICKS.fetch_add(ticks, Ordering::Relaxed);
}

pub fn swapped(pixels: u64) {
    SWAPS.fetch_add(1, Ordering::Relaxed);
    SWAP_PIXELS.fetch_add(pixels, Ordering::Relaxed);
}

fn with(f: impl FnOnce(&mut Stats)) {
    let mut g = STATS.lock();
    let s = g.get_or_insert_with(|| Stats {
        since: timer::now(),
        calls: [Count::default(); CALLS],
        callers: BTreeMap::new(),
        threads: BTreeMap::new(),
        waits: [0; BUCKETS.len()],
        wait_ticks: 0,
        lags: [0; BUCKETS.len()],
        lag_ticks: 0,
    });
    f(s)
}

fn bucket(ticks: u64) -> usize {
    let us = timer::ticks_to_us(ticks);
    BUCKETS.iter().position(|&b| us < b).unwrap_or(BUCKETS.len() - 1)
}

/// Keeps the `keep` threads that took the most time, and forgets the others: most have ended.
fn busiest(threads: &mut BTreeMap<u32, Thread>, keep: usize) {
    if threads.len() > keep {
        let mut took: Vec<u64> = threads.values().map(|t| t.away + t.call_ticks).collect();
        took.sort_unstable_by(|a, b| b.cmp(a));
        let (least, mut left) = (took[keep], keep);
        threads.retain(|_, t| {
            let stays = left > 0 && t.away + t.call_ticks > least;
            left -= usize::from(stays);
            stays
        });
    }
}

fn thread(s: &mut Stats, tid: u32, tgid: u32, window: bool) -> Option<&mut Thread> {
    if !WATCHING.load(Ordering::Relaxed) {
        return None;
    }
    if s.threads.len() >= THREADS_MAX && !s.threads.contains_key(&tid) {
        busiest(&mut s.threads, THREADS_MAX / 2);
    }
    let t = s.threads.entry(tid).or_default();
    t.tgid = tgid;
    t.window = window;
    Some(t)
}

fn slot(number: u64) -> Option<usize> {
    match number {
        0..1024 => Some(number as usize),
        1024..1152 => Some(number as usize),
        _ => None,
    }
}

pub(super) fn slice(tid: u32, tgid: u32, window: bool, busy: u64, wait: u64, lag: u64) {
    with(|s| {
        let (wb, lb) = (bucket(wait), bucket(lag));
        s.waits[wb] += 1;
        s.wait_ticks += wait;
        s.lags[lb] += 1;
        s.lag_ticks += lag;
        if let Some(t) = thread(s, tid, tgid, window) {
            t.away += busy;
            t.slices += 1;
            t.wait += wait;
            t.lag += lag;
            t.whist[wb] += 1;
            t.wmax = t.wmax.max(wait);
            t.lhist[lb] += 1;
            t.lmax = t.lmax.max(lag);
        }
    });
}

pub(super) fn local(tid: u32, tgid: u32, window: bool, ran: u64) {
    with(|s| {
        if let Some(t) = thread(s, tid, tgid, window) {
            t.local += ran;
        }
    });
}

pub(super) fn call(tid: u32, tgid: u32, window: bool, number: u64, args: [u64; 3], ticks: u64, retry: bool, blocked: bool) {
    with(|s| {
        if let Some(i) = slot(number) {
            s.calls[i].n += 1;
            s.calls[i].ticks += ticks;
        }
        if hot(number).is_some_and(|h| h < 4) && (s.callers.contains_key(&(number, tgid)) || s.callers.len() < THREADS_MAX) {
            *s.callers.entry((number, tgid)).or_default() += 1;
        }
        if let Some(t) = thread(s, tid, tgid, window) {
            t.calls += 1;
            // The thread's latest system call and whether it is still waiting in
            // it: what `last` on a /proc/bramble/speed thread line shows when a
            // program hangs. Cost: four stores while speed is being watched.
            t.last = number;
            t.last_args = args;
            t.last_blocked = blocked;
            t.call_ticks += ticks;
            t.blocked += u64::from(blocked);
            t.retried += u64::from(retry);
            t.wasted += u64::from(retry && blocked);
        }
    });
}

pub(super) fn fault(tid: u32, tgid: u32, window: bool, ticks: u64) {
    with(|s| {
        if let Some(t) = thread(s, tid, tgid, window) {
            t.faults += 1;
            t.fault_ticks += ticks;
        }
    });
}

fn us(ticks: u64) -> u64 {
    timer::ticks_to_us(ticks)
}

fn name_of(tid: u32, tgid: u32) -> String {
    if tid == tgid {
        return crate::process::list().into_iter().find(|p| p.pid == tid).map_or_else(|| String::from("-"), |p| String::from(super::app::comm(&p.name)));
    }
    super::threads::name(tid).unwrap_or_else(|| String::from("-"))
}

#[cfg(not(feature = "wyse"))]
static DUE_NOW: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

#[cfg(not(feature = "wyse"))]
pub fn due_now(source: usize) {
    if let Some(c) = DUE_NOW.get(source) {
        c.fetch_add(1, Ordering::Relaxed);
    }
}

pub fn proc_text() -> String {
    WATCHING.store(true, Ordering::Relaxed);
    let mut out = String::new();
    let (since, calls, mut threads, waits, wait_ticks, lags, lag_ticks, callers) = {
        let g = STATS.lock();
        let Some(s) = g.as_ref() else { return String::from("speed: nothing counted yet\n") };
        (s.since, s.calls, s.threads.clone(), s.waits, s.wait_ticks, s.lags, s.lag_ticks, s.callers.clone())
    };
    let _ = write!(out, "core0_origin");
    for (h, nr) in HOT.iter().enumerate() {
        let o = |c: usize| ORIGINS[h * 4 + c].load(Ordering::Relaxed);
        let _ = write!(out, " | {nr} local {} core {} retry {} other {}", o(0), o(1), o(2), o(3));
    }
    let c = CLOCKS.each_ref().map(|c| c.load(Ordering::Relaxed));
    let _ = writeln!(out, "\ncore0_clocks realtime {} monotonic {} process_cpu {} thread_cpu {} monotonic_raw {} realtime_coarse {} monotonic_coarse {} boottime {} other_low {} cpu_of_pid {} high {}", c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7], c[8] + c[9] + c[10] + c[11], c[12], c[13]);
    let _ = write!(out, "core0_callers");
    for nr in HOT.iter().take(4) {
        let mut top: Vec<(u64, u32)> = callers.iter().filter(|((n, _), _)| n == nr).map(|((_, tgid), c)| (*c, *tgid)).collect();
        top.sort_by_key(|t| core::cmp::Reverse(t.0));
        let _ = write!(out, " | {nr}");
        for (c, tgid) in top.iter().take(5) {
            let _ = write!(out, " {}:{}", name_of(*tgid, *tgid).replace(' ', "_"), c);
        }
    }
    let d = super::fast::declines();
    let _ = write!(out, "\nfast_declined local_answers {}", super::group::local_answers());
    for (k, nr) in [113, 211, 212].iter().enumerate() {
        let _ = write!(out, " | {nr} strict {} filters {} clock {} store {} no_socket {} flags {} would_block {} other {}", d[k * 8], d[k * 8 + 1], d[k * 8 + 2], d[k * 8 + 3], d[k * 8 + 4], d[k * 8 + 5], d[k * 8 + 6], d[k * 8 + 7]);
    }
    let _ = writeln!(out);
    let now = timer::now();
    let total: u64 = calls.iter().map(|c| c.n).sum();
    let total_ticks: u64 = calls.iter().map(|c| c.ticks).sum();
    let slices: u64 = waits.iter().sum();
    let _ = writeln!(out, "seconds {}", us(now - since) / 1_000_000);
    #[cfg(feature = "wyse")]
    if let Some(mhz) = crate::arch::pstate::measured() {
        let _ = writeln!(out, "core0_mhz {mhz} while working, since the last look");
    }
    // The thermal line: one status MSR read for the current package
    // temperature, the firmware's limits, the cap state, and the interrupt
    // count. `None` (no sensor) shows the sensor-absent line instead.
    #[cfg(feature = "wyse")]
    if let Some(line) = crate::thermal::speed_line() {
        let _ = writeln!(out, "{line}");
    }
    let _ = writeln!(out, "calls {} core0_us {}", total, us(total_ticks));
    let _ = writeln!(out, "slices {} wait_us {} lag_us {}", slices, us(wait_ticks), us(lag_ticks));
    let _ = writeln!(out, "wait_hist <10us {} <100us {} <1ms {} <10ms {} >=10ms {}", waits[0], waits[1], waits[2], waits[3], waits[4]);
    let _ = writeln!(out, "lag_hist <10us {} <100us {} <1ms {} <10ms {} >=10ms {}", lags[0], lags[1], lags[2], lags[3], lags[4]);
    let busy = crate::process::busy_cores();
    let _ = write!(out, "cores");
    for (i, b) in busy.iter().enumerate() {
        let _ = write!(out, " {}:{}", i, us(*b) / 1000);
    }
    let _ = write!(out, " idle0_ms {}", us(timer::idle_ticks()) / 1000);
    for (c, (state, age, late)) in crate::smp::slot_ages().iter().enumerate().take(busy.len()).skip(1) {
        let _ = write!(out, " slot{c} {state}/{}/{}", us(*age) / 1000, us(*late) / 1000);
    }
    let _ = writeln!(out);
    let _ = write!(out, "core0_loop_ms");
    for (name, t) in crate::smp::LAP_NAMES.iter().zip(crate::smp::laps()) {
        let _ = write!(out, " {name} {}", us(t) / 1000);
    }
    let [loops, services, steps] = crate::smp::passes();
    let _ = writeln!(out, " loops {loops} service_steps {services} group_steps {steps}");
    // The rule is on the pass, not on the second: the worst pass, what ran in the
    // passes over the budget (`over10`), and the worst stretch of each lap (`laps`).
    let (worst, hist, work, over, lap_worst) = crate::smp::pass_report();
    let _ = write!(
        out,
        "core0_worst pass_us {} budget_us {} passes <10us {} <100us {} <1ms {} <10ms {} >=10ms {} work_us {}; over10",
        us(worst),
        crate::smp::PASS_BUDGET_US,
        hist[0],
        hist[1],
        hist[2],
        hist[3],
        hist[4],
        us(work)
    );
    for (name, t) in crate::smp::LAP_NAMES.iter().zip(over.iter()) {
        if *t > 0 {
            let _ = write!(out, " {name} {}", us(*t));
        }
    }
    let _ = write!(out, "; laps");
    for (name, t) in crate::smp::LAP_NAMES.iter().zip(lap_worst.iter()) {
        if *t > 0 {
            let _ = write!(out, " {name} {}", us(*t));
        }
    }
    let _ = writeln!(out);
    let sw = crate::swap::core0_cost();
    let _ = writeln!(
        out,
        "swap_core0 polls {} poll_us {} worst_poll_us {} pages {} | write_in_poll_us {} worst {} | write_demand_us {} worst {} | read_us {} worst {}",
        sw[0], sw[1], sw[2], sw[3], sw[4], sw[5], sw[6], sw[7], sw[8], sw[9]
    );
    // The wake census, on every board. `core0_loop_ms` says what core 0 spent
    // its time on; this says how many times it was dragged out of sleep to do
    // any of it, which is the number that matters on a machine whose console is a
    // polled 16550 and whose idle cost is therefore per-wake rather than per-second.
    {
        let wakes = crate::idle_wakes();
        let idle_ms = us(timer::idle_ticks()) / 1_000;
        let secs = (us(now - since) / 1_000_000).max(1);
        // Since-boot averages hide the thing being asked about, which is what the
        // machine does when nobody is using it: the boot burst of DNS, DHCP and
        // login is a large share of the total in the first minute. So remember
        // where the last read left off and report the window between reads, which
        // is what a pair of `cat /proc/bramble/speed` around a `sleep` measures.
        static LAST: [core::sync::atomic::AtomicU64; 3] = [const { core::sync::atomic::AtomicU64::new(0) }; 3];
        let seen_wakes = LAST[0].swap(wakes, core::sync::atomic::Ordering::Relaxed);
        let seen_now = LAST[1].swap(now, core::sync::atomic::Ordering::Relaxed);
        let seen_busy = LAST[2].swap(busy.first().copied().unwrap_or(0), core::sync::atomic::Ordering::Relaxed);
        let span = us(now.saturating_sub(seen_now)) / 1_000_000;
        let (dw, db) = (wakes - seen_wakes, busy.first().copied().unwrap_or(0).saturating_sub(seen_busy));
        let window = if seen_now == 0 {
            String::from("first")
        } else {
            alloc::format!(
                "wake_per_s {}/s busy {:.2}% over {} s",
                if span > 0 { dw / span.max(1) } else { 0 },
                if span > 0 { us(db) as f64 / 10_000.0 / span as f64 } else { 0.0 },
                span
            )
        };
        let _ = writeln!(
            out,
            "core0_idle wakes {wakes} wake_per_s {} idle_ms {idle_ms} busy_ms {} | {}",
            wakes / secs,
            busy.first().copied().map_or(0, |b| us(b) / 1_000),
            window
        );
    }
    #[cfg(feature = "wyse")]
    let _ = writeln!(out, "core_sleep {} {}", crate::cpu::sleeps_in(), crate::idle::report());
    #[cfg(not(feature = "wyse"))]
    {
        let d = DUE_NOW.each_ref().map(|c| c.load(Ordering::Relaxed));
        let w = super::service::due_whys();
        let _ = writeln!(out, "core0_due_now session {} deadline {} services {} (files {} futex {} timer {}) winserver {}", d[0], d[1], d[2], w[0], w[1], w[2], d[3]);
        let r = crate::smp::rest_counts();
        let _ = writeln!(out, "core0_rest waits {} woken_for_nothing {} irqs {}", r[0], r[1], crate::irq::handled());
    }
    // The same census on the Wyse, where the Pi line is compiled out because it
    // asks after sources that machine does not have. The six that remain are the
    // six the Wyse idle wait actually folds together, so this is the list of what
    // is allowed to wake core 0 and how far off each one is right now - which is
    // how a 1.5 ms cadence that nobody chose gets found instead of argued about.
    #[cfg(feature = "wyse")]
    {
        let now = timer::now();
        let ahead = |t: u64| if t >= now { us(t - now) as i64 } else { -(us(now - t) as i64) };
        let opt = |t: Option<u64>| t.map_or(String::from("-"), |t| alloc::format!("{}", ahead(t)));
        let _ = writeln!(
            out,
            "core0_wake_in_us usb {} net {} console {} keys {} services {} winserver {}",
            ahead(crate::usb::next_wake(now)),
            ahead(crate::net::next_wake(now)),
            opt(crate::console::settle(now)),
            opt(crate::input::next_deadline()),
            opt(super::service::next_wake()),
            opt(crate::winserver::next_wake()),
        );
    }
    #[cfg(not(feature = "wyse"))]
    {
        let now = timer::now();
        let ahead = |t: u64| if t >= now { us(t - now) as i64 } else { -(us(now - t) as i64) };
        let opt = |t: Option<u64>| t.map_or(String::from("-"), |t| alloc::format!("{}", ahead(t)));
        let _ = writeln!(
            out,
            "core0_wake_in_us usb {} net {} sound {} input {} bluetooth {} console {} | busy vfs {} swap {} uart {} block {} | waiting uart {} keys {} bluetooth {}",
            ahead(crate::usb::next_wake(now)),
            ahead(crate::net::next_wake(now)),
            ahead(crate::sound::next_wake(now)),
            opt(crate::input::next_deadline()),
            opt(crate::bluetooth::next_wake(now)),
            opt(crate::console::settle(now)),
            crate::vfs::checking() as u8,
            crate::swap::busy() as u8,
            crate::uart::pending() as u8,
            crate::block::busy() as u8,
            crate::uart::has_input() as u8,
            crate::input::has_input() as u8,
            crate::bluetooth::has_input() as u8
        );
    }
    let [prints, print_us, redraws, redraw_us] = crate::console::costs();
    let _ = writeln!(out, "console prints {prints} us {print_us} redraws {redraws} us {redraw_us}");
    #[cfg(feature = "wyse")]
    {
        let (sent, dropped, waiting, each) = crate::uart::tx_stats();
        let _ = writeln!(out, "serial present {} sent {sent} dropped {dropped} waiting {waiting} ns_per_char {each}", crate::uart::present() as u8);
    }
    let _ = writeln!(out, "presents {} present_bytes {} swaps {} swap_pixels {}", PRESENTS.load(Ordering::Relaxed), PRESENT_BYTES.load(Ordering::Relaxed), SWAPS.load(Ordering::Relaxed), SWAP_PIXELS.load(Ordering::Relaxed));
    let (stirs, keyed) = super::files::stir_counts();
    let _ = writeln!(out, "events {stirs} keyed {keyed} net {} notify {}", crate::net::events(), crate::notify::events());
    let (parks, handed) = crate::smp::parks();
    let (file_reads, file_writes) = super::files::quick_file_counts();
    let [scans, watches, scan_us, blocked_forever, blocked_timed, ready, waiting, to_core0] = super::event::epoll_counts();
    let _ = writeln!(out, "epoll scans {scans} watches {watches} scan_us {scan_us} blocked_forever {blocked_forever} blocked_timed {blocked_timed} on_cores_ready {ready} on_cores_waiting {waiting} on_cores_to_core0 {to_core0}");
    let p = super::app::ppoll_whys();
    let _ = writeln!(out, "ppoll_why calls {} retries {} all_quick {} pty {} terminal {} tcp {} udp {} packet {} unix {} pair {} inotify {} timer_signal {} event_other {} other {} quick_sigmask {} quick_many {} quick_retry {} quick_local {} quick_posted {}", p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7], p[8], p[9], p[10], p[11], p[12], p[13], p[14], p[15], p[16], p[17], p[18]);
    let r = super::sock::recv_whys();
    let _ = writeln!(out, "recvfrom_why tcp {}/{}/{} udp {}/{}/{} other {}/{}/{}", r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7], r[8]);
    let w = super::files::walks();
    let _ = writeln!(out, "paths on_cores stat {} access {} to_core0 relative {} special {} miss_last {} miss_dir {} link {} crosses {} linked {} stale {} uncopied {}", w[0], w[1], w[2], w[3], w[4], w[10], w[5], w[6], w[7], w[8], w[9]);
    let [other, overflow, keyless, own, torn, unkeyed] = super::files::whys();
    let _ = writeln!(out, "retry_why other {other} overflow {overflow} keyless {keyless} own {own} torn {torn} unkeyed {unkeyed}");
    let (made, sends) = super::sock::packet_report();
    let _ = write!(out, "packet_sockets sends {} with_fds {}", sends[0], sends[1]);
    for (name, kind, n) in made {
        let _ = write!(out, " {name}:{}:{n}", ["seq_pair", "dgram_pair", "seq_conn", "dgram"][kind as usize % 4]);
    }
    let _ = writeln!(out);
    let [tcp_reads, net_polls, udp_polls, packet_polls, notify_polls] = super::files::quick_net_counts();
    let _ = writeln!(out, "tcp_reads_on_cores {tcp_reads} net_polls_on_cores {net_polls} udp_polls {udp_polls} packet_polls {packet_polls} inotify_polls {notify_polls}");
    let n = crate::net::lap_counts();
    let w = super::unavail::wifi_wakes();
    let _ = writeln!(out, "net_lap turns {} quiet {} full {} touched {} due {} device {} locked {} frames {} full_us {} wifi_woken {} wifi_checks {} wifi_polled {}", n[0], n[1], n[2], n[3], n[4], n[5], n[6], n[7], n[8], w[0], w[1], w[2]);
    #[cfg(feature = "wyse")]
    crate::net::rtl8111::pci::report(&mut out);
    let _ = write!(out, "{}", super::unavail::speed_line());
    let _ = writeln!(out, "reclaims {} waited_out {} kept_for_apps {}", crate::smp::reclaims(), super::group::waited_out(), crate::smp::seats());
    // What a removal is waiting on before it can hand its pages back. `lost` is the one
    // that matters, and it is the count behind the `pages lost` line; `taken` says how
    // often the .bss backlog was not enough and a heap receipt carried the wait instead,
    // which is the ordinary answer to a big unmap. `receipts` are the pages in use now,
    // `taken` all the pages the heap has ever given one, and `high` the deepest backlog
    // a single core has owed. Cost: nine atomic loads, on a file nobody reads in a loop.
    let (quarantined, deferred, chained, full, lost) = crate::mmu::reclaim_state();
    let (receipts, high, taken) = crate::mmu::reclaim_backlog();
    let _ = writeln!(
        out,
        "unmap quarantine {quarantined} deferred {deferred} chained {chained} receipts {receipts} taken {taken} high {high} full {full} lost {lost}"
    );
    let c = super::group::clone_times().map(crate::timer::ticks_to_us);
    let raw = super::group::clone_times();
    let _ = writeln!(out, "clone_us threads {} copy {} name {} table {} rest {} forks {} copy {} name {} table {} rest {} vforks {} copy {} name {} table {} rest {}", raw[0], c[1], c[2], c[3], c[4], raw[5], c[6], c[7], c[8], c[9], raw[10], c[11], c[12], c[13], c[14]);
    let f = crate::task::fork_times();
    let _ = writeln!(out, "fork_copy forks {} image_us {} walk_us {} share_us {} image_kib {} pages_kib {} vmas {}", f[0], crate::timer::ticks_to_us(f[1]), crate::timer::ticks_to_us(f[2]), crate::timer::ticks_to_us(f[6]), f[3] >> 10, f[4] >> 10, f[5]);
    // The same removal seen from the other end, and the damage report. `breaks` is a
    // frame that came off the heap's frames list with its free mark gone: somebody wrote
    // to it after it was given back, which only happens if a page was freed while a core
    // that was never asked still held a writable translation, and the write landed on the
    // list's own link - so the next allocation of that class got a wild pointer, which is
    // the crash this catcher exists to explain instead of. `double` is a frame handed
    // back twice, refused. Cost: four loads and, when something is broken, one lock held
    // long enough to copy two words.
    let (broken, doubled) = crate::heap::break_count();
    let _ = writeln!(out, "frames lost {lost} full {full} breaks {broken} double {doubled}");
    if let Some(bad) = crate::heap::smashed() {
        let _ = writeln!(
            out,
            "  bad frame {:x} {} by {} core {} link {:x} free #{}",
            bad.frame,
            if bad.double { "twice freed" } else { "written over" },
            match bad.site & 0xff {
                crate::heap::site::TASK_RELEASE => "unmap",
                crate::heap::site::QUARANTINE => "quarantine",
                crate::heap::site::FRAME_FREE => "free_frame",
                crate::heap::site::FRAME_ARRAY => "free array",
                crate::heap::site::DEALLOC => "dealloc",
                crate::heap::site::EVICT => "eviction",
                _ => "never pushed",
            },
            (bad.site >> 8) & 0xff,
            bad.mark,
            bad.freed
        );
    }
    let p = super::group::picks();
    let x = super::group::pick_misses();
    let _ = writeln!(out, "picks calls {} rebuilds {} evaluated {} torn {} stir_checks {} stir_us {} empty {} queued {} pick_us {} scan_us {} handed_unkeyed {} | pick_missed {} run_wanted {} run {} loose {} keyed {} sleep {} page {} futex {} shell {} other {} raced {} late {}", p[0], p[1], p[2], p[3], p[4], crate::timer::ticks_to_us(p[5]), p[6], p[7], crate::timer::ticks_to_us(p[8]), crate::timer::ticks_to_us(p[9]), p[11], x[0], x[1], x[2], x[3], x[4], x[5], x[6], x[7], x[8], x[9], x[10], x[11]);
    let w = super::app::ws_times();
    let _ = writeln!(out, "ws_display buffer {}/{}us free {}/{}us flush {}/{}us planes {}/{}us engine {}/{}us reason {}/{}us sim {}/{}us live {}/{}us", w[0], crate::timer::ticks_to_us(w[8]), w[1], crate::timer::ticks_to_us(w[9]), w[2], crate::timer::ticks_to_us(w[10]), w[3], crate::timer::ticks_to_us(w[11]), w[4], crate::timer::ticks_to_us(w[12]), w[5], crate::timer::ticks_to_us(w[13]), w[6], crate::timer::ticks_to_us(w[14]), w[7], crate::timer::ticks_to_us(w[15]));
    let o = super::app::poll_origins();
    let w = crate::smp::svc_ends();
    let x = super::app::poll_wasted();
    let _ = writeln!(out, "poll_wasted ppoll timer {} stirred {} signal {} handed_timer {} handed_stirred {} handed_signal {} | epoll timer {} stirred {} signal {} handed_timer {} handed_stirred {} handed_signal {}", x[1], x[2], x[3], x[4], x[5], x[6], x[9], x[10], x[11], x[12], x[13], x[14]);
    let _ = writeln!(out, "poll_origin ppoll other {} timer {} stirred {} signal {} handed_timer {} handed_stirred {} handed_signal {} core_or_local {} | epoll other {} timer {} stirred {} signal {} handed_timer {} handed_stirred {} handed_signal {} core_or_local {} | svc_ends ppoll kicked {} core0 {} no_fast {} | epoll kicked {} core0 {} no_fast {}", o[0], o[1], o[2], o[3], o[4], o[5], o[6], o[7], o[8], o[9], o[10], o[11], o[12], o[13], o[14], o[15], w[1], w[2], w[3], w[5], w[6], w[7]);
    let e = super::app::epoll_whys();
    let c = super::fast::poll_core0();
    let _ = writeln!(out, "poll_to_core0 epoll calls {} sigmask {} retry {} local {} posted {} | fast ppoll sigmask {} timeout {} no_mirror {} count {} load {} no_entry {} no_poll {} store {} no_sleep {} | fast epoll sigmask {} no_mirror {} user {} not_set {} no_wait {} no_sleep {}", e[0], e[1], e[2], e[3], e[4], c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7], c[8], c[9], c[10], c[11], c[12], c[13], c[14]);
    let m = super::fast::mm_calls();
    let _ = writeln!(out, "mm_on_cores mmap {} munmap {} mprotect {}", m[0], m[1], m[2]);
    let _ = writeln!(out, "calls_on_cores {} parks {parks} handed {handed} futex_wakes {} faults_on_cores {} file_reads_on_cores {file_reads} file_writes_on_cores {file_writes}", crate::smp::quick_calls(), crate::futex::wakes(), crate::smp::quick_faults());
    let g = crate::task::gate_counters();
    let _ = writeln!(out, "mm_gate enter_spins {} enter_spin_iters {} enter_spin_us {} enter_worst_us {} away_gave_main {} away_ran_out {}", g[0], g[1], us(g[2]), us(g[3]), g[4], g[5]);
    out.push_str("mm_away");
    for (name, [count, ticks, most]) in crate::task::AWAY_NAMES.iter().zip(crate::task::away_times()) {
        let _ = write!(out, " {name} {count} {}us most {}us", us(ticks), us(most));
    }
    let _ = writeln!(out, " areas_most {}", crate::task::areas_most());
    let _ = writeln!(out, "file_pages {} file_us {}", FILE_PAGES.load(Ordering::Relaxed), us(FILE_TICKS.load(Ordering::Relaxed)));
    let [issued, waits, claimed, failed, issue_us, swap] = crate::task::pagein::stats();
    let _ = writeln!(out, "file_async reads {issued} waits {waits} done {claimed} failed {failed} wait_us {issue_us} swap {swap} fell_back {} vfs_busy {}", crate::task::pagein::fallbacks(), crate::vfs::busy_count());
    let [queued, direct, commit_direct, commit_waits] = crate::fs::bfs::data_writes();
    let _ = writeln!(out, "file_writes queued {queued} direct {direct} commit_direct {commit_direct} commit_waits {commit_waits}");
    let w = crate::vfs::direct_whys();
    let _ = writeln!(out, "direct_why crowded {} fsync {} rename {} close {} flush {} sync {} writeback {} other {}", w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]);
    let q = super::files::quick_write_whys();
    let _ = writeln!(out, "quick_write_why big {} append {} sync {} notes {} copy {} claim {} no_pages {} size {} unmirrored {} no_writeback {} crowded {} window {} absent {} room {} unknown {} frame {} locked {} empty {} read_only {}", q[0], q[1], q[2], q[3], q[4], q[5], q[6], q[7], q[8], q[9], q[10], q[11], q[12], q[13], q[14], q[15], q[16], q[17], q[18]);
    let u = crate::vfs::uncached_whys();
    let _ = writeln!(out, "uncached_why empty {} ramfs {} remote {} swap {} too_big {} stale {}", u[0], u[1], u[2], u[3], u[4], u[5]);
    let b = super::files::big_writes();
    let _ = writeln!(out, "big_writes on_cores {} bytes {} short {} fell_back {}", b[0], b[1], b[2], b[3]);
    let e = super::files::write_entry();
    let _ = writeln!(out, "write_entry calls {} node_us {} copy_us {} vfs_us {} vfs_device_us {} bytes {}", e[0], e[1], e[2], e[3], e[4], e[5]);
    let [fsyncs, waits, data_us, flush_us, settled, grouped, inline, groups] = crate::vfs::fsync_parts();
    let p = crate::fs::bfs::commit_parts();
    let _ = writeln!(out, "fsync_parts calls {fsyncs} waits {waits} data_us {data_us} flush_us {flush_us} settled {settled} grouped {grouped} inline {inline} groups {groups} timed {} background {} checkpoint {} async {} commits {} settle_us {} encode_us {} node_write_us {} region_us {} flush1_us {} sb_us {} flush2_us {} nodes {} node_runs {} regions {}", crate::vfs::timed_commits(), p[11], p[12], p[13], p[10], p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7], p[8], p[9]);
    let w = super::files::write_kinds();
    let _ = writeln!(out, "write_kinds socket {} {} event {} {} pipe {} {} terminal {} {} file {} {} pty {} {} other {} {}", w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7], w[8], w[9], w[10], w[11], w[12], w[13]);
    let d = crate::block::dev_parts();
    let _ = writeln!(out, "device_us read {} {} write {} {} flush {} {} queue {} {} progress {} {}", d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7], d[8], d[9]);
    let r = crate::block::refusals();
    let _ = writeln!(out, "device_refused bad {} busy {} full {}", r[0], r[1], r[2]);
    let mp = super::app::map_parts();
    let _ = writeln!(out, "map_file shared {} {} private_exec {} {} private_data {} {} exec_check {} {} eager {} path {} {} scans {} {} kept {}", mp[0], mp[1], mp[2], mp[3], mp[4], mp[5], mp[6], mp[7], mp[8], mp[10], mp[11], mp[12], mp[13], mp[14]);
    let sh = crate::vfs::device_share();
    let _ = writeln!(out, "device_share crowded_us {} fsync_data_us {} buffer_us {}", sh[0], sh[1], sh[2]);
    let pk = crate::vfs::queue_parks();
    let _ = writeln!(out, "queue_parks write {} fsync {} rename {}", pk[0], pk[1], pk[2]);
    let q = crate::vfs::poll_parts();
    let _ = writeln!(out, "poll_parts block {} swap {} attach {} touched {} wanted {} writeback {} check {} system {}", q[0], q[1], q[2], q[3], q[4], q[5], q[6], q[7]);
    let a = crate::vfs::applied();
    let _ = writeln!(out, "touched_applied calls {} files {} us {}", a[0], a[1], a[2]);
    let l = crate::vfs::write_lookup();
    let _ = writeln!(out, "write_lookup calls {} lookup_us {} after_us {} bytes {} applied_us {}", l[0], l[1], l[2], l[3], l[4]);
    let p = crate::vfs::write_parts();
    let _ = writeln!(out, "write_parts quick {} crowded {} {} meta {} {} buffer {} {} direct {} {} bytes {}", p[0], p[2], p[3], p[4], p[5], p[6], p[7], p[8], p[9], p[10]);
    let (names, attrs, hits, misses) = crate::vfs::names::usage();
    let _ = writeln!(out, "names {names} attrs {attrs} hits {hits} misses {misses}");
    let mut by: Vec<(usize, Count)> = calls.iter().copied().enumerate().filter(|(_, c)| c.n > 0).collect();
    by.sort_by_key(|c| core::cmp::Reverse(c.1.n));
    for (nr, c) in by.iter().take(64) {
        let _ = writeln!(out, "call {} {} {}", nr, c.n, us(c.ticks));
    }
    let all = threads.len();
    busiest(&mut threads, THREADS_SHOWN);
    let _ = writeln!(out, "threads {all} seen, {} shown", threads.len());
    for (tid, t) in threads.iter() {
        let _ = writeln!(
            out,
            "thread {} {} {} {} calls {} call_us {} away_us {} local_us {} slices {} wait_us {} lag_us {} blocked {} retried {} wasted {} faults {} fault_us {} whist {} {} {} {} {} wmax_us {} lhist {} {} {} {} {} lmax_us {} last {} {} {:#x} {:#x} {:#x}",
            tid,
            t.tgid,
            if t.window { "w" } else { "p" },
            name_of(*tid, t.tgid).replace(' ', "_"),
            t.calls,
            us(t.call_ticks),
            us(t.away),
            us(t.local),
            t.slices,
            us(t.wait),
            us(t.lag),
            t.blocked,
            t.retried,
            t.wasted,
            t.faults,
            us(t.fault_ticks),
            t.whist[0],
            t.whist[1],
            t.whist[2],
            t.whist[3],
            t.whist[4],
            us(t.wmax),
            t.lhist[0],
            t.lhist[1],
            t.lhist[2],
            t.lhist[3],
            t.lhist[4],
            us(t.lmax),
            t.last,
            if t.last_blocked { "waiting" } else { "done" },
            t.last_args[0],
            t.last_args[1],
            t.last_args[2]
        );
    }
    out
}
