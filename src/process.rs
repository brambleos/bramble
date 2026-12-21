use alloc::string::String;
use alloc::sync::Arc;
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
    /// The argument vector, NUL-separated and at most 4096 bytes, as `/proc/PID/cmdline`
    /// prints it. A fork inherits its parent's; an execve replaces it. The kernel keeps
    /// none, which is why the command column of a kernel thread is empty there.
    pub args: Arc<[u8]>,
    pub kind: Kind,
    pub started: u64,
    /// Which turn of the pid counter this entry is. `NEXT` wraps, so a pid can
    /// come round again; a reference that must not follow the number into a
    /// later process carries this stamp as well.
    pub born: u64,
    pub cpu: u64,
    pub mem: u64,
    pub core: Option<usize>,
    pub running: bool,
    pub stopped: bool,
    pub zombie: bool,
    pub pgid: u32,
    pub sid: u32,
    local: u64,
    posted: u64,
    sender: (u32, u32),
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
/// Counts process births, one ahead of every `start`. Only `start` and the two
/// exit paths touch it, and a pidfd open reads it once, so it is never hot.
static BORN: AtomicU64 = AtomicU64::new(1);
static CURRENT: AtomicU32 = AtomicU32::new(0);
static BOOT: AtomicU64 = AtomicU64::new(0);
static GONE_LOCAL: AtomicU64 = AtomicU64::new(0);
static ENDS: AtomicU64 = AtomicU64::new(0);
static MACHINE: SpinLock<(&str, u64)> = SpinLock::new(("", 0));

pub fn set_machine(board: &'static str, ram: u64) {
    *MACHINE.lock() = (board, ram);
}

pub fn machine() -> (&'static str, u64) {
    *MACHINE.lock()
}

pub fn boot() -> u64 {
    BOOT.load(Ordering::Relaxed)
}

pub fn since_boot() -> u64 {
    timer::now().saturating_sub(boot())
}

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
        args: Arc::from([]),
        kind: Kind::Kernel,
        started: boot,
        born: 0,
        cpu: 0,
        mem: 0,
        core: None,
        running: false,
        stopped: false,
        zombie: false,
        pgid: 1,
        sid: 1,
        local: 0,
        posted: 0,
        sender: (0, 0),
    });
}

pub fn set_current(pid: u32) {
    CURRENT.store(pid, Ordering::Relaxed);
}

pub fn current() -> u32 {
    CURRENT.load(Ordering::Relaxed)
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
        args: Arc::from([]),
        kind,
        started: timer::now(),
        born: BORN.fetch_add(1, Ordering::Relaxed),
        cpu: 0,
        mem: 0,
        core: None,
        running: false,
        stopped: false,
        zombie: false,
        pgid: pid,
        sid: pid,
        local: 0,
        posted: 0,
        sender: (0, 0),
    };
    let mut t = TABLE.lock();
    if t.try_reserve(1).is_ok() {
        t.push(p);
    }
    drop(t);
    sample();
    pid
}

pub fn ends() -> u64 {
    ENDS.load(Ordering::Acquire)
}

pub fn end(pid: u32) {
    ENDS.fetch_add(1, Ordering::AcqRel);
    crate::shell::process_gone(pid);
    let mut t = TABLE.lock();
    let mut born = 0;
    if let Some(i) = t.iter().position(|p| p.pid == pid) {
        GONE_LOCAL.fetch_add(t[i].local, Ordering::Relaxed);
        born = t[i].born;
        t.swap_remove(i);
    }
    drop(t);
    crate::shell::pidfd::ended(pid, born);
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
    ENDS.fetch_add(1, Ordering::AcqRel);
    let mut born = 0;
    if let Some(p) = TABLE.lock().iter_mut().find(|p| p.pid == pid) {
        p.zombie = true;
        p.running = false;
        p.core = None;
        born = p.born;
    }
    // A zombie has finished, which is what a process descriptor waits for.
    crate::shell::pidfd::ended(pid, born);
}

pub fn set_group(pid: u32, pgid: u32, sid: u32) {
    if let Some(p) = TABLE.lock().iter_mut().find(|p| p.pid == pid) {
        p.pgid = pgid;
        p.sid = sid;
    }
}

static POSTS: AtomicU64 = AtomicU64::new(0);

pub fn posts() -> u64 {
    POSTS.load(Ordering::Acquire)
}

pub fn post(pid: u32, sig: u32, from: u32, uid: u32) -> bool {
    if !(1..=64).contains(&sig) {
        return false;
    }
    let mut t = TABLE.lock();
    let Some(p) = t.iter_mut().find(|p| p.pid == pid) else { return false };
    p.posted |= 1 << (sig - 1);
    p.sender = (from, uid);
    drop(t);
    POSTS.fetch_add(1, Ordering::AcqRel);
    true
}

