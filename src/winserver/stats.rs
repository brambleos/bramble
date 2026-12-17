use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::sync::SpinLock;
use crate::timer;

const KEEP: usize = 512;

struct Ring {
    v: [u32; KEEP],
    n: usize,
    at: usize,
}

impl Ring {
    const fn new() -> Self {
        Ring { v: [0; KEEP], n: 0, at: 0 }
    }

    fn push(&mut self, us: u64) {
        self.v[self.at] = us.min(u32::MAX as u64) as u32;
        self.at = (self.at + 1) % KEEP;
        self.n = (self.n + 1).min(KEEP);
    }

    fn line(&self, what: &str, unit: &str) -> String {
        if self.n == 0 {
            return format!("{what}: none yet\n");
        }
        let mut v: Vec<u32> = self.v[..self.n].to_vec();
        v.sort_unstable();
        let at = |q: usize| v[((self.n - 1) * q / 100).min(self.n - 1)] as f32 / 1000.0;
        format!("{what}: median {:.1} ms, 95th {:.1} ms, worst {:.1} ms (last {} {unit})\n", at(50), at(95), at(100), self.n)
    }

    fn line_us(&self, what: &str, unit: &str) -> String {
        if self.n == 0 {
            return format!("{what}: none yet\n");
        }
        let mut v: Vec<u32> = self.v[..self.n].to_vec();
        v.sort_unstable();
        let at = |q: usize| v[((self.n - 1) * q / 100).min(self.n - 1)];
        format!("{what}: median {} us, 95th {} us, worst {} us (last {} {unit})\n", at(50), at(95), at(100), self.n)
    }
}

struct Stats {
    frames: Ring,
    input: Ring,
    input_present: Ring,
    present_stale: u64,
    pictures: Ring,
    presents: Ring,
    shared: u64,
    copied: u64,
    count: u64,
    since: u64,
}

impl Stats {
    const fn new(since: u64) -> Self {
        Stats { frames: Ring::new(), input: Ring::new(), input_present: Ring::new(), present_stale: 0, pictures: Ring::new(), presents: Ring::new(), shared: 0, copied: 0, count: 0, since }
    }
}

static STATS: SpinLock<Stats> = SpinLock::new(Stats::new(0));

static LAPS: [core::sync::atomic::AtomicU64; 3] = [const { core::sync::atomic::AtomicU64::new(0) }; 3];

pub fn lap(ran: bool, ticks: u64) {
    use core::sync::atomic::Ordering::Relaxed;
    LAPS[usize::from(ran)].fetch_add(1, Relaxed);
    LAPS[2].fetch_add(ticks, Relaxed);
}

static HELLO: [core::sync::atomic::AtomicU64; 18] = [const { core::sync::atomic::AtomicU64::new(0) }; 18];
const HELLO_NAMES: [&str; 9] = ["hello", "log", "power", "prefs", "set_prefs", "status", "do", "frame", "report"];

pub fn hello(op: u64, ticks: u64) {
    use core::sync::atomic::Ordering::Relaxed;
    let i = (op as usize).min(8);
    HELLO[i].fetch_add(1, Relaxed);
    HELLO[9 + i].fetch_add(ticks, Relaxed);
}

pub fn speed_line() -> String {
    use core::sync::atomic::Ordering::Relaxed;
    let mut out = format!("window server poll: {} turns skipped, {} run, {} us running\n", LAPS[0].load(Relaxed), LAPS[1].load(Relaxed), timer::ticks_to_us(LAPS[2].load(Relaxed)));
    out += "window server call 1050:";
    for (i, name) in HELLO_NAMES.iter().enumerate() {
        out += &format!(" {name} {}/{}us", HELLO[i].load(Relaxed), timer::ticks_to_us(HELLO[9 + i].load(Relaxed)));
    }
    out.push('\n');
    out
}

pub fn frame(start: u64, end: u64) {
    let mut s = STATS.lock();
    if s.since == 0 {
        s.since = start;
    }
    s.count += 1;
    s.frames.push(timer::ticks_to_us(end.saturating_sub(start)));
    if let Some(at) = crate::input::take_pending() {
        s.input.push(timer::ticks_to_us(end.saturating_sub(at)));
    }
}

pub fn picture(start: u64, end: u64) {
    STATS.lock().pictures.push(timer::ticks_to_us(end.saturating_sub(start)));
}

static LAST_PRESENT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// When a frame last reached the screen, in ticks; 0 until the first
/// present. The deep-idle picker reads it to keep every core in the
/// shallow park while the desktop is being drawn.
#[cfg_attr(not(feature = "wyse"), allow(dead_code))]
pub fn last_present() -> u64 {
    LAST_PRESENT.load(core::sync::atomic::Ordering::Relaxed)
}

pub fn present(start: u64, end: u64, shared: bool) {
    let mut s = STATS.lock();
    LAST_PRESENT.store(end, core::sync::atomic::Ordering::Relaxed);
    s.presents.push(timer::ticks_to_us(end.saturating_sub(start)));
    if shared {
        s.shared += 1;
    } else {
        s.copied += 1;
    }
    if let Some(at) = crate::input::take_present() {
        let age = end.saturating_sub(at);
        // A key that caused no redraw (a modifier on its own) leaves the
        // marker until the next visible present; a sample that old is not a
        // latency, so it is counted separately instead of skewing the ring.
        if age <= timer::us_to_ticks(1_000_000) {
            s.input_present.push(timer::ticks_to_us(age));
        } else {
            s.present_stale += 1;
        }
    }
}

pub fn idle() {
    let _ = crate::input::take_pending();
}

pub fn reset() {
    *STATS.lock() = Stats::new(timer::now());
}

pub fn report(ram: u64) -> String {
    let s = STATS.lock();
    let secs = if s.since == 0 { 0.0 } else { timer::ticks_to_us(timer::now().saturating_sub(s.since)) as f32 / 1e6 };
    let mut out = format!("desktop: {} frames in {secs:.1} s, {}\n", s.count, if crate::gpu::active() { "composited by the display engine" } else { "composited on the CPU" });
    out += &s.frames.line("frame time", "frames");
    out += &s.input.line("input to screen", "inputs");
    out += &s.input_present.line("input to present", "inputs");
    if s.present_stale > 0 {
        out += &format!("input to present: {} keys caused no redraw within 1 s, not counted\n", s.present_stale);
    }
    out += &s.pictures.line("picture decoding", "pictures");
    out += &s.presents.line_us("window presents", "presents");
    out += &format!("window presents: {} from shared surfaces, {} copied\n", s.shared, s.copied);
    drop(s);
    let (heap, _) = crate::heap::usage();
    let (_, pool) = crate::dma::usage();
    let apps: Vec<crate::process::Process> = crate::process::list().into_iter().filter(|p| p.mem > 0).collect();
    let app_mem: u64 = apps.iter().map(|p| p.mem).sum();
    out += &format!(
        "memory: kernel heap {}, display and device buffers {}, programs {} in {} processes, of {}\n",
        crate::vfs::human(heap as u64),
        crate::vfs::human(pool as u64),
        crate::vfs::human(app_mem),
        apps.len(),
        crate::vfs::human(ram)
    );
    out.push_str(&speed_line());
    #[cfg(feature = "gpu-sim")]
    out.push_str(&crate::gpu::sim_summary());
    out
}
