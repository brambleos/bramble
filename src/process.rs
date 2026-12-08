use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::sync::SpinLock;
use crate::{smp, timer};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Kernel,
    Shell,
    App,
    Window,
}

#[derive(Clone)]
pub struct Process {
    pub pid: u32,
    pub ppid: u32,
    pub uid: u32,
    pub name: String,
    pub kind: Kind,
    pub started: u64,
    pub cpu: u64,
    pub mem: u64,
    pub core: Option<usize>,
    pub running: bool,
    pub stopped: bool,
    pub zombie: bool,
    local: u64,
}

impl Process {
    pub fn state(&self) -> char {
        if self.zombie {
            'Z'
        } else if self.stopped {
            'T'
        } else if self.running || self.core.is_some() {
            'R'
        } else {
            'S'
        }
    }
}

struct Load {
    next: u64,
    avg: [u64; 3],
}

static TABLE: SpinLock<Vec<Process>> = SpinLock::new(Vec::new());
static LOAD: SpinLock<Load> = SpinLock::new(Load { next: 0, avg: [0; 3] });
static NEXT: AtomicU32 = AtomicU32::new(2);
static BOOT: AtomicU64 = AtomicU64::new(0);
static GONE_LOCAL: AtomicU64 = AtomicU64::new(0);

const FSHIFT: u32 = 11;
const FIXED_1: u64 = 1 << FSHIFT;
const EXP: [u64; 3] = [1884, 2014, 2037];
const LOAD_US: u64 = 5_000_000;
const LOAD_CATCHUP: u32 = 720;

pub fn init(boot: u64) {
    BOOT.store(boot, Ordering::Relaxed);
    LOAD.lock().next = boot + timer::us_to_ticks(LOAD_US);
    let mut t = TABLE.lock();
    t.clear();
    t.push(Process {
        pid: 1,
        ppid: 0,
        uid: 0,
        name: String::from("kernel"),
        kind: Kind::Kernel,
        started: boot,
        cpu: 0,
        mem: 0,
        core: None,
        running: false,
        stopped: false,
        zombie: false,
        local: 0,
    });
}

pub fn next_id() -> u32 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub fn start(ppid: u32, uid: u32, name: &str, kind: Kind) -> u32 {
    let pid = NEXT.fetch_add(1, Ordering::Relaxed);
    let p = Process {
        pid,
        ppid,
        uid,
        name: String::from(name),
        kind,
        started: timer::now(),
        cpu: 0,
        mem: 0,
        core: None,
        running: false,
        stopped: false,
        zombie: false,
        local: 0,
    };
    let mut t = TABLE.lock();
    if t.try_reserve(1).is_ok() {
        t.push(p);
    }
    drop(t);
    sample();
    pid
}

pub fn end(pid: u32) {
    let mut t = TABLE.lock();
    if let Some(i) = t.iter().position(|p| p.pid == pid) {
        GONE_LOCAL.fetch_add(t[i].local, Ordering::Relaxed);
        t.swap_remove(i);
    }
    drop(t);
    sample();
}

pub fn account(pid: u32, away: u64, local: u64, span: u64, mem: u64, core: Option<usize>) {
    let mut t = TABLE.lock();
    if let Some(p) = t.iter_mut().find(|p| p.pid == pid) {
        let ran = away + local;
        p.cpu += ran;
        p.local += local;
        p.running = span > 0 && ran * 2 >= span;
        p.mem = mem;
        p.core = core;
    }
    drop(t);
    sample();
}

pub fn zombie(pid: u32) {
    if let Some(p) = TABLE.lock().iter_mut().find(|p| p.pid == pid) {
        p.zombie = true;
        p.running = false;
        p.core = None;
    }
}

pub fn rename(pid: u32, name: &str) {
    if let Some(p) = TABLE.lock().iter_mut().find(|p| p.pid == pid) {
        p.name = String::from(name);
    }
}

pub fn list() -> Vec<Process> {
    sample();
    let mut out = TABLE.lock().clone();
    let now = timer::now();
    let busy0 = now.saturating_sub(BOOT.load(Ordering::Relaxed)).saturating_sub(timer::idle_ticks());
    let apps: u64 = out.iter().map(|p| p.local).sum::<u64>() + GONE_LOCAL.load(Ordering::Relaxed);
    if let Some(k) = out.iter_mut().find(|p| p.kind == Kind::Kernel) {
        k.cpu = busy0.saturating_sub(apps);
        k.mem = crate::mmu::kernel_size();
    }
    out
}

pub fn exists(pid: u32) -> bool {
    TABLE.lock().iter().any(|p| p.pid == pid)
}

pub fn load() -> [u64; 3] {
    sample();
    let avg = LOAD.lock().avg;
    avg.map(|a| a * 100 / FIXED_1)
}

pub fn busy_cores() -> Vec<u64> {
    let mut out = Vec::new();
    out.push(timer::now().saturating_sub(BOOT.load(Ordering::Relaxed)).saturating_sub(timer::idle_ticks()));
    for core in 1..smp::online() {
        out.push(smp::core_work(core));
    }
    out
}

fn sample() {
    let now = timer::now();
    let mut l = LOAD.lock();
    if now < l.next {
        return;
    }
    let active = TABLE.lock().iter().filter(|p| p.kind != Kind::Kernel && p.state() == 'R').count() as u64;
    let step = timer::us_to_ticks(LOAD_US);
    let mut rounds = 0;
    while now >= l.next && rounds < LOAD_CATCHUP {
        for (avg, exp) in l.avg.iter_mut().zip(EXP) {
            *avg = (*avg * exp + active * FIXED_1 * (FIXED_1 - exp)) >> FSHIFT;
        }
        l.next += step;
        rounds += 1;
    }
    if now >= l.next {
        l.next = now + step;
    }
}