pub fn take_posted(pid: u32) -> Option<(u64, u32, u32)> {
    let mut t = TABLE.lock();
    let p = t.iter_mut().find(|p| p.pid == pid && p.posted != 0)?;
    let bits = core::mem::take(&mut p.posted);
    Some((bits, p.sender.0, p.sender.1))
}

pub fn set_uid(pid: u32, uid: u32) {
    if let Some(p) = TABLE.lock().iter_mut().find(|p| p.pid == pid) {
        p.uid = uid;
    }
}

pub fn rename(pid: u32, name: &str) {
    if let Some(p) = TABLE.lock().iter_mut().find(|p| p.pid == pid) {
        p.name = String::from(name);
    }
}

/// How many bytes an argument vector may occupy, NULs included: the page the kernel
/// reads it from, as `/proc` keeps it.
pub const ARGS_MAX: usize = 4096;

/// Pack an argument vector the way `/proc/PID/cmdline` carries it: NUL between the
/// arguments, no NUL after the last (the reader adds that one). Arguments that would
/// push the vector past the page stop the packing, cut back on a NUL boundary.
pub fn pack_args(argv: &[&str]) -> Arc<[u8]> {
    let mut v: Vec<u8> = Vec::new();
    for a in argv {
        if !v.is_empty() {
            v.push(0);
        }
        v.extend_from_slice(a.as_bytes());
        if v.len() > ARGS_MAX {
            match v.iter().rposition(|&b| b == 0) {
                Some(pos) => v.truncate(pos),
                None => v.truncate(ARGS_MAX),
            }
            break;
        }
    }
    Arc::from(v)
}

/// The argument vector of a process, space-joined, as `ps` prints it: what the
/// process would have typed to be started again. Empty for the kernel.
pub fn cmdline_str(args: &[u8]) -> String {
    let mut out = String::new();
    for part in args.split(|&b| b == 0) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&String::from_utf8_lossy(part));
    }
    out
}

pub fn set_args(pid: u32, argv: &[&str]) {
    if let Some(p) = TABLE.lock().iter_mut().find(|p| p.pid == pid) {
        p.args = pack_args(argv);
    }
}

/// A fork carries its parent's command line until an execve replaces it.
pub fn copy_args(from: u32, to: u32) {
    let mut t = TABLE.lock();
    let src = t.iter().find(|p| p.pid == from).map(|p| p.args.clone());
    if let (Some(a), Some(dst)) = (src, t.iter_mut().find(|p| p.pid == to)) {
        dst.args = a;
    }
}

/// The one rule for signalling rights, the one kill(2), pkill, killall and the
/// window-signal queue all apply: the kernel is never signalled, and a user who
/// is not root reaches only a process of their own uid (the real uid covers the
/// setuid case). A zombie that passes this rule simply drops the signal, as the
/// kernel does, which is why the rule does not look at `zombie`: `kill` of a
/// zombie still succeeds. Returns the negated errno.
pub fn may_signal(uid: u32, ruid: u32, target: &Process) -> Result<(), i32> {
    if target.kind == Kind::Kernel || target.pid <= 1 {
        return Err(crate::syscall::EPERM as i32);
    }
    if uid != 0 && target.uid != uid && target.uid != ruid {
        return Err(crate::syscall::EPERM as i32);
    }
    Ok(())
}

/// What one entry of the table says about a process, without the sample and the
/// clone the list does for the process browser. A signal, or a descriptor that
/// has to say whether the process it names is still the same one, needs these
/// four things and nothing else.
pub fn peek(pid: u32) -> Option<(u32, Kind, u64, bool)> {
    let t = TABLE.lock();
    t.iter().find(|p| p.pid == pid).map(|p| (p.uid, p.kind, p.born, p.zombie))
}

/// The processor time of one process, in the arch timer's ticks. `list` is the
/// answer for a screen that shows every process; a caller that wants one number
/// must not pay for the load sample and the clone of the whole table with it.
pub fn cpu_of(pid: u32) -> Option<u64> {
    let t = TABLE.lock();
    t.iter().find(|p| p.pid == pid).map(|p| p.cpu)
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

pub fn of_user(uid: u32) -> Vec<u32> {
    TABLE.lock().iter().filter(|p| p.uid == uid && p.kind != Kind::Kernel).map(|p| p.pid).collect()
}

pub fn one(pid: u32) -> Option<Process> {
    TABLE.lock().iter().find(|p| p.pid == pid).cloned()
}

pub fn exists(pid: u32) -> bool {
    TABLE.lock().iter().any(|p| p.pid == pid)
}

pub fn alive(pid: u32) -> bool {
    TABLE.lock().iter().any(|p| p.pid == pid && !p.zombie)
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
