use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{RefCell, RefMut};
use core::sync::atomic::Ordering::Relaxed;

use super::app::{self as host, State, Usage, AWAY_US, HOME_US, MOVE_US, SLICE_US};
use super::commands::{self, Ctx, Out};
use super::fast::{self, Fast};
use super::files;
use super::turn::{Shell, Turn};
use super::{dev, Session};
use crate::process::{self, Kind};
use crate::syscall::{self, Call, EFAULT, EINVAL};
use crate::task::{Start, Task, Trap};
use crate::vfs;
use crate::{accounts, app, console, futex, pi, println, smp, syscall as calls, timer};

mod coredump;
mod queue;
mod seccomp;
mod sigwait;
mod trace;

pub use queue::missed as pick_misses;
use queue::touch;

use trace::Debug;
pub(super) use trace::calls_waiting;
pub(super) use trace::{auxv, ulimit};

const SIGHUP: u32 = 1;
const SIGINT: u32 = 2;
const SIGKILL: u32 = 9;
const SIGSEGV: u32 = 11;
const SIGPIPE: u32 = 13;
const SIGCHLD: u32 = 17;
const SIGCONT: u32 = 18;
const SIGSTOP: u32 = 19;
const SIGTSTP: u32 = 20;
const SIGTTIN: u32 = 21;
const SIGTTOU: u32 = 22;
const SIGURG: u32 = 23;
const SIGWINCH: u32 = 28;
const NSIG: u32 = 64;

const SIG_DFL: u64 = 0;
const SIG_IGN: u64 = 1;
const SA_SIGINFO: u64 = 4;
const SA_NOCLDSTOP: u64 = 1;
const SA_NOCLDWAIT: u64 = 2;
const SA_RESTORER: u64 = 0x0400_0000;
const SA_RESTART: u64 = 0x1000_0000;
const SA_NODEFER: u64 = 0x4000_0000;
const SA_RESETHAND: u64 = 0x8000_0000;
const SI_USER: i32 = 0;
const SI_KERNEL: i32 = 0x80;
const SI_TKILL: i32 = -6;
const SI_TIMER: i32 = -2;
const SI_MESGQ: i32 = -3;
const SI_QUEUE: i32 = -1;
const ITIMERSPEC: u64 = 32;
const TIMERS_MAX: usize = 32;
const CLD_EXITED: i32 = 1;
const CLD_KILLED: i32 = 2;
const CLD_DUMPED: i32 = 3;
const CLD_STOPPED: i32 = 5;
const CLD_CONTINUED: i32 = 6;
const CONTINUED: i32 = 0xffff;
pub(super) const SIGINFO: usize = 128;
const SIGALRM: u32 = 14;
const SIGVTALRM: u32 = 26;
const SIGPROF: u32 = 27;
const ITIMERVAL: u64 = 32;

/// The length, in bytes, of the user instruction that enters a syscall:
/// the arm64 `svc` is 4, the x86 `syscall` is 2. Shared with the window
/// scheduler's (`proc.rs`) rewind sites, which had the arm64 length baked
/// in and broke the retry on the Wyse.
#[cfg(feature = "wyse")]
pub const SYS_INSN: u64 = 2;
#[cfg(not(feature = "wyse"))]
pub const SYS_INSN: u64 = 4;

/// Store a syscall answer in the result register: x0 on arm64, RAX (x[8])
/// on x86.
#[cfg(feature = "wyse")]
fn store_result(r: &mut crate::exception::Regs, v: u64) {
    r.x[8] = v;
}
#[cfg(not(feature = "wyse"))]
fn store_result(r: &mut crate::exception::Regs, v: u64) {
    r.x[0] = v;
}

const CLONE_VM: u64 = 0x100;
const CLONE_FILES: u64 = 0x400;
const CLONE_SIGHAND: u64 = 0x800;
const CLONE_VFORK: u64 = 0x4000;
const CLONE_THREAD: u64 = 0x10000;
const CLONE_SETTLS: u64 = 0x80000;
const CLONE_PARENT_SETTID: u64 = 0x10_0000;
const CLONE_CHILD_CLEARTID: u64 = 0x20_0000;
const CLONE_CHILD_SETTID: u64 = 0x100_0000;

const WNOHANG: u64 = 1;
const WAIT_STOPPED: u64 = 2;
const WAIT_EXITED: u64 = 4;
const WAIT_CONTINUED: u64 = 8;
const WAIT_NOWAIT: u64 = 0x0100_0000;
const P_ALL: u64 = 0;
const P_PID: u64 = 1;
/// `waitid` by process descriptor: the first argument is a pidfd, not a number,
/// so it names a process rather than whatever holds that number now.
const P_PIDFD: u64 = 4;
const P_PGID: u64 = 2;
const RLIMIT_CORE: u64 = 4;
/// The first signal of those that queue, and how many may wait in one thread.
pub(super) const SIGRTMIN: u32 = 32;
pub(super) const QUEUED_MAX: usize = 1024;
const WAIT_FLAGS: u64 = 1 | 2 | 8 | 0x4000_0000 | 0x8000_0000;
const RUSAGE: usize = 144;

const UCONTEXT: u64 = 128;
const MCONTEXT: u64 = UCONTEXT + 176;
const FRAME: u64 = MCONTEXT + 288 + 4096;
const FPSIMD_MAGIC: u32 = 0x4650_8001;
const FPSIMD_SIZE: u32 = 528;

const TIOCGPGRP: u64 = 0x540f;
const TIOCSPGRP: u64 = 0x5410;
const TIOCGSID: u64 = 0x5429;
const TIOCSCTTY: u64 = 0x540e;
const TIOCNOTTY: u64 = 0x5422;

const FUTEX_WAIT: u64 = 0;
const FUTEX_WAKE: u64 = 1;
const FUTEX_REQUEUE: u64 = 3;
const FUTEX_CMP_REQUEUE: u64 = 4;
const FUTEX_WAIT_BITSET: u64 = 9;
const FUTEX_WAKE_BITSET: u64 = 10;
const FUTEX_CLOCK_REALTIME: u64 = 256;
const FUTEX_PRIVATE: u64 = 128;
/// The three a `PTHREAD_PRIO_INHERIT` mutex is built from.
const FUTEX_LOCK_PI: u64 = 6;
const FUTEX_UNLOCK_PI: u64 = 7;
const FUTEX_TRYLOCK_PI: u64 = 8;
const ETIMEDOUT: i64 = -110;
const NEVER: u64 = u64::MAX;

const RETRY_US: u64 = 10_000;
const WANT_US: u64 = 1_000;

static WAITED_OUT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
static LOCAL_ANSWERS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn local_answers() -> u64 {
    LOCAL_ANSWERS.load(Relaxed)
}
static PICKS: [core::sync::atomic::AtomicU64; 12] = [const { core::sync::atomic::AtomicU64::new(0) }; 12];

pub fn picks() -> [u64; 12] {
    PICKS.each_ref().map(|c| c.load(core::sync::atomic::Ordering::Relaxed))
}
static CLONE_TIME: [core::sync::atomic::AtomicU64; 15] = [const { core::sync::atomic::AtomicU64::new(0) }; 15];

pub fn clone_times() -> [u64; 15] {
    CLONE_TIME.each_ref().map(|c| c.load(core::sync::atomic::Ordering::Relaxed))
}

pub fn waited_out() -> u64 {
    WAITED_OUT.load(core::sync::atomic::Ordering::Relaxed)
}
pub(super) const KEYED_RETRY_US: u64 = 100_000;

/// The poll-pass cadence for a group with no local interactive member: the
/// pass then only reports usage, runs the context poll and sweeps tty
/// signals, none of which serves an interactive local job, so it stretches.
/// At the SLICE_US cadence it made core 0's service deadline the dominant
/// idle wake on the Wyse (about 90 timer wakes/s, all owned by launchd's
/// group); 100 ms costs daemons only usage and tty-signal granularity.
const QUIET_PASS_US: u64 = 100_000;
const IDLE_US: u64 = 1_000;
const MEMBERS_MAX: usize = 1024;
const ARGS_MAX: usize = 4096;
const ARG_BYTES: usize = 256 << 10;
const PAGE: u64 = 4096;
const ENOEXEC: i64 = -8;
const E2BIG: i64 = -7;
const EAGAIN: i64 = -11;
const SHELL_DEPTH: usize = 3;
const TERMINAL: u32 = app::PERM_HOME | app::PERM_DRIVES | app::PERM_NETWORK | app::PERM_ACCOUNTS | app::PERM_SHELL;
#[derive(Clone, Copy, PartialEq)]
enum Park {
    Run,
    Retry(u64, u64),
    Sleep(u64),
    Page(u64, u64),
    Vfork(u32),
    Futex(u64),
    Gone,
    Shell(u64),
    Busy,
    Traced,
}

pub(super) enum Fd {
    Open(Rc<RefCell<files::Desc>>),
    Dup(usize),
    Close,
}

pub(super) enum Image {
    App(Box<host::Loaded>),
    Shell { once: Option<String>, env: Vec<(String, String)>, interactive: bool },
}

struct Exec {
    pid: u32,
    image: Image,
    fds: Vec<(usize, Fd)>,
    cwd: String,
}

struct Execs(Vec<Exec>);

unsafe impl Send for Execs {}

static EXECS: crate::sync::SpinLock<Execs> = crate::sync::SpinLock::new(Execs(Vec::new()));
static SHELLS: crate::sync::SpinLock<Vec<u32>> = crate::sync::SpinLock::new(Vec::new());

pub(super) fn in_shell(pid: u32) -> bool {
    SHELLS.lock().contains(&pid)
}

pub(super) fn exec(pid: u32, image: Image, fds: Vec<(usize, Fd)>, cwd: String) {
    EXECS.lock().0.push(Exec { pid, image, fds, cwd });
}

fn take_exec(pid: u32) -> Option<Exec> {
    let mut list = EXECS.lock();
    let at = list.0.iter().position(|e| e.pid == pid)?;
    Some(list.0.remove(at))
}

struct Member {
    pid: u32,
    tgid: u32,
    ppid: u32,
    pgid: u32,
    sid: u32,
    name: String,
    task: Option<Box<Task>>,
    table: Option<Rc<RefCell<files::Table>>>,
    retry: Option<u64>,
    rewound: Option<u64>,
    handed: bool,
    reposted: bool,
    wanted: u64,
    stirs: Option<files::Stirs>,
    state: State,
    status: Option<i32>,
    park: Park,
    pending: u64,
    suspend: Option<[u8; 8]>,
    info: Vec<(u32, Info)>,
    on_core: Option<usize>,
    /// Back from its core with a trap that `after` has not looked at yet.
    landed: bool,
    away: bool,
    usage: Usage,
    shell: Option<Box<Shell>>,
    timers: Timers,
    debug: Debug,
    stopped: bool,
    report: Option<i32>,
    fast: Box<Fast>,
    /// True while the thread sits in a wait for a priority-inheriting lock, so
    /// that the wait's waking tells a grant from an ordinary FUTEX_WAKE.
    pi_wait: bool,
    /// Whether the runner of this thread's core was already asked to give it
    /// back for a thread lent a standing: asked once per placement, not on
    /// every pick, so a boost cannot hammer the runners.
    kicked: bool,
    stamp: u32,
    queued: bool,
    touched: bool,
}

#[derive(Default)]
struct Timers {
    itimer: [Option<(u64, u64)>; 3],
    posix: Vec<Posix>,
}

#[derive(Clone, Copy)]
struct Posix {
    id: i32,
    clock: u64,
    sig: u32,
    tid: Option<u32>,
    value: u64,
    at: Option<u64>,
    every: u64,
    overrun: i32,
}

#[derive(Clone, Copy, Default)]
struct Info {
    code: i32,
    pid: u32,
    uid: u32,
    status: i32,
    addr: u64,
    value: u64,
}

fn signalfd_info(sig: u32, info: &Info) -> [u8; SIGINFO] {
    let mut b = [0u8; SIGINFO];
    let (who, by) = if info.code == SI_TIMER { (24, 32) } else { (12, 16) };
    b[0..4].copy_from_slice(&sig.to_le_bytes());
    b[8..12].copy_from_slice(&info.code.to_le_bytes());
    b[who..who + 4].copy_from_slice(&info.pid.to_le_bytes());
    b[by..by + 4].copy_from_slice(&info.uid.to_le_bytes());
    b[40..44].copy_from_slice(&info.status.to_le_bytes());
    b[44..48].copy_from_slice(&(info.value as i32).to_le_bytes());
    b[48..56].copy_from_slice(&info.value.to_le_bytes());
    b[72..80].copy_from_slice(&info.addr.to_le_bytes());
    b
}

fn siginfo(sig: u32, info: &Info) -> [u8; SIGINFO] {
    let mut b = [0u8; SIGINFO];
    b[0..4].copy_from_slice(&(sig as i32).to_le_bytes());
    b[8..12].copy_from_slice(&info.code.to_le_bytes());
    if info.addr != 0 {
        b[16..24].copy_from_slice(&info.addr.to_le_bytes());
    } else if info.code == SI_TIMER || info.code == SI_MESGQ || info.code == SI_QUEUE {
        b[16..20].copy_from_slice(&info.pid.to_le_bytes());
        b[20..24].copy_from_slice(&info.uid.to_le_bytes());
        b[24..32].copy_from_slice(&info.value.to_le_bytes());
    } else {
        b[16..20].copy_from_slice(&info.pid.to_le_bytes());
        b[20..24].copy_from_slice(&info.uid.to_le_bytes());
        b[24..28].copy_from_slice(&info.status.to_le_bytes());
    }
    b
}

pub(super) fn sent_info(sig: u32, code: i32, pid: u32, uid: u32) -> [u8; SIGINFO] {
    siginfo(sig, &Info { code, pid, uid, ..Info::default() })
}

fn cld(status: i32) -> (i32, i32) {
    if status & 0x7f == 0 {
        (CLD_EXITED, (status >> 8) & 0xff)
    } else if status & 0x80 != 0 {
        (CLD_DUMPED, status & 0x7f)
    } else {
        (CLD_KILLED, status & 0x7f)
    }
}

pub(super) fn child_info(pid: u32, uid: u32, status: i32) -> [u8; SIGINFO] {
    let (code, value) = match status {
        CONTINUED => (CLD_CONTINUED, SIGCONT as i32),
        s if s & 0xff == 0x7f => (CLD_STOPPED, (s >> 8) & 0xff),
        s => cld(s),
    };
    siginfo(SIGCHLD, &Info { code, pid, uid, status: value, ..Info::default() })
}

impl Member {
    /// What came with a signal the caller has just taken off `pending`. POSIX
    /// queues the realtime signals in order, so one that has more behind it is
    /// pending again.
    fn take_info(&mut self, sig: u32) -> Info {
        let Some(at) = self.info.iter().position(|(s, _)| *s == sig) else { return Info { code: SI_USER, ..Info::default() } };
        let info = self.info.remove(at).1;
        if sig >= SIGRTMIN && self.info[at..].iter().any(|(s, _)| *s == sig) {
            self.pending |= bit(sig);
        }
        info
    }

    fn alive(&self) -> bool {
        self.status.is_none()
    }

    fn running(&self) -> bool {
        self.alive() && self.park != Park::Gone
    }

    fn arm(&mut self, sleep: bool, resume: bool) -> bool {
        let Some(table) = &self.table else { return false };
        if self.debug.trace.is_some() {
            return false;
        }
        if resume {
            self.reposted = true;
            self.fast.resume_at(self.retry.take().unwrap_or(NEVER));
        }
        let t = table.borrow();
        let f = &mut *self.fast;
        f.pid = self.pid;
        f.tgid = self.tgid;
        f.ids = [t.ruid, t.uid(), t.rgid, t.gid()];
        f.sleep = sleep;
        f.files = self.retry.is_none().then(|| t.mirror());
        f.paths = if self.retry.is_none() && !self.task.as_ref().is_some_and(|k| k.compat()) { t.paths() } else { None };
        (f.strict, f.filters) = self.state.seccomp.fast();
        true
    }

    fn unpost(&mut self) {
        if core::mem::take(&mut self.reposted)
            && let Some(until) = self.fast.take_resume()
        {
            self.retry = (until != NEVER).then_some(until);
        }
    }

    fn settle_repost(&mut self) {
        if !core::mem::take(&mut self.reposted) {
            return;
        }
        match self.fast.take_resume() {
            Some(until) => self.retry = (until != NEVER).then_some(until),
            None => self.rewound = None,
        }
    }

    fn leader(&self) -> bool {
        self.pid == self.tgid
    }

    fn table(&self) -> RefMut<'_, files::Table> {
        self.table.as_ref().unwrap().borrow_mut()
    }

    /// Whether a signal may end the call this thread waits in. One that has gone to another group
    /// can be taken back until that group has begun with it; after that it is done, and doing it
    /// again would step a debugger's program twice.
    fn yields(&mut self) -> bool {
        if self.debug.call != 0 {
            if self.pending & bit(SIGKILL) != 0 {
                trace::drop_call(self.debug.call);
            } else if !trace::withdraw(self.debug.call) {
                return false;
            }
            self.debug.call = 0;
        }
        true
    }

    fn blocked(&self) -> u64 {
        u64::from_le_bytes(self.state.sigmask) & !(bit(SIGKILL) | bit(SIGSTOP))
    }

    fn deliverable(&self) -> bool {
        self.pending & !self.blocked() != 0
    }

    fn restarting(&mut self) -> bool {
        match self.park {
            Park::Retry(..) => true,
            Park::Run => self.rewound.is_some_and(|at| self.task.as_mut().is_some_and(|t| t.regs().pc == at)),
            _ => false,
        }
    }

    fn action(&self, sig: u32) -> [u8; 32] {
        self.state.sigactions.iter().find(|(s, _)| *s == sig as u64).map_or([0; 32], |(_, a)| *a)
    }
}

enum Done {
    Value(i64),
    Block,
    Keep,
}

pub(super) fn bit(sig: u32) -> u64 {
    1u64 << (sig - 1)
}

fn word(a: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(a[at..at + 8].try_into().unwrap())
}

pub(super) fn ignored_by_default(sig: u32) -> bool {
    matches!(sig, SIGCHLD | SIGCONT | SIGURG | SIGWINCH | SIGSTOP | SIGTSTP | SIGTTIN | SIGTTOU)
}

pub(super) fn push_frame(task: &mut Task, state: &mut host::State, sig: u32, info: &[u8; SIGINFO], saved: [u8; 8]) -> Option<bool> {
    #[cfg(feature = "wyse")]
    {
        // The frame above is arm64-shaped; an x86_64 handler cannot
        // return from it, so the wyse board builds the x86_64 frame the
        // arch module knows (precode at RSP, ucontext 8 bytes on) and
        // hands it here with the arm64 bookkeeping intact.
        let act = state.sigactions.iter().find(|(s, _)| *s == sig as u64).map_or([0u8; 32], |(_, a)| *a);
        let flags = word(&act, 8);
        let (top, stack) = state.alt.frame_top(flags, task.regs().sp);
        let res = crate::signal::wyse::push_frame(task, top, &stack, sig, info, &act, saved);
        if let Some(reset) = res {
            let mut mask = u64::from_le_bytes(state.sigmask) | word(&act, 24);
            if flags & SA_NODEFER == 0 {
                mask |= bit(sig);
            }
            state.sigmask = mask.to_le_bytes();
            if reset
                && let Some((_, a)) = state.sigactions.iter_mut().find(|(s, _)| *s == sig as u64)
            {
                a[..8].copy_from_slice(&SIG_DFL.to_le_bytes());
                a[8..16].copy_from_slice(&(flags & !SA_SIGINFO).to_le_bytes());
            }
        }
        return res;
    }
    #[cfg(not(feature = "wyse"))]
    {
    let act = state.sigactions.iter().find(|(s, _)| *s == sig as u64).map_or([0; 32], |(_, a)| *a);
    let (handler, flags) = (word(&act, 0), word(&act, 8));
    // `Regs` is `Copy` on x86_64 but only `Clone` on aarch64, so this
    // stays a clone on both boards.
    #[allow(clippy::clone_on_copy)]
    let regs = task.regs().clone();
    let (top, stack) = state.alt.frame_top(flags, regs.sp);
    let frame = (top.wrapping_sub(FRAME)) & !15;
    let mut b = alloc::vec![0u8; FRAME as usize];
    b[..SIGINFO].copy_from_slice(info);
    let u = UCONTEXT as usize;
    b[u + 16..u + 40].copy_from_slice(&stack);
    b[u + 40..u + 48].copy_from_slice(&saved);
    let mc = MCONTEXT as usize;
    b[mc..mc + 8].copy_from_slice(&regs.far.to_le_bytes());
    for (k, x) in regs.x.iter().enumerate() {
        b[mc + 8 + k * 8..mc + 16 + k * 8].copy_from_slice(&x.to_le_bytes());
    }
    b[mc + 256..mc + 264].copy_from_slice(&regs.sp.to_le_bytes());
    b[mc + 264..mc + 272].copy_from_slice(&regs.pc.to_le_bytes());
    b[mc + 272..mc + 280].copy_from_slice(&regs.spsr.to_le_bytes());
    let fp = mc + 288;
    b[fp..fp + 4].copy_from_slice(&FPSIMD_MAGIC.to_le_bytes());
    b[fp + 4..fp + 8].copy_from_slice(&FPSIMD_SIZE.to_le_bytes());
    b[fp + 8..fp + 12].copy_from_slice(&(regs.fpsr as u32).to_le_bytes());
    b[fp + 12..fp + 16].copy_from_slice(&(regs.fpcr as u32).to_le_bytes());
    for (k, q) in regs.q.iter().enumerate() {
        b[fp + 16 + k * 16..fp + 32 + k * 16].copy_from_slice(&q.to_le_bytes());
    }
    if frame < PAGE || !task.write(frame, &b) {
        return None;
    }
    let trampoline = task.trampoline();
    let r = task.regs();
    r.x[0] = sig as u64;
    r.x[1] = frame;
    r.x[2] = frame + UCONTEXT;
    r.sp = frame;
    r.pc = handler;
    r.x[30] = if flags & SA_RESTORER != 0 { word(&act, 16) } else { trampoline };
    let mut mask = u64::from_le_bytes(state.sigmask) | word(&act, 24);
    if flags & SA_NODEFER == 0 {
        mask |= bit(sig);
    }
    state.sigmask = mask.to_le_bytes();
    if flags & SA_RESETHAND != 0
        && let Some((_, a)) = state.sigactions.iter_mut().find(|(s, _)| *s == sig as u64)
    {
        a[..8].copy_from_slice(&SIG_DFL.to_le_bytes());
        a[8..16].copy_from_slice(&(flags & !SA_SIGINFO).to_le_bytes());
        return Some(true);
    }
    Some(false)
    }
}

pub(super) fn pop_frame(task: &mut Task, state: &mut host::State) -> bool {
    #[cfg(feature = "wyse")]
    {
        // The mirror of the push above: read the x86_64 frame the
        // restorer left RSP on, then keep the shared alt-stack and
        // mask bookkeeping exactly as the arm64 path does.
        return match crate::signal::wyse::pop_frame(task, &mut state.sigmask) {
            Some((stack, sp)) => {
                state.alt.restore(&stack, sp);
                true
            }
            None => false,
        };
    }
    #[cfg(not(feature = "wyse"))]
    {
    let frame = task.regs().sp;
    let Some(b) = task.read(frame, FRAME) else { return false };
    let mc = MCONTEXT as usize;
    let u = UCONTEXT as usize;
    let r = task.regs();
    for (k, x) in r.x.iter_mut().enumerate() {
        *x = word(&b, mc + 8 + k * 8);
    }
    r.sp = word(&b, mc + 256);
    r.pc = word(&b, mc + 264);
    r.spsr = word(&b, mc + 272);
    let fp = mc + 288;
    if u32::from_le_bytes(b[fp..fp + 4].try_into().unwrap()) == FPSIMD_MAGIC {
        r.fpsr = u32::from_le_bytes(b[fp + 8..fp + 12].try_into().unwrap()) as u64;
        r.fpcr = u32::from_le_bytes(b[fp + 12..fp + 16].try_into().unwrap()) as u64;
        for (k, q) in r.q.iter_mut().enumerate() {
            *q = u128::from_le_bytes(b[fp + 16 + k * 16..fp + 32 + k * 16].try_into().unwrap());
        }
    }
    let mask = word(&b, u + 40) & !(bit(SIGKILL) | bit(SIGSTOP));
    state.sigmask = mask.to_le_bytes();
    state.alt.restore(&b[u + 16..u + 40], frame);
    true
    }
}

fn stops(sig: u32) -> bool {
    matches!(sig, SIGSTOP | SIGTSTP | SIGTTIN | SIGTTOU)
}

const STOPS: u64 = 1 << (SIGSTOP - 1) | 1 << (SIGTSTP - 1) | 1 << (SIGTTIN - 1) | 1 << (SIGTTOU - 1);

fn exit_code(status: i32) -> i32 {
    if status & 0x7f == 0 { (status >> 8) & 0xff } else { 128 + (status & 0x7f) }
}

fn new_group(ctx: &mut Ctx, task: Task, name: &str, permissions: u32, pid: u32) -> Group {
    let root = Member {
        pid,
        tgid: pid,
        ppid: ctx.pid,
        pgid: pid,
        sid: ctx.pid,
        name: String::from(name),
        task: Some(Box::new(task)),
        table: Some(Rc::new(RefCell::new(files::Table::new(ctx, permissions)))),
        retry: None,
        rewound: None,
        handed: false,
        wanted: 0,
        reposted: false,
        stirs: None,
        state: State::default(),
        status: None,
        park: Park::Run,
        pending: 0,
        suspend: None,
        info: Vec::new(),
        on_core: None,
        landed: false,
        away: false,
        usage: Usage::new(),
        shell: None,
        timers: Timers::default(),
        debug: Debug::new(ctx.pid),
        stopped: false,
        report: None,
        fast: Fast::new(),
        pi_wait: false,
        kicked: false,
        stamp: 0,
        queued: false,
        touched: false,
    };
    process::set_group(pid, pid, ctx.pid);
    Group { members: alloc::vec![root], root: pid, fg: pid, next: 0, changed: false, unknown: Vec::new(), poll_at: 0, background: false, stages: alloc::vec![pid], capture: None, seen_posts: 0, seen_calls: 0, timer_due: 0, q: queue::Queue::default() }
}

pub(super) struct Stage {
    pub(super) loaded: host::Loaded,
    pub(super) pid: u32,
    pub(super) stdio: files::Stdio,
    pub(super) last: bool,
}

pub(super) fn run_stages(ctx: &mut Ctx, stages: Vec<Stage>, capture: Option<Rc<RefCell<files::Desc>>>) -> (i32, Vec<u8>) {
    let pgid = stages[0].pid;
    let pids: Vec<u32> = stages.iter().map(|s| s.pid).collect();
    let mut members = Vec::new();
    for s in stages {
        let mut table = files::Table::new(ctx, s.loaded.permissions);
        table.exe = s.loaded.exe;
        for fd in 0..files::FD_MAX.min(16) {
            table.put(fd, s.stdio.get(fd as usize).cloned().flatten());
        }
        process::set_group(s.pid, pgid, ctx.pid);
        members.push(Member {
            pid: s.pid,
            tgid: s.pid,
            ppid: ctx.pid,
            pgid,
            sid: ctx.pid,
            name: s.loaded.name,
            task: Some(Box::new(s.loaded.task)),
            table: Some(Rc::new(RefCell::new(table))),
            retry: None,
            rewound: None,
            handed: false,
            wanted: 0,
            reposted: false,
            stirs: None,
            state: State::default(),
            status: None,
            park: Park::Run,
            pending: 0,
            suspend: None,
            info: Vec::new(),
            on_core: None,
            landed: false,
            away: false,
            usage: Usage::new(),
            shell: None,
            timers: Timers::default(),
            debug: Debug::new(ctx.pid),
            stopped: false,
            report: None,
            fast: Fast::new(),
            pi_wait: false,
            kicked: false,
            stamp: 0,
            queued: false,
            touched: false,
        });
    }
    let mut g = Group {
        members,
        root: pgid,
        fg: pgid,
        next: 0,
        changed: true,
        unknown: Vec::new(),
        poll_at: 0,
        background: false,
        stages: pids,
        capture: capture.map(|c| (c, Vec::new())),
        seen_posts: 0,
        seen_calls: 0,
        timer_due: 0,
        q: queue::Queue::default(),
    };
    let mut out = Out::Console;
    let status = g.drive(ctx, &mut out);
    g.drain();
    let data = g.capture.take().map(|(_, d)| d).unwrap_or_default();
    // What the command leaves running goes on without it, a daemon or not (yet) one.
    for bg in g.part(|_| true) {
        super::service::daemon(ctx, bg);
    }
    g.finish();
    process::end(pgid);
    if status == 128 + SIGINT as i32 {
        ctx.interrupted = true;
    }
    (status, data)
}

pub struct Background {
    group: Group,
}

impl Background {
    pub(super) fn new(ctx: &mut Ctx, task: Task, name: &str, permissions: u32, pid: u32) -> Self {
        let mut group = new_group(ctx, task, name, permissions, pid);
        group.background = true;
        group.changed = true;
        Self { group }
    }

    pub(super) fn shell(ctx: &mut Ctx, account: accounts::Account, pty: dev::PtyEnd, pid: u32, dir: Option<String>) -> Option<Self> {
        let slot = console::claim_desktop_terminal()?;
        pty.set_kernel(true);
        let mut table = files::Table::new(ctx, TERMINAL);
        table.attach_pty(pty);
        let outer = console::to_terminal(slot);
        let mut session = Session::terminal(ctx.info, account, pid);
        if let Some(d) = dir {
            session.start_in(&d);
        }
        console::restore_sink(outer);
        let table = Rc::new(RefCell::new(table));
        let member = Member {
            pid,
            tgid: pid,
            ppid: 1,
            pgid: pid,
            sid: pid,
            name: String::from("sh"),
            task: None,
            table: Some(table.clone()),
            retry: None,
            rewound: None,
            handed: false,
            wanted: 0,
            reposted: false,
            stirs: None,
            state: State::default(),
            status: None,
            park: Park::Shell(u64::MAX),
            pending: 0,
            suspend: None,
            info: Vec::new(),
            on_core: None,
            landed: false,
            away: false,
            usage: Usage::new(),
            shell: Some(Box::new(Shell::new(session, slot, table, pid, None, false, None))),
            timers: Timers::default(),
            debug: Debug::new(pid),
            stopped: false,
            report: None,
            fast: Fast::new(),
            pi_wait: false,
            kicked: false,
            stamp: 0,
            queued: false,
            touched: false,
        };
        process::set_group(pid, pid, pid);
        process::set_args(pid, &["sh"]);
        let group = Group {
            members: alloc::vec![member],
            root: pid,
            fg: pid,
            next: 0,
            changed: true,
            unknown: Vec::new(),
            poll_at: 0,
            background: true,
            stages: alloc::vec![pid],
            capture: None,
            seen_posts: 0,
            seen_calls: 0,
            timer_due: 0,
            q: queue::Queue::default(),
        };
        Some(Self { group })
    }

    pub(super) fn login(ctx: &mut Ctx, account: accounts::Account, pty: dev::PtyEnd, pid: u32, dir: Option<String>) -> Result<Self, dev::PtyEnd> {
        let shell = accounts::shell(account.uid);
        let base = String::from(shell.rsplit('/').next().unwrap_or(&shell));
        let path = match base.as_str() {
            "sh" | "zsh" if host::zsh() => String::from(host::ZSH),
            "sh" | "zsh" => return Err(pty),
            _ => shell.clone(),
        };
        let Ok(file) = commands::read_program(ctx, &path) else { return Err(pty) };
        let Ok(parsed) = app::open(&file, app::PERM_PROGRAM) else { return Err(pty) };
        if parsed.permissions & app::PERM_WINDOW != 0 {
            return Err(pty);
        }
        let exists = |p: &str| vfs::with(|fs| fs.resolve(vfs::ROOT, p).is_ok()).unwrap_or(false);
        let cwd = dir.filter(|d| exists(d)).unwrap_or_else(|| String::from(if exists(account.home) { account.home } else { "/" }));
        let tz = crate::tz::env_value();
        let pairs = [
            ("HOME", account.home),
            ("USER", account.name),
            ("LOGNAME", account.name),
            ("SHELL", shell.as_str()),
            ("PATH", "/usr/bin:/bin:/Packages:/Applications"),
            ("TERM", "xterm-256color"),
            ("LANG", "C.UTF-8"),
            ("TZ", tz.as_str()),
            ("PWD", cwd.as_str()),
        ];
        let mut env: Vec<String> = pairs.iter().map(|(k, v)| alloc::format!("{k}={v}")).collect();
        env.extend(host::session_environment(&account, |_| false));
        let argv = [alloc::format!("-{base}")];
        let mut random = [0u8; 16];
        calls::getrandom(&mut random);
        let start = Start { argv: &argv, env: &env, path: &path, uid: account.uid, gid: account.gid, secure: false };
        let Ok(task) = Task::load(&parsed, &file, &start, random, host::memory_limit(ctx)) else { return Err(pty) };
        pty.set_control(Some(pid), Some(pid));
        pty.set_mirror();
        let mut table = files::Table::new(ctx, TERMINAL);
        table.attach_pty(pty);
        table.cwd = cwd;
        table.exe = path.clone();
        let member = Member {
            pid,
            tgid: pid,
            ppid: 1,
            pgid: pid,
            sid: pid,
            name: base.clone(),
            task: Some(Box::new(task)),
            table: Some(Rc::new(RefCell::new(table))),
            retry: None,
            rewound: None,
            handed: false,
            wanted: 0,
            reposted: false,
            stirs: None,
            state: State::default(),
            status: None,
            park: Park::Run,
            pending: 0,
            suspend: None,
            info: Vec::new(),
            on_core: None,
            landed: false,
            away: false,
            usage: Usage::new(),
            shell: None,
            timers: Timers::default(),
            stopped: false,
            report: None,
            fast: Fast::new(),
            pi_wait: false,
            kicked: false,
            stamp: 0,
            queued: false,
            touched: false,
            debug: Debug::new(pid),
        };
        process::set_group(pid, pid, pid);
        process::rename(pid, &base);
        let dash = alloc::format!("-{base}");
        process::set_args(pid, &[&dash]);
        let group = Group {
            members: alloc::vec![member],
            root: pid,
            fg: pid,
            next: 0,
            changed: true,
            unknown: Vec::new(),
            poll_at: 0,
            background: true,
            stages: alloc::vec![pid],
            capture: None,
            seen_posts: 0,
            seen_calls: 0,
            timer_due: 0,
            q: queue::Queue::default(),
        };
        Ok(Self { group })
    }

    pub(super) fn step(&mut self, ctx: &mut Ctx, until: u64) -> Option<i32> {
        let mut out = Out::Console;
        loop {
            if let Some(status) = self.group.members[0].status {
                return Some(exit_code(status));
            }
            if !self.group.step(ctx, &mut out, true) || timer::now() >= until || (smp::finished_outside(0) && smp::finished_outside(self.group.cores_in_use())) {
                return None;
            }
        }
    }

    pub(super) fn wake(&self) -> u64 {
        let g = &self.group;
        // A signal or a tracer's call from another group: no member of this one is stirred by it.
        if g.seen_calls != calls_waiting() || g.seen_posts != process::posts() {
            return 0;
        }
        if let Some(due) = g.q.quiet(g.members.len()) {
            return due.min(g.poll_at);
        }
        let mut at = g.poll_at;
        for m in g.members.iter().filter(|m| m.alive() && !m.stopped) {
            let t = match m.park {
                _ if m.on_core.is_some() => g.poll_at,
                Park::Run => 0,
                Park::Futex(_) if m.fast.sleeper().woken() => 0,
                Park::Page(_, seen) if crate::block::completions() != seen => 0,
                Park::Retry(_, t) | Park::Sleep(t) | Park::Page(t, _) | Park::Futex(t) => t,
                Park::Shell(_) => m.shell.as_ref().map_or(NEVER, |s| s.wake()),
                _ => continue,
            };
            at = at.min(t);
        }
        at
    }

    pub(super) fn pid(&self) -> u32 {
        self.group.root
    }

    /// What goes on when the process this group began with has ended: the processes of other
    /// sessions, and those of its own that ignore the hang-up.
    pub(super) fn outlive(&mut self) -> Vec<Background> {
        let sid = self.group.members[0].sid;
        self.group.part(|m| m.sid != sid || word(&m.action(SIGHUP), 0) == SIG_IGN)
    }

    pub(super) fn name(&self) -> &str {
        host::comm(&self.group.members[0].name)
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        self.group.finish();
    }
}

struct Group {
    members: Vec<Member>,
    root: u32,
    fg: u32,
    next: usize,
    changed: bool,
    unknown: Vec<u64>,
    poll_at: u64,
    background: bool,
    stages: Vec<u32>,
    capture: Option<(Rc<RefCell<files::Desc>>, Vec<u8>)>,
    seen_posts: u64,
    seen_calls: u64,
    timer_due: u64,
    q: queue::Queue,
}

impl Group {
    fn find(&self, pid: u32) -> Option<usize> {
        self.members.iter().position(|m| m.pid == pid)
    }

    fn live(&self) -> usize {
        self.members.iter().filter(|m| m.alive()).count()
    }

    fn drive(&mut self, ctx: &mut Ctx, out: &mut Out) -> i32 {
        loop {
            let done = self.stages.iter().all(|&p| self.find(p).is_none_or(|k| !self.members[k].alive()));
            if done {
                let last = self.stages.last().copied().unwrap_or(self.root);
                return self.find(last).and_then(|k| self.members[k].status).map_or(0, exit_code);
            }
            self.step(ctx, out, false);
        }
    }

    fn drain(&mut self) {
        let Some((reader, data)) = &mut self.capture else { return };
        if !matches!(*reader.borrow(), files::Desc::Pipe(_)) {
            return;
        }
        loop {
            let room = commands::OUT_MAX.saturating_sub(data.len());
            if room == 0 {
                println!("sh: output over {} MiB was cut short", commands::OUT_MAX >> 20);
                *reader = files::shared(files::Desc::Terminal);
                return;
            }
            match files::take_input(reader, room.min(files::PIPE_SIZE)) {
                files::Got::Data(d) => data.extend_from_slice(&d),
                _ => return,
            }
        }
    }

    fn step(&mut self, ctx: &mut Ctx, out: &mut Out, nested: bool) -> bool {
        smp::count_pass(2);
        let upkeep = smp::section(smp::LAP_UPKEEP);
        self.drain();
        self.take_posts();
        self.serve_tracers();
        self.fire_timers();
        if timer::now() >= self.poll_at {
            self.report_usage();
            ctx.poll();
            self.tty_signals();
            // vfs::poll is global state and core 0's own `polls` runs it on
            // every pass, so it is not repeated here per group. A group with
            // a local member (a nested shell, a job core 0 drives) keeps the
            // slice cadence for its tty and job control; a group of daemons
            // parked on runner cores gets its events through the edge stirs.
            let local = self.members.iter().any(|m| m.alive() && matches!(m.park, Park::Shell(_) | Park::Busy));
            self.poll_at = timer::deadline_us(if local { SLICE_US } else { QUIET_PASS_US });
        } else if !nested && services_wake() <= timer::now() {
            ctx.poll();
        }
        if ctx.interrupted {
            ctx.interrupted = false;
            self.signal_pgid(self.fg, SIGINT);
        }
        drop(upkeep);
        if self.collect(ctx, out) {
            self.poll_at = 0;
        }
        if self.changed {
            self.changed = false;
            let group = self.live() > 1 || self.background;
            for m in self.members.iter() {
                if let Some(t) = &m.table {
                    t.borrow_mut().group = group;
                }
            }
        }
        let picking = smp::section(smp::LAP_PICK);
        let picked = self.pick(nested);
        drop(picking);
        let _dispatch = picked.map(|_| smp::section(smp::LAP_DISPATCH));
        let Some(i) = picked else {
            if nested {
                return false;
            }
            if self.q.exact() && self.q.fits(self.members.len()) {
                let due = self.q.due().min(self.poll_at).min(self.timer_due);
                if self.q.posted > 0 {
                    smp::rest(due.min(services_wake()));
                    return false;
                }
                let seen = (files::events(), smp::finished(), crate::block::completions());
                while !ctx.interrupted && timer::now() < due {
                    ctx.poll();
                    if (files::events(), smp::finished(), crate::block::completions()) != seen {
                        break;
                    }
                    smp::rest(due.min(timer::deadline_us(IDLE_US)).min(services_wake()));
                }
                return false;
            }
            let wanted = self.members.iter().filter(|m| m.wanted != 0).fold(self.poll_at, |w, m| w.min(m.wanted));
            if self.members.iter().any(|m| m.on_core.is_some()) {
                smp::rest(wanted.min(services_wake()));
            } else {
                let wake = self.members.iter().filter(|m| m.alive() && !m.stopped).filter_map(|m| match m.park {
                    Park::Page(_, seen) if crate::block::completions() != seen => Some(0),
                    Park::Retry(_, t) | Park::Sleep(t) | Park::Page(t, _) | Park::Futex(t) => Some(t),
                    Park::Shell(_) => m.shell.as_ref().map(|s| s.wake()),
                    _ => None,
                });
                let wake = wake.fold(wanted, u64::min);
                let seen = (files::events(), smp::finished(), crate::block::completions());
                while !ctx.interrupted && timer::now() < wake {
                    ctx.poll();
                    if (files::events(), smp::finished(), crate::block::completions()) != seen {
                        break;
                    }
                    smp::rest(wake.min(timer::deadline_us(IDLE_US)).min(services_wake()));
                }
            }
            return false;
        };
        if matches!(self.members[i].park, Park::Shell(_)) {
            self.run_shell(ctx, i);
            return true;
        }
        let rewound = self.members[i].rewound.filter(|_| matches!(self.members[i].park, Park::Retry(..)) && self.members[i].debug.trace.is_none());
        let handed = core::mem::take(&mut self.members[i].handed);
        let why = match self.members[i].park {
            Park::Retry(_, until) if timer::now() >= until => 1,
            _ if self.members[i].pending != 0 => 3,
            _ => 2,
        } + if handed { 3 } else { 0 };
        if !self.prepare(ctx, out, i) {
            return true;
        }
        let poll_at = self.poll_at;
        let mask = super::cores::effective(self.members[i].task.as_ref().unwrap().affinity(), smp::usable());
        let post = self.members[i].away || mask & 1 == 0 || self.spread(i) || smp::free(mask) || smp::resting(mask);
        let posting = post && mask & smp::runner_mask() != 0;
        let sleep = self.live() > 1 || self.background;
        let mut resume = false;
        if let Some(pc) = rewound
            && let Some(task) = self.members[i].task.as_mut()
            && task.regs().pc == pc
        {
            if !(handed && posting && sleep && super::fast::rewaits(task.regs().x[8]) && smp::free(mask) && !smp::reclaiming()) {
                task.regs().pc = pc + SYS_INSN;
                host::ORIGIN.store(why, Relaxed);
                let nr = task.regs().x[8];
                let pid = self.members[i].pid;
                self.after(ctx, out, i, Trap::Svc);
                host::ORIGIN.store(0, Relaxed);
                if self.find(pid).is_some_and(|j| matches!(self.members[j].park, Park::Retry(..))) {
                    host::wasted(nr, why);
                }
                return true;
            }
            resume = true;
        }
        let mine = self.cores_in_use();
        let m = &mut self.members[i];
        if posting {
            let fast = m.arm(sleep, resume);
            let task = m.task.as_mut().unwrap();
            m.on_core = smp::post_fast(task, timer::deadline_us(AWAY_US), fast.then_some(&*m.fast));
            if m.on_core.is_some() {
                m.wanted = 0;
                // A fresh placement on a core: a boost may ask for this core
                // back once while the thread runs here.
                m.kicked = false;
                self.q.posted += 1;
                return true;
            }
            m.unpost();
            if !resume {
                let now = timer::now();
                let until = now + timer::us_to_ticks(WANT_US);
                if m.away && smp::short() {
                    m.wanted = until;
                    return true;
                }
                if m.wanted == 0 && smp::reclaim(mask, until) {
                    m.wanted = until;
                }
                if now < m.wanted {
                    return true;
                }
                if m.wanted != 0 && mask & 1 != 0 {
                    WAITED_OUT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                }
                m.wanted = 0;
            }
        }
        if mask & 1 == 0 {
            return true;
        }
        let before = timer::now();
        let local = smp::section(smp::LAP_LOCAL);
        let answers = m.arm(false, false);
        let (mut trap, mut cut) = smp::run_local(m.task.as_mut().unwrap(), poll_at, mine);
        while answers && matches!(trap, Trap::Svc) && timer::now() < poll_at && super::fast::local(m.task.as_mut().unwrap(), &m.fast) {
            LOCAL_ANSWERS.fetch_add(1, Relaxed);
            (trap, cut) = smp::run_local(m.task.as_mut().unwrap(), poll_at, mine);
        }
        drop(local);
        let ran = timer::now() - before;
        super::speed::local(m.pid, m.tgid, false, ran);
        m.usage.local += ran;
        if ran >= timer::us_to_ticks(MOVE_US) {
            m.away = true;
        }
        if matches!(trap, Trap::Irq) && !cut {
            self.poll_at = 0;
        }
        host::RAN_LOCAL.store(true, core::sync::atomic::Ordering::Relaxed);
        self.after(ctx, out, i, trap);
        host::RAN_LOCAL.store(false, core::sync::atomic::Ordering::Relaxed);
        true
    }

    fn spread(&self, i: usize) -> bool {
        let tgid = self.members[i].tgid;
        self.members.iter().enumerate().any(|(k, o)| k != i && o.tgid == tgid && o.task.is_some() && !o.stopped && (o.on_core.is_some() || o.park == Park::Run))
    }

    fn cores_in_use(&self) -> u64 {
        self.members.iter().filter_map(|m| m.on_core).fold(0, |mask, c| mask | 1 << c)
    }

    fn placeable(m: &Member) -> bool {
        m.task.as_ref().is_none_or(|t| {
            let mask = super::cores::effective(t.affinity(), smp::usable());
            mask & 1 != 0 || smp::free(mask)
        })
    }

    fn affinity(&mut self, i: usize, call: Call, pid: u32, len: u64, at: u64) -> i64 {
        let usable = smp::usable();
        let Some(k) = self.members.iter().position(|m| m.pid == pid && m.alive() && m.task.is_some()) else {
            return if process::exists(pid) { syscall::EPERM } else { syscall::ESRCH };
        };
        if matches!(call, Call::SchedSetaffinity) {
            match super::cores::read(self.members[i].task.as_ref().unwrap(), len, at, usable) {
                Ok(mask) => {
                    self.members[k].task.as_mut().unwrap().set_affinity(mask);
                    touch(&mut self.members[k]);
                    0
                }
                Err(e) => e,
            }
        } else {
            let mask = self.members[k].task.as_ref().unwrap().affinity();
            super::cores::write(self.members[i].task.as_mut().unwrap(), mask, len, at, usable)
        }
    }

    fn report_usage(&mut self) {
        let now = timer::now();
        let mut sums: Vec<(u32, u64, u64, u64, u64, Option<usize>)> = Vec::new();
        for m in self.members.iter_mut().filter(|m| m.alive()) {
            let Some(t) = &m.task else {
                // One of the kernel's own commands: its time is core 0's, and counted there.
                if m.shell.is_some() {
                    let (away, local, span) = m.usage.take(now);
                    process::account(m.pid, away + local, 0, span, 0, None);
                }
                continue;
            };
            let (away, local, span) = m.usage.take(now);
            let on = m.on_core.filter(|&c| !smp::waits(c));
            match sums.iter_mut().find(|s| s.0 == m.tgid) {
                Some(s) => {
                    s.1 += away;
                    s.2 += local;
                    s.3 = s.3.max(span);
                    s.5 = s.5.or(on);
                }
                None => sums.push((m.tgid, away, local, span, t.memory(), on)),
            }
        }
        for (tgid, away, local, span, mem, core) in sums {
            process::account(tgid, away, local, span, mem, core);
        }
    }

    fn tty_signals(&mut self) {
        let raised = dev::take_signals(|pgid| self.members.iter().any(|m| m.alive() && m.pgid == pgid));
        for (pgid, sig) in raised {
            self.signal_pgid(pgid, sig);
        }
    }

    fn run_shell(&mut self, ctx: &mut Ctx, i: usize) {
        let pid = self.members[i].pid;
        if self.members[i].stopped {
            self.terminate(pid, SIGKILL as i32);
            return;
        }
        while self.members[i].pending != 0 {
            let m = &mut self.members[i];
            let sig = m.pending.trailing_zeros() + 1;
            m.pending &= !bit(sig);
            m.take_info(sig);
            if !ignored_by_default(sig) {
                self.terminate(pid, sig as i32);
                return;
            }
            if stops(sig) && self.stop(i, sig) {
                if let Some(sh) = self.members[i].shell.as_mut() {
                    sh.pause();
                }
                return;
            }
        }
        let m = &mut self.members[i];
        let Some(sh) = m.shell.as_mut() else { return };
        m.park = Park::Busy;
        let seen = files::events();
        SHELLS.lock().push(pid);
        let from = timer::now();
        let turn = sh.resume();
        let ran = timer::now().saturating_sub(from);
        SHELLS.lock().retain(|&p| p != pid);
        let exec = if turn.is_some() { take_exec(pid) } else { None };
        let Some(k) = self.find(pid).filter(|&k| self.members[k].alive()) else { return };
        self.q.mark(k);
        let m = &mut self.members[k];
        m.usage.local += ran;
        if m.shell.as_ref().is_some_and(|s| s.take_stop()) {
            raise(m, SIGTSTP);
        }
        match turn {
            None => m.park = Park::Shell(seen),
            Some(Turn::Exit(_)) if let Some(e) = exec
                && let Some(sh) = m.shell.take() =>
            {
                self.replace_shell(ctx, k, sh, e)
            }
            Some(Turn::Exit(status)) => {
                m.shell = None;
                self.terminate(pid, status);
            }
            Some(Turn::Action(action)) => {
                super::request_action(&action);
                m.shell = None;
                self.terminate(pid, 0);
            }
        }
    }

    fn replace_shell(&mut self, ctx: &Ctx, k: usize, sh: Box<Shell>, e: Exec) {
        let m = &mut self.members[k];
        {
            let mut t = m.table();
            for (fd, f) in e.fds {
                let d = match f {
                    Fd::Open(d) => Some(d),
                    Fd::Dup(from) => t.desc(from as u64),
                    Fd::Close => None,
                };
                t.put(fd as u64, d);
            }
            t.cwd = e.cwd.clone();
        }
        let loaded = match e.image {
            Image::App(loaded) => *loaded,
            Image::Shell { once, env, interactive } => {
                let (pid, tgid) = (m.pid, m.tgid);
                let Some(account) = accounts::by_uid(m.table().uid()) else {
                    drop(sh);
                    self.terminate(pid, 127 << 8);
                    return;
                };
                let (slot, job, cooked) = (*sh).reuse();
                let job = job && once.is_some();
                let outer = console::to_terminal(slot);
                let mut session = Session::remote(ctx.info, account, &env, interactive, tgid, false);
                session.start_in(&e.cwd);
                console::restore_sink(outer);
                let table = m.table.clone().unwrap();
                m.shell = Some(Box::new(Shell::new(session, slot, table, pid, once, job, cooked)));
                m.park = Park::Shell(u64::MAX);
                return;
            }
        };
        drop(sh);
        {
            let mut t = m.table();
            t.exec(loaded.permissions);
            t.exe = loaded.exe;
            if let Some(d) = t.desc(0)
                && let files::Desc::Pty(p) = &*d.borrow()
            {
                p.set_kernel(false);
            }
        }
        m.task = Some(Box::new(loaded.task));
        m.state.admin.exec();
        m.name = loaded.name;
        m.away = false;
        m.park = Park::Run;
        let name = m.name.clone();
        let comm = host::comm(&name);
        process::rename(m.pid, comm);
        process::set_args(m.pid, &[comm]);
        self.changed = true;
    }

    /// The kernel's own commands run on in the process that asked for them, under the name and
    /// with the arguments (`asked`) it asked with.
    fn become_shell(&mut self, ctx: &mut Ctx, i: usize, once: Option<String>, asked: (&str, &[String]), env: &[String], login: bool) -> Done {
        let terminal = self.members[i].table().desc(0).is_some_and(|d| matches!(&*d.borrow(), files::Desc::Terminal | files::Desc::Pty(_)));
        let (uid, interactive) = (self.members[i].table().uid(), once.is_none() && (terminal || super::script::asked_interactive(self.members[i].tgid)));
        let Some(account) = accounts::by_uid(uid) else { return Done::Value(syscall::EACCES) };
        let Some(slot) = console::claim_terminal() else { return Done::Value(EAGAIN) };
        let pairs: Vec<(String, String)> = env.iter().filter_map(|e| e.split_once('=')).map(|(k, v)| (String::from(k), String::from(v))).collect();
        let (pid, tgid) = (self.members[i].pid, self.members[i].tgid);
        self.drop_threads(tgid, pid);
        let i = self.become_leader(pid);
        let outer = console::to_terminal(slot);
        let mut session = Session::remote(ctx.info, account, &pairs, interactive, tgid, login);
        let cwd = self.members[i].table().cwd.clone();
        session.start_in(&cwd);
        console::restore_sink(outer);
        let m = &mut self.members[i];
        if let Some(t) = &m.task {
            m.usage.report(m.pid, t, None);
        }
        m.task = None;
        Self::trace_dropped(m);
        m.debug.trace = None;
        let own = m.table().fork();
        m.table = Some(Rc::new(RefCell::new(own)));
        let permissions = m.table().permissions;
        m.table().exec(permissions);
        let mut cooked = None;
        if let Some(d) = m.table().desc(0)
            && let files::Desc::Pty(p) = &*d.borrow()
            && !p.kernel()
        {
            p.set_kernel(true);
            cooked = Some(d.clone());
        }
        m.state.sigactions.retain(|(_, a)| word(a, 0) == SIG_IGN);
        let name = host::comm(asked.0.rsplit('/').next().unwrap_or(asked.0));
        m.name = String::from(name);
        m.away = false;
        let job = once.is_some();
        let table = m.table.clone().unwrap();
        m.shell = Some(Box::new(Shell::new(session, slot, table, pid, once, job, cooked)));
        m.park = Park::Shell(u64::MAX);
        process::rename(pid, name);
        let mut args: Vec<&str> = asked.1.iter().map(String::as_str).collect();
        if args.is_empty() {
            args.push(name);
        }
        process::set_args(pid, &args);
        self.changed = true;
        self.release_vfork(pid);
        Done::Keep
    }

    fn collect(&mut self, ctx: &mut Ctx, out: &mut Out) -> bool {
        if !smp::finished_outside(0) {
            return false;
        }
        let scan = smp::section(smp::LAP_COLLECT);
        let mut done = Vec::new();
        let mut halted = Vec::new();
        for (k, m) in self.members.iter_mut().enumerate() {
            let Some(core) = m.on_core else { continue };
            if let Some((trap, busy)) = smp::poll(core) {
                let (wait, lag) = smp::waited(core);
                super::speed::slice(m.pid, m.tgid, false, busy, wait, lag);
                m.on_core = None;
                self.q.off_core(k);
                m.settle_repost();
                m.usage.away += busy;
                if busy < timer::us_to_ticks(HOME_US) {
                    m.away = false;
                }
                match smp::parked(core) {
                    Some(smp::Parked::Futex(until)) => m.park = Park::Futex(until),
                    Some(smp::Parked::Sleep(until)) => m.park = Park::Sleep(until),
                    Some(smp::Parked::Poll(until, seen)) => {
                        let regs = m.task.as_mut().unwrap().regs();
                        regs.pc -= SYS_INSN;
                        m.rewound = Some(regs.pc);
                        m.handed = true;
                        let call = [regs.x[8], regs.x[0], regs.x[1], regs.x[2], regs.x[3]];
                        m.retry = (until != NEVER).then_some(until);
                        m.stirs = m.table.as_ref().zip(m.task.as_ref()).and_then(|(t, task)| super::edge::handed(&t.borrow(), task, call, seen));
                        let wait = if m.stirs.is_some() { KEYED_RETRY_US } else { RETRY_US };
                        if m.stirs.is_none() {
                            PICKS[11].fetch_add(1, Relaxed);
                        }
                        m.park = Park::Retry(seen, timer::deadline_us(wait).min(until));
                    }
                    None => {
                        m.landed = true;
                        done.push((m.pid, trap));
                    }
                }
                if m.debug.halting() {
                    halted.push(k);
                }
            }
        }
        drop(scan);
        // A thread that came back asleep, with a tracer that wants it stopped. The others stop
        // on their way through `after`.
        for k in halted {
            if !matches!(self.members[k].park, Park::Run) {
                self.trace_settle(k);
            }
        }
        let expired = done.iter().any(|(_, t)| matches!(t, Trap::Irq));
        for (pid, trap) in done {
            if let Some(i) = self.find(pid)
                && core::mem::take(&mut self.members[i].landed)
            {
                host::ORIGIN.store(7, Relaxed);
                self.after(ctx, out, i, trap);
                host::ORIGIN.store(0, Relaxed);
            }
        }
        expired
    }

    fn ready(&mut self, i: usize, now: u64, ev: u64, nested: bool) -> bool {
        let deep = nested && matches!(self.members[i].park, Park::Shell(_)) && self.members.iter().filter(|m| m.park == Park::Busy).count() >= SHELL_DEPTH;
        let m = &mut self.members[i];
        match m.park {
            Park::Run if m.wanted != 0 => now >= m.wanted || m.deliverable() || m.task.as_ref().is_none_or(|t| smp::free(super::cores::effective(t.affinity(), smp::usable()))),
            Park::Run => true,
            Park::Vfork(_) | Park::Gone => false,
            Park::Retry(seen, until)
                if seen != ev
                    && m.stirs.as_mut().is_some_and(|s| {
                        let t = timer::now();
                        let quiet = !s.stirred();
                        PICKS[4].fetch_add(1, Relaxed);
                        PICKS[5].fetch_add(timer::now() - t, Relaxed);
                        quiet
                    }) =>
            {
                m.park = Park::Retry(ev, until);
                now >= until || m.deliverable()
            }
            Park::Retry(seen, until) => {
                if seen != ev && m.stirs.is_none() {
                    files::why(5);
                }
                seen != ev || now >= until || m.deliverable()
            }
            Park::Sleep(until) => now >= until || m.deliverable(),
            Park::Page(until, seen) => now >= until || m.deliverable() || crate::block::completions() != seen,
            Park::Futex(until) => now >= until || m.deliverable() || m.fast.sleeper().woken(),
            Park::Shell(seen) => !deep && (seen != ev || m.pending != 0 || m.shell.as_ref().is_some_and(|s| s.ready(now))),
            _ => false,
        }
    }

    /// What an interrupted wait for events finds now, as a signal does not take the place of an
    /// answer that is already there.
    fn found(&mut self, ctx: &mut Ctx, out: &mut Out, i: usize) -> Option<i64> {
        let call = syscall::call(self.members[i].task.as_mut()?.regs().x[8])?;
        if !matches!(call, Call::Ppoll | Call::Pselect6 | Call::EpollPwait | Call::EpollPwait2) {
            return None;
        }
        let leader = self.find(self.members[i].tgid).map_or(0, |k| self.members[k].pending);
        super::event::set_pending(self.members[i].pending | leader);
        let m = &mut self.members[i];
        let shared = m.table.clone()?;
        let mut table = shared.borrow_mut();
        table.retry_until = Some(0);
        let result = host::run_call(ctx, m.task.as_mut()?, out, &mut m.state, &mut table, call);
        (table.retry_until, table.stirs) = (None, None);
        result.ok().filter(|&n| n > 0 && n != files::BLOCK)
    }

    fn prepare(&mut self, ctx: &mut Ctx, out: &mut Out, i: usize) -> bool {
        let reapable = self.members[i].restarting() && self.reapable(i);
        let pid = self.members[i].pid;
        if self.members[i].stopped {
            self.terminate(pid, SIGKILL as i32);
            return false;
        }
        loop {
            let m = &mut self.members[i];
            let next = (m.pending & !m.blocked()).trailing_zeros() + 1;
            if !m.deliverable() || word(&m.action(next), 0) != SIG_DFL || !ignored_by_default(next) {
                break;
            }
            // A traced task takes a stop signal only after its tracer has seen
            // it: the tracer gets the signal-delivery stop (trace_signal below)
            // and decides whether the task takes the stop or the signal is
            // dropped. Without this the SIGSTOP a traced program raises to
            // reach its tracer stopped it in place and the tracer waited for a
            // stop that never came (strace and gdb hung on their first stop).
            if m.debug.trace.is_some() && stops(next) {
                break;
            }
            m.pending &= !bit(next);
            m.take_info(next);
            if stops(next) && self.stop(i, next) {
                return false;
            }
        }
        let found = if self.members[i].deliverable() && self.members[i].restarting() { self.found(ctx, out, i) } else { None };
        let m = &mut self.members[i];
        let interrupted = m.deliverable() && m.yields();
        let next = (m.pending & !m.blocked()).trailing_zeros() + 1;
        let (was, pc) = (m.park, m.task.as_mut().map_or(0, |t| t.regs().pc));
        let restarting = m.restarting();
        let seen = |h: u64| !(h == SIG_IGN || (h == SIG_DFL && ignored_by_default(next)));
        match m.park {
            _ if interrupted && found.is_some() => {
                m.retry = None;
                let t = m.task.as_mut().unwrap();
                t.regs().pc += SYS_INSN;
                store_result(t.regs(), found.unwrap() as u64);
            }
            _ if interrupted && !reapable && seen(word(&m.action(next), 0)) && m.task.as_ref().is_some_and(|t| t.held_write().is_some()) => {
                m.retry = None;
                let t = m.task.as_mut().unwrap();
                let n = t.drop_sync().unwrap_or(0);
                t.regs().pc += SYS_INSN;
                store_result(t.regs(), n as u64);
            }
            _ if interrupted && restarting => {
                m.retry = None;
                let call = syscall::call(m.task.as_mut().unwrap().regs().x[8]);
                // What no program expects to fail with EINTR. A futex call
                // that starts again after a signal is a priority-inheriting
                // wait, whose manual page has no EINTR: the handler runs and
                // the call is re-entered, whatever SA_RESTART says.
                let always = matches!(call, Some(Call::Ptrace | Call::ProcessVmReadv | Call::ProcessVmWritev | Call::Close | Call::Futex));
                let waiting = matches!(call, Some(Call::Ppoll | Call::Pselect6 | Call::EpollPwait | Call::EpollPwait2 | Call::RtSigsuspend | Call::Semop | Call::Semtimedop | Call::Msgsnd | Call::Msgrcv));
                if !reapable && !always && seen(word(&m.action(next), 0)) && (waiting || word(&m.action(next), 8) & SA_RESTART == 0) {
                    let t = m.task.as_mut().unwrap();
                    t.regs().pc += SYS_INSN;
                    let v = t.drop_sync().unwrap_or(syscall::EINTR) as u64;
                    store_result(t.regs(), v);
                }
            }
            Park::Sleep(until) if interrupted && timer::now() < until => {
                store_result(m.task.as_mut().unwrap().regs(), syscall::EINTR as u64);
            }
            Park::Futex(until) => {
                let woke = futex::finish(m.fast.sleeper());
                let pi = core::mem::take(&mut m.pi_wait);
                let mut v = None;
                if pi {
                    // A wait for a priority-inheriting lock ends with the lock,
                    // which is taken up here: the new holder writes the word
                    // at the address it waited on, its own number and the mark
                    // of a dead owner if the giver died. A wait that was not
                    // given the lock is cancelled here; then the time is
                    // looked at, and what is left is a signal or a stranger's
                    // FUTEX_WAKE. futex(2) has no EINTR for this call, so the
                    // handler runs and the call starts again whatever
                    // SA_RESTART says, and the time-out is absolute, so the
                    // second start is exact.
                    match if woke { pi::take_up(m.pid) } else { None } {
                        Some((at, word)) => {
                            m.task.as_mut().unwrap().update_u32(at, |_| Some(word));
                            v = Some(0);
                        }
                        None => {
                            pi::cancel(m.pid);
                            if timer::now() >= until {
                                v = Some(ETIMEDOUT as u64);
                            } else {
                                let t = m.task.as_mut().unwrap();
                                t.regs().pc -= SYS_INSN;
                                m.rewound = Some(t.regs().pc);
                            }
                        }
                    }
                }
                let v = v.unwrap_or(if woke {
                    0
                } else if interrupted {
                    syscall::EINTR as u64
                } else {
                    ETIMEDOUT as u64
                });
                store_result(m.task.as_mut().unwrap().regs(), v);
            }
            _ => {}
        }
        m.park = Park::Run;
        if self.trace_woke(i, was, pc, interrupted) {
            return false;
        }
        let m = &mut self.members[i];
        if !interrupted {
            return true;
        }
        m.pending &= !bit(next);
        let info = m.take_info(next);
        if self.trace_signal(i, next, info) {
            return false;
        }
        let going = self.deliver(i, next, info);
        if going
            && let Some(m) = self.members.get_mut(i)
            && let Some(old) = m.suspend.take()
        {
            m.state.sigmask = old;
        }
        going
    }

    fn deliver(&mut self, i: usize, sig: u32, info: Info) -> bool {
        let m = &mut self.members[i];
        let act = m.action(sig);
        let handler = word(&act, 0);
        if sig == SIGKILL || handler == SIG_DFL {
            if sig != SIGKILL && ignored_by_default(sig) {
                // A default stop signal (SIGSTOP and friends) stops the task.
                // The untraced path took it in the loop above; a traced task
                // reaches here only when its tracer passed the signal on.
                if stops(sig) {
                    return !self.stop(i, sig);
                }
                return true;
            }
            let pid = m.pid;
            self.terminate(pid, sig as i32);
            return false;
        }
        if handler == SIG_IGN {
            return true;
        }
        let saved = m.suspend.take().unwrap_or(m.state.sigmask);
        match push_frame(m.task.as_mut().unwrap(), &mut m.state, sig, &siginfo(sig, &info), saved) {
            None => {
                let pid = m.pid;
                self.terminate(pid, SIGSEGV as i32);
                false
            }
            Some(reset) => {
                if reset {
                    self.share_state(i);
                }
                true
            }
        }
    }

    fn share_state(&mut self, i: usize) {
        let tgid = self.members[i].tgid;
        let (actions, umask) = (self.members[i].state.sigactions.clone(), self.members[i].state.umask);
        for m in self.members.iter_mut().filter(|m| m.tgid == tgid) {
            m.state.sigactions.clone_from(&actions);
            m.state.umask = umask;
        }
    }

    fn sigreturn(&mut self, i: usize) -> Done {
        let m = &mut self.members[i];
        if !pop_frame(m.task.as_mut().unwrap(), &mut m.state) {
            let pid = m.pid;
            self.terminate(pid, SIGSEGV as i32);
        }
        Done::Keep
    }

    fn signal(&mut self, pid: u32, sig: u32) {
        self.signal_info(pid, sig, Info { code: SI_KERNEL, ..Info::default() });
    }

    fn signal_info(&mut self, pid: u32, sig: u32, info: Info) {
        let Some(i) = self.find(pid) else { return };
        let tgid = self.members[i].tgid;
        if sig == SIGCHLD {
            // A process that ignores the signal waits for its children all the same.
            files::stir(super::edge::wait_key(tgid));
        }
        self.sent(tgid, sig);
        let at = self.members.iter().position(|m| m.tgid == tgid && m.running() && m.blocked() & bit(sig) == 0);
        let at = at.or_else(|| self.members.iter().position(|m| m.tgid == tgid && m.running())).unwrap_or(i);
        raise_info(&mut self.members[at], sig, info);
    }

    fn sent(&mut self, tgid: u32, sig: u32) {
        let gone = match sig {
            SIGCONT => STOPS,
            s if stops(s) => bit(SIGCONT),
            _ => return,
        };
        let mut woke = false;
        for m in self.members.iter_mut().filter(|m| m.tgid == tgid) {
            m.pending &= !gone;
            if sig == SIGCONT && m.stopped {
                m.stopped = false;
                touch(m);
                woke = true;
            }
        }
        if woke {
            self.notify(tgid, CLD_CONTINUED, SIGCONT, CONTINUED);
        }
    }

    fn notify(&mut self, tgid: u32, code: i32, sig: u32, status: i32) {
        let Some(i) = self.find(tgid) else { return };
        self.members[i].report = Some(status);
        let ppid = self.members[i].ppid;
        let uid = self.members[i].table.as_ref().map_or(0, |t| t.borrow().ruid);
        if let Some(p) = self.find(ppid)
            && self.members[p].alive()
            && word(&self.members[p].action(SIGCHLD), 8) & SA_NOCLDSTOP == 0
        {
            self.signal_info(ppid, SIGCHLD, Info { code, pid: tgid, uid, status: sig as i32, ..Info::default() });
        }
        files::wake();
    }

    fn stop(&mut self, i: usize, sig: u32) -> bool {
        let tgid = self.members[i].tgid;
        let ppid = self.find(tgid).map_or(0, |k| self.members[k].ppid);
        if !self.find(ppid).is_some_and(|p| self.members[p].alive() && self.members[p].task.is_some()) {
            return false;
        }
        for m in self.members.iter_mut().filter(|m| m.tgid == tgid) {
            m.stopped = true;
        }
        self.notify(tgid, CLD_STOPPED, sig, ((sig as i32) << 8) | 0x7f);
        true
    }

    fn take_posts(&mut self) {
        let now = process::posts();
        if now == self.seen_posts {
            return;
        }
        self.seen_posts = now;
        let leaders: Vec<u32> = self.members.iter().filter(|m| m.leader() && m.alive()).map(|m| m.pid).collect();
        for pid in leaders {
            let Some((bits, from, uid)) = process::take_posted(pid) else { continue };
            for sig in 1..=NSIG {
                if bits & bit(sig) != 0 {
                    let info = match super::mqueue::take_note(pid, sig) {
                        Some((from, uid, value)) => Info { code: SI_MESGQ, pid: from, uid, value, ..Info::default() },
                        None => Info { code: SI_USER, pid: from, uid, ..Info::default() },
                    };
                    self.signal_info(pid, sig, info);
                }
            }
        }
    }

    fn fire_timers(&mut self) {
        let now = timer::now();
        if now < self.timer_due {
            return;
        }
        let mut due = NEVER;
        let mut fired = Vec::new();
        for m in self.members.iter_mut().filter(|m| m.alive() && m.leader()) {
            for (which, t) in m.timers.itimer.iter_mut().enumerate() {
                let Some((at, every)) = *t else { continue };
                if now < at {
                    due = due.min(at);
                    continue;
                }
                *t = (every > 0).then(|| (at.max(now.saturating_sub(every)) + every, every));
                due = due.min(t.map_or(NEVER, |(at, _)| at));
                fired.push((m.pid, [SIGALRM, SIGVTALRM, SIGPROF][which]));
            }
        }
        let mut posix = Vec::new();
        for m in self.members.iter_mut().filter(|m| m.alive() && m.leader()) {
            for p in m.timers.posix.iter_mut() {
                let Some(at) = p.at.filter(|&at| now >= at) else {
                    due = due.min(p.at.unwrap_or(NEVER));
                    continue;
                };
                let missed = (now - at).checked_div(p.every).unwrap_or(0);
                p.at = (p.every > 0).then(|| at + (missed + 1) * p.every);
                due = due.min(p.at.unwrap_or(NEVER));
                p.overrun = missed.min(i32::MAX as u64) as i32;
                if p.sig != 0 {
                    posix.push((p.tid.unwrap_or(m.pid), p.sig, Info { code: SI_TIMER, pid: p.id as u32, uid: p.overrun as u32, value: p.value, ..Info::default() }));
                }
            }
        }
        self.timer_due = due;
        for (pid, sig) in fired {
            self.signal_info(pid, sig, Info { code: SI_KERNEL, ..Info::default() });
        }
        for (pid, sig, info) in posix {
            self.signal_info(pid, sig, info);
        }
    }

    fn posix_timer(&mut self, i: usize, call: Call, a: [u64; 4]) -> i64 {
        self.timer_due = 0;
        let tgid = self.members[i].tgid;
        let Some(l) = self.find(tgid) else { return syscall::ESRCH };
        if matches!(call, Call::TimerCreate) {
            let clock = match a[0] {
                0 | 5 | 8 => 0,
                1..=4 | 6 | 7 | 9 => 1,
                _ => return EINVAL,
            };
            let ids: Vec<i32> = self.members[l].timers.posix.iter().map(|p| p.id).collect();
            if ids.len() >= TIMERS_MAX {
                return EAGAIN;
            }
            let id = (0..).find(|n| !ids.contains(n)).unwrap_or(0);
            let (mut sig, mut tid, mut value) = (SIGALRM, None, id as u64);
            if a[1] != 0 {
                let task = self.members[i].task.as_mut().unwrap();
                let Some(raw) = task.read(a[1], 20) else { return EFAULT };
                value = u64::from_le_bytes(raw[0..8].try_into().unwrap());
                let signo = i32::from_le_bytes(raw[8..12].try_into().unwrap());
                let notify = i32::from_le_bytes(raw[12..16].try_into().unwrap());
                let thread = u32::from_le_bytes(raw[16..20].try_into().unwrap());
                sig = signo as u32;
                match notify {
                    0 => {}
                    1 => sig = 0,
                    4 if self.members.iter().any(|m| m.pid == thread && m.tgid == tgid && m.alive()) => tid = Some(thread),
                    _ => return EINVAL,
                }
                if notify != 1 && !(1..=64).contains(&signo) {
                    return EINVAL;
                }
            }
            let task = self.members[i].task.as_mut().unwrap();
            if !task.write(a[2], &id.to_le_bytes()) {
                return EFAULT;
            }
            self.members[l].timers.posix.push(Posix { id, clock, sig, tid, value, at: None, every: 0, overrun: 0 });
            return 0;
        }
        let Some(k) = self.members[l].timers.posix.iter().position(|p| p.id as u64 == a[0] & 0xffff_ffff) else { return EINVAL };
        let p = self.members[l].timers.posix[k];
        let (new, old) = match call {
            Call::TimerDelete => {
                self.members[l].timers.posix.remove(k);
                return 0;
            }
            Call::TimerGetoverrun => return p.overrun as i64,
            Call::TimerGettime => (0, a[1]),
            _ => (a[2], a[3]),
        };
        let now = timer::now();
        let task = self.members[i].task.as_mut().unwrap();
        if old != 0 {
            let left = p.at.map_or(0, |at| timer::ticks_to_us(at.saturating_sub(now)).max(1));
            let every = timer::ticks_to_us(p.every);
            let mut b = [0u8; ITIMERSPEC as usize];
            for (n, v) in [every / 1_000_000, every % 1_000_000 * 1000, left / 1_000_000, left % 1_000_000 * 1000].iter().enumerate() {
                b[n * 8..n * 8 + 8].copy_from_slice(&v.to_le_bytes());
            }
            if !task.write(old, &b) {
                return EFAULT;
            }
        }
        if new == 0 {
            return 0;
        }
        let Some(raw) = task.read(new, ITIMERSPEC) else { return EFAULT };
        let (Some(every), Some(value)) = (syscall::duration_us(&raw[0..16]), syscall::duration_us(&raw[16..32])) else { return EINVAL };
        let at = if value == 0 {
            None
        } else if a[1] & 1 != 0 {
            let Some(clock) = syscall::clock(p.clock) else { return EINVAL };
            let current = syscall::duration_us(&clock).unwrap_or(0);
            Some(if value > current { timer::deadline_us(value - current) } else { now })
        } else {
            Some(timer::deadline_us(value))
        };
        let t = &mut self.members[l].timers.posix[k];
        t.at = at;
        t.every = timer::us_to_ticks(every);
        t.overrun = 0;
        0
    }

    fn itimer(&mut self, i: usize, which: u64, new: u64, old: u64) -> i64 {
        self.timer_due = 0;
        if which > 2 {
            return EINVAL;
        }
        let tgid = self.members[i].tgid;
        let Some(l) = self.find(tgid) else { return syscall::ESRCH };
        let now = timer::now();
        let us = |t: u64| timer::ticks_to_us(t);
        let current = self.members[l].timers.itimer[which as usize];
        let task = self.members[i].task.as_mut().unwrap();
        if old != 0 {
            let (left, every) = current.map_or((0, 0), |(at, every)| (us(at.saturating_sub(now)).max(1), us(every)));
            let mut b = [0u8; ITIMERVAL as usize];
            for (k, v) in [every / 1_000_000, every % 1_000_000, left / 1_000_000, left % 1_000_000].iter().enumerate() {
                b[k * 8..k * 8 + 8].copy_from_slice(&v.to_le_bytes());
            }
            if current.is_none() {
                b = [0; ITIMERVAL as usize];
            }
            if !task.write(old, &b) {
                return EFAULT;
            }
        }
        if new != 0 {
            let Some(raw) = task.read(new, ITIMERVAL) else { return EFAULT };
            let w = |k: usize| i64::from_le_bytes(raw[k * 8..k * 8 + 8].try_into().unwrap());
            let (isec, iusec, vsec, vusec) = (w(0), w(1), w(2), w(3));
            if isec < 0 || vsec < 0 || !(0..1_000_000).contains(&iusec) || !(0..1_000_000).contains(&vusec) {
                return EINVAL;
            }
            let every = timer::us_to_ticks(isec as u64 * 1_000_000 + iusec as u64);
            let value = vsec as u64 * 1_000_000 + vusec as u64;
            self.members[l].timers.itimer[which as usize] = (value > 0).then(|| (timer::deadline_us(value), every));
        }
        0
    }

    fn signal_pgid(&mut self, pgid: u32, sig: u32) {
        let leaders: Vec<u32> = self.members.iter().filter(|m| m.leader() && m.alive() && m.pgid == pgid).map(|m| m.pid).collect();
        for pid in leaders {
            self.signal(pid, sig);
        }
    }

    fn cpu_ticks(&self, i: usize, which: super::cputime::Which) -> Option<u64> {
        match which {
            super::cputime::Which::Thread(t) => {
                let k = if t == 0 { i } else { self.members.iter().position(|m| m.pid == t && m.alive())? };
                Some(self.members[k].usage.total())
            }
            super::cputime::Which::Process(p) => {
                let tgid = if p == 0 { self.members[i].tgid } else { p };
                let base = process::list().into_iter().find(|q| q.pid == tgid)?.cpu;
                Some(base + self.members.iter().filter(|m| m.tgid == tgid).map(|m| m.usage.unreported()).sum::<u64>())
            }
        }
    }

    fn kick_all(&self) {
        for core in self.members.iter().filter_map(|m| m.on_core) {
            smp::kick(core);
        }
    }

    fn recall(&mut self, tgid: u32) {
        self.q.reset();
        for m in self.members.iter_mut().filter(|m| m.tgid == tgid) {
            if let Some(core) = m.on_core.take() {
                smp::kick(core);
                loop {
                    if let Some((_, busy)) = smp::poll(core) {
                        m.usage.away += busy;
                        break;
                    }
                    smp::rest(timer::deadline_us(SLICE_US));
                }
            }
        }
    }

    fn remove(&mut self, k: usize) {
        self.q.reset();
        let m = self.members.remove(k);
        Self::trace_dropped(&m);
        super::threads::forget(m.pid);
        if let Some(t) = &m.task {
            let mut usage = m.usage;
            usage.report(m.tgid, t, None);
        }
        self.changed = true;
        if self.next > k {
            self.next -= 1;
        }
    }

    /// A robust mutex the thread still holds goes to the next that wants it,
    /// and so do the priority-inheriting locks the kernel held for it.
    ///
    /// The order matters. A grant the thread was given and never took up is
    /// taken up here first: the word is written at the address it waited on,
    /// which is memory the thread still has. Then its locks go to the best of
    /// the waiters, marked with the death: the mark and the new holder's number
    /// are what the woken waiter writes when its wait ends. The robust list
    /// comes last and skips every lock just handed over: that walk writes
    /// "nobody" into the word, and a robust lock with nobody in it can be taken
    /// by another core before the new holder has it.
    fn orphan_locks(m: &Member) {
        let Some(task) = &m.task else { return };
        if let Some((at, word)) = pi::take_up(m.pid) {
            task.update_u32(at, |_| Some(word));
        }
        let handed = pi::thread_gone(m.pid);
        for (key, sleeper) in handed.iter() {
            futex::wake_one(*key, sleeper);
        }
        let skip: Vec<futex::Key> = handed.iter().map(|(k, _)| *k).collect();
        for at in task.orphan_locks(m.pid, &skip) {
            if let Some(key) = task.futex_slot(at) {
                Self::futex_wake(key, 1, futex::ALL_BITS);
            }
        }
    }

    /// All threads of a program that ends or becomes another one.
    fn drop_threads(&mut self, tgid: u32, keep: u32) {
        self.recall(tgid);
        self.members.iter().filter(|m| m.tgid == tgid).for_each(Self::orphan_locks);
        let mut k = 0;
        while k < self.members.len() {
            let m = &self.members[k];
            if m.tgid == tgid && !m.leader() && m.pid != keep {
                self.remove(k);
            } else {
                k += 1;
            }
        }
    }

    fn exit_thread(&mut self, i: usize, code: u64) {
        self.q.reset();
        let (pid, tgid) = (self.members[i].pid, self.members[i].tgid);
        if !self.members.iter().any(|m| m.tgid == tgid && m.pid != pid && m.running()) {
            self.terminate(pid, ((code & 0xff) << 8) as i32);
            return;
        }
        Self::orphan_locks(&self.members[i]);
        let task = self.members[i].task.as_mut().unwrap();
        let at = task.tid_address();
        if at != 0
            && task.write(at, &0u32.to_le_bytes())
            && let Some(key) = task.futex_slot(at)
        {
            Self::futex_wake(key, 1, futex::ALL_BITS);
        }
        if pid == tgid {
            let m = &mut self.members[i];
            if let Some(t) = &m.task {
                m.usage.report(tgid, t, None);
            }
            m.task = None;
            m.table = None;
            m.park = Park::Gone;
            self.changed = true;
        } else {
            self.members[i].status = Some(((code & 0xff) << 8) as i32);
            self.remove(i);
        }
        files::wake();
    }

    /// Whether the thread a lock word names is somewhere on this machine: one of
    /// ours, a thread of another program, or a program of its own.
    fn lives(tid: u32, group: &Self) -> bool {
        group.find(tid).is_some() || super::threads::group_of(tid).is_some() || process::exists(tid)
    }

    /// Where a thread stands on its own: its class and nice value, and nothing
    /// lent. What the table lends is the table's to say, and it is kept apart so
    /// that a borrowed standing is never mistaken for the thread's own.
    pub(super) fn standing(m: &Member) -> u32 {
        let (policy, priority, _) = m.state.admin.sched();
        pi::rank(policy, priority, m.state.nice)
    }

    /// Where a thread stands for the pick: its own standing, or what a thread
    /// waiting behind one of its locks has lent it, whichever is better.
    pub(super) fn rank(m: &Member) -> u32 {
        Self::standing(m).max(pi::floor(m.pid))
    }

    /// Says what a thread's own standing now is, so that a `setpriority` or a
    /// `sched_setscheduler` moves what it lends and what it is lent. A thread
    /// that is not in the table has no entry to move, and pays only the lookup.
    fn note_rank(&mut self, k: usize) {
        let pid = self.members[k].pid;
        pi::note(pid, Self::standing(&self.members[k]));
    }

    /// `FUTEX_LOCK_PI`, `FUTEX_TRYLOCK_PI` and `FUTEX_UNLOCK_PI`, which futex(2)
    /// describes as the mutex that lends the thread holding it the standing of
    /// the thread waiting behind it.
    ///
    /// A take that meets no contention stays in the program's own words: musl
    /// does that first compare-and-swap itself and calls only when it fails.
    /// What reaches here therefore already has somebody on it, or is a give-back
    /// with waiters, and a program that never asks for the protocol pays for
    /// none of it.
    fn futex_pi(&mut self, i: usize, key: futex::Key, at: u64, cmd: u64, timeout: u64) -> Done {
        let (tid, base, sleeper) = (self.members[i].pid, Self::standing(&self.members[i]), self.members[i].fast.sleeper().clone());
        if cmd == FUTEX_UNLOCK_PI {
            let Some(word) = self.members[i].task.as_ref().unwrap().peek_u32(at) else { return Done::Value(EFAULT) };
            // The give-back belongs to the thread the word names and to no
            // other: anything else is EPERM, whatever the kernel's table holds.
            if word & pi::TID != tid {
                return Done::Value(syscall::EPERM);
            }
            return match pi::unlock(key, tid, base) {
                pi::Given::Held => Done::Value(syscall::EPERM),
                pi::Given::Empty => {
                    self.members[i].task.as_mut().unwrap().update_u32(at, |_| Some(0));
                    Done::Value(0)
                }
                pi::Given::Next { sleeper } => {
                    // The word keeps naming the giver with the waiters bit: the
                    // waiter that was given the lock writes its own number when
                    // its wait ends, at the address it waits on. Until then no
                    // one can take the word, and a FUTEX_LOCK_PI that arrives in
                    // between queues behind the grant.
                    futex::wake_one(key, &sleeper);
                    Done::Value(0)
                }
            };
        }
        // A grant the kernel has given this thread, standing while its wait is
        // not ended: take it up here, since the wait is over. The word goes to
        // the address the thread waited on, which is the memory it still owns.
        if let Some((at, word)) = pi::take_up(tid) {
            if self.members[i].task.as_mut().unwrap().update_u32(at, |_| Some(word)).is_none() {
                return Done::Value(EFAULT);
            }
            return Done::Value(0);
        }
        // A wait may not pass the time the caller gave it: absolute, and on the
        // realtime clock, which is the clock this operation is defined against.
        let until = if timeout == 0 {
            NEVER
        } else {
            let Some(spec) = self.members[i].task.as_mut().unwrap().read(timeout, syscall::TIMESPEC) else { return Done::Value(EFAULT) };
            let Some(us) = syscall::duration_us(&spec) else { return Done::Value(EINVAL) };
            let Some(clock) = syscall::clock(0).and_then(|c| syscall::duration_us(&c)) else { return Done::Value(EINVAL) };
            timer::deadline_us(us.saturating_sub(clock))
        };
        let try_lock = cmd == FUTEX_TRYLOCK_PI;
        for _ in 0..16u8 {
            let Some(word) = self.members[i].task.as_ref().unwrap().peek_u32(at) else {
                pi::cancel(tid);
                return Done::Value(EFAULT);
            };
            // What a word naming the caller means is the table's to say: the
            // caller holds the lock (EDEADLK, which is what futex(2) answers a
            // second take by its owner), or the lock was given to another
            // waiter whose turn to write the word has not come yet, and the
            // caller is going to wait for it like anybody else.
            let lives = |t: u32| Self::lives(t, self);
            match pi::lock(key, word, tid, base, at, &sleeper, try_lock, lives) {
                pi::Locked::Err(e) => {
                    pi::cancel(tid);
                    return Done::Value(e);
                }
                pi::Locked::Wait => {
                    // A thread waiting for a priority-inheriting lock leaves
                    // its own mark in the word, and futex(2) says so: the
                    // holder reads it to know that giving the lock back has to
                    // come here rather than be a plain store. The wait is for
                    // that marked word and no other: the holder runs on another
                    // core and may have let go since the word was read, and a
                    // wait for what the word says now would be a wait on a lock
                    // that is free, or held by a thread that sees no mark.
                    let owner = word & pi::TID;
                    let expect = if owner == 0 {
                        word
                    } else {
                        let mark = |v: u32| (v & pi::TID == owner).then_some(v | pi::WAITERS);
                        match self.members[i].task.as_mut().unwrap().update_u32(at, mark) {
                            Some(was) if was & pi::TID == owner => was | pi::WAITERS,
                            Some(_) => {
                                pi::cancel(tid);
                                continue;
                            }
                            None => {
                                pi::cancel(tid);
                                return Done::Value(EFAULT);
                            }
                        }
                    };
                    let read = || self.members[i].task.as_ref().unwrap().peek_u32(at);
                    match futex::wait(&sleeper, key, futex::ALL_BITS, expect, 0, read) {
                        // The word moved while the wait was being put up:
                        // either the lock came free or it came to us, and the
                        // loop has a look again.
                        futex::Queued::Changed => {
                            pi::cancel(tid);
                            continue;
                        }
                        futex::Queued::Fault => {
                            pi::cancel(tid);
                            return Done::Value(EFAULT);
                        }
                        futex::Queued::NoMemory => {
                            pi::cancel(tid);
                            return Done::Value(syscall::ENOMEM);
                        }
                        futex::Queued::Yes => {}
                    }
                    store_result(self.members[i].task.as_mut().unwrap().regs(), 0);
                    self.members[i].pi_wait = true;
                    self.members[i].park = Park::Futex(until);
                    return Done::Keep;
                }
                pi::Locked::Take => {
                    // One compare-and-swap, so that a take that raced ours stays
                    // a take we see and not one we lost by writing over it. Only
                    // a word with nobody in it is taken; the mark of an owner
                    // that died is kept for the thread that takes the lock up to
                    // report EOWNERDEAD from.
                    let change = |v: u32| if v & pi::TID == 0 { Some((v & pi::OWNER_DIED) | tid) } else { None };
                    let Some(was) = self.members[i].task.as_mut().unwrap().update_u32(at, change) else {
                        pi::cancel(tid);
                        return Done::Value(EFAULT);
                    };
                    if was & pi::TID == 0 {
                        return Done::Value(0);
                    }
                }
            }
        }
        // Sixteen takes lost to another thread is no longer a race. futex(2)
        // answers EAGAIN for a word that will not hold still, and core 0 does
        // not spend its time chasing one.
        pi::cancel(tid);
        Done::Value(syscall::EAGAIN)
    }

    fn futex_wake(key: futex::Key, count: u32, bits: u32) -> i64 {
        let woke = futex::wake(key, count, bits);
        if woke < count && key.is_shared() {
            super::shm::futex_post_others(key.addr);
        }
        woke as i64
    }

    #[allow(clippy::too_many_arguments)]
    fn futex(&mut self, i: usize, at: u64, op: u64, value: u64, timeout: u64, other: u64, extra: u64) -> Done {
        let cmd = op & 0x7f;
        if !at.is_multiple_of(4) {
            return Done::Value(EINVAL);
        }
        let private = op & FUTEX_PRIVATE != 0;
        let task = self.members[i].task.as_mut().unwrap();
        let slot = |task: &Task, va: u64| if private { Some(futex::Key::private(task.space_id(), va)) } else { task.futex_slot(va) };
        let Some(key) = slot(task, at) else { return Done::Value(EFAULT) };
        match cmd {
            FUTEX_WAIT | FUTEX_WAIT_BITSET => {
                let bits = if cmd == FUTEX_WAIT_BITSET { extra as u32 } else { futex::ALL_BITS };
                if bits == 0 {
                    return Done::Value(EINVAL);
                }
                if task.read(at, 4).is_none() {
                    return Done::Value(EFAULT);
                }
                let until = if timeout == 0 {
                    NEVER
                } else {
                    let Some(spec) = task.read(timeout, syscall::TIMESPEC) else { return Done::Value(EFAULT) };
                    let Some(us) = syscall::duration_us(&spec) else { return Done::Value(EINVAL) };
                    if cmd == FUTEX_WAIT_BITSET {
                        let clock = if op & FUTEX_CLOCK_REALTIME != 0 { 0 } else { 1 };
                        let now_us = syscall::clock(clock).and_then(|c| syscall::duration_us(&c)).unwrap_or(0);
                        timer::deadline_us(us.saturating_sub(now_us))
                    } else {
                        timer::deadline_us(us)
                    }
                };
                let task = self.members[i].task.as_ref().unwrap();
                match futex::wait(self.members[i].fast.sleeper(), key, bits, value as u32, 0, || task.peek_u32(at)) {
                    futex::Queued::Yes => {}
                    futex::Queued::Changed => return Done::Value(syscall::EAGAIN),
                    futex::Queued::Fault => return Done::Value(EFAULT),
                    futex::Queued::NoMemory => return Done::Value(syscall::ENOMEM),
                }
                store_result(self.members[i].task.as_mut().unwrap().regs(), 0);
                self.members[i].park = Park::Futex(until);
                Done::Keep
            }
            FUTEX_LOCK_PI | FUTEX_TRYLOCK_PI => self.futex_pi(i, key, at, cmd, timeout),
            FUTEX_UNLOCK_PI => self.futex_pi(i, key, at, cmd, timeout),
            FUTEX_WAKE => Done::Value(Self::futex_wake(key, fast::wake_count(value), futex::ALL_BITS)),
            FUTEX_WAKE_BITSET if extra as u32 == 0 => Done::Value(EINVAL),
            FUTEX_WAKE_BITSET => Done::Value(Self::futex_wake(key, fast::wake_count(value), extra as u32)),
            FUTEX_REQUEUE | FUTEX_CMP_REQUEUE => {
                if (timeout as u32 as i32) < 0 || (value as u32 as i32) < 0 {
                    return Done::Value(EINVAL);
                }
                let Some(target) = slot(task, other) else { return Done::Value(EFAULT) };
                if cmd == FUTEX_CMP_REQUEUE && task.read(at, 4).is_none() {
                    return Done::Value(EFAULT);
                }
                let task = self.members[i].task.as_ref().unwrap();
                let read = || task.peek_u32(at);
                let check = (cmd == FUTEX_CMP_REQUEUE).then_some((extra as u32, &read as &dyn Fn() -> Option<u32>));
                match futex::requeue(key, target, value as u32, timeout as u32, check) {
                    Ok((woke, moved)) => {
                        if key.is_shared() {
                            super::shm::futex_post_others(key.addr);
                        }
                        Done::Value(if cmd == FUTEX_CMP_REQUEUE { (woke + moved) as i64 } else { woke as i64 })
                    }
                    Err(futex::Queued::Changed) => Done::Value(syscall::EAGAIN),
                    Err(_) => Done::Value(EFAULT),
                }
            }
            _ => Done::Value(syscall::ENOSYS),
        }
    }

    fn terminate(&mut self, pid: u32, status: i32) {
        self.q.reset();
        let Some(i) = self.find(pid) else { return };
        let tgid = self.members[i].tgid;
        if !self.members[i].alive() {
            return;
        }
        self.recall(tgid);
        if self.trace_leaving(i, status) {
            return;
        }
        let status = self.dump_core(i, status);
        for m in self.members.iter_mut().filter(|m| m.tgid == tgid && !m.leader()) {
            m.status = Some(status);
        }
        self.drop_threads(tgid, 0);
        super::shm::undo(tgid);
        let pid = tgid;
        let Some(i) = self.find(pid) else { return };
        let m = &mut self.members[i];
        if let Some(t) = &m.task {
            m.usage.report(m.pid, t, None);
        }
        let uid = m.table.as_ref().map_or(0, |t| t.borrow().ruid);
        m.status = Some(status);
        #[cfg(target_arch = "x86_64")]
        {
            static RT_SHOWN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
            let rt = crate::arch::user::syscall_round_trip_us();
            if rt != 0 && !RT_SHOWN.swap(true, core::sync::atomic::Ordering::Relaxed) {
                crate::println!("user: first syscall round trip {rt} us");
            }
        }
        futex::finish(m.fast.sleeper());
        m.park = Park::Run;
        m.stirs = None;
        m.task = None;
        m.table = None;
        m.timers = Timers::default();
        m.shell = None;
        m.stopped = false;
        m.report = None;
        let ppid = m.ppid;
        process::zombie(pid);
        self.changed = true;
        let orphans: Vec<(u32, u32)> = self.members.iter().filter(|c| c.ppid == pid && c.alive() && c.state.pdeathsig != 0).map(|c| (c.pid, c.state.pdeathsig)).collect();
        for c in self.members.iter_mut().filter(|c| c.ppid == pid) {
            c.ppid = self.root;
        }
        for (child, sig) in orphans {
            self.signal(child, sig);
        }
        self.release_vfork(pid);
        self.trace_gone(pid, ppid, status);
        if let Some(p) = self.find(ppid)
            && self.members[p].alive()
        {
            if !self.waits_for_children(ppid) {
                if !self.trace_holds(pid) {
                    self.reap(pid);
                }
                files::stir(super::edge::wait_key(ppid));
            } else {
                let (code, value) = cld(status);
                self.signal_info(ppid, SIGCHLD, Info { code, pid, uid, status: value, ..Info::default() });
            }
        }
        files::drop_locks(pid as u64, None);
        files::wake();
    }

    fn waits_for_children(&self, pid: u32) -> bool {
        self.find(pid).is_some_and(|p| {
            let act = self.members[p].action(SIGCHLD);
            self.members[p].alive() && word(&act, 0) != SIG_IGN && word(&act, 8) & SA_NOCLDWAIT == 0
        })
    }

    fn reap(&mut self, pid: u32) {
        if pid == self.root {
            return;
        }
        if let Some(i) = self.find(pid) {
            self.q.reset();
            self.members.remove(i);
            process::end(pid);
            self.changed = true;
            if self.next > i {
                self.next -= 1;
            }
        }
    }

    /// Make groups of their own of the living processes that `stay` picks, each with its children.
    fn part(&mut self, stay: impl Fn(&Member) -> bool) -> Vec<Background> {
        let away = |m: &Member| m.alive() && m.leader() && stay(m);
        let mut out = Vec::new();
        while let Some(top) = self.members.iter().find(|m| away(m) && !self.members.iter().any(|p| p.pid == m.ppid && away(p))).map(|m| m.pid) {
            let mut tree = alloc::vec![top];
            while let Some(c) = self.members.iter().find(|m| m.leader() && !tree.contains(&m.pid) && tree.contains(&m.ppid)).map(|m| m.pid) {
                tree.push(c);
            }
            let (mut members, rest): (Vec<Member>, Vec<Member>) = self.members.drain(..).partition(|m| tree.contains(&m.tgid));
            self.members = rest;
            self.next = 0;
            self.q.reset();
            let at = members.iter().position(|m| m.pid == top).unwrap_or(0);
            members.swap(0, at);
            for m in members.iter_mut().filter(|m| m.tgid == top) {
                m.ppid = 1;
            }
            let mut group = Group { members, root: top, fg: top, next: 0, changed: true, unknown: Vec::new(), poll_at: 0, background: true, stages: alloc::vec![top], capture: None, seen_posts: 0, seen_calls: 0, timer_due: 0, q: queue::Queue::default() };
            group.trace_parted();
            self.trace_parted();
            out.push(Background { group });
        }
        out
    }

    fn finish(&mut self) {
        for m in self.members.iter_mut() {
            if let Some(core) = m.on_core {
                smp::kick(core);
                while smp::poll(core).is_none() {
                    smp::rest(timer::deadline_us(SLICE_US));
                }
                m.on_core = None;
            }
        }
        for m in self.members.drain(..) {
            Self::trace_dropped(&m);
            if m.leader() {
                trace::tracer_gone(m.pid);
            }
            if m.pid != self.root && m.leader() {
                process::end(m.pid);
            }
        }
    }

    fn after(&mut self, ctx: &mut Ctx, out: &mut Out, i: usize, trap: Trap) {
        let pid = self.members[i].pid;
        if self.members[i].task.is_none() {
            return;
        }
        let began = timer::now();
        let part = smp::section(if matches!(trap, Trap::Svc) { smp::LAP_CALLS } else { smp::LAP_FAULTS });
        match trap {
            Trap::Irq => self.trace_settle(i),
            Trap::Fault(kind) if { crate::swap::asking(self.members[i].tgid); self.members[i].task.as_mut().unwrap().resolve(kind) } => {
                drop(part);
                super::speed::fault(pid, self.members[i].tgid, false, timer::now() - began);
                if let Some((t, seen)) = self.members[i].task.as_mut().and_then(|t| t.deferred()) {
                    self.members[i].park = Park::Page(t, seen);
                }
                self.trace_settle(i)
            }
            Trap::Fault(kind) => {
                let m = &mut self.members[i];
                let (what, signal) = host::fault(m.task.as_mut().unwrap(), kind);
                let (signal, code) = super::faultcode::classify(m.task.as_mut().unwrap(), signal);
                if self.trace_fault(i, signal) {
                    return;
                }
                let m = &mut self.members[i];
                let sig = signal as u32;
                let handler = word(&m.action(sig), 0);
                if handler > SIG_IGN && m.blocked() & bit(sig) == 0 {
                    let addr = m.task.as_mut().unwrap().regs().far;
                    self.deliver(i, sig, Info { code, addr, ..Info::default() });
                    return;
                }
                let pc = m.task.as_mut().unwrap().regs().pc;
                println!("{} crashed: {what} at pc {:#x}", m.name, pc);
                self.terminate(pid, signal);
            }
            Trap::Svc => {
                let retry = self.members[i].rewound.take().is_some();
                self.members[i].stirs = None;
                let tgid = self.members[i].tgid;
                if self.trace_entry(i) {
                    return;
                }
                let x = &self.members[i].task.as_mut().unwrap().regs().x;
                let (number, args) = (x[8], [x[0], x[1], x[2]]);
                let class = if host::RAN_LOCAL.load(Relaxed) {
                    0
                } else if retry {
                    2
                } else if host::ORIGIN.load(Relaxed) == 7 {
                    1
                } else {
                    3
                };
                super::speed::origin(number, class);
                if number == 113 {
                    super::speed::clock_id(self.members[i].task.as_mut().unwrap().regs().x[0]);
                }
                let done = match syscall::call(number) {
                    _ if let Some(done) = self.seccomp_entry(i, retry) => done,
                    _ if self.trace_skipped(i, number) => Done::Value(syscall::ENOSYS),
                    Some(call) => {
                        let r = self.members[i].task.as_mut().unwrap().regs();
                        let gate = crate::netfs::enter(pid as u64, crate::netfs::signature(number, &r.x[..6], r.pc));
                        let done = self.call_masked(ctx, out, i, call);
                        if crate::netfs::leave(gate, matches!(done, Done::Value(_))) { Done::Block } else { done }
                    }
                    None => {
                        let name = self.members[i].name.clone();
                        Done::Value(host::refuse(&name, number, &mut self.unknown))
                    }
                };
                super::speed::call(pid, tgid, false, number, args, timer::now() - began, retry, matches!(done, Done::Block));
                drop(part);
                let Some(i) = self.find(pid) else { return };
                let m = &mut self.members[i];
                if !m.alive() || m.task.is_none() {
                    return;
                }
                match done {
                    Done::Value(v) => store_result(m.task.as_mut().unwrap().regs(), v as u64),
                    Done::Block => {
                        let fd = m.task.as_mut().unwrap().regs().x[0];
                        if m.stirs.is_none()
                            && let Some(table) = m.table.clone()
                        {
                            m.stirs = if matches!(syscall::call(number), Some(Call::Pselect6)) {
                                let x = m.task.as_mut().unwrap().regs().x;
                                m.task.as_ref().and_then(|task| super::edge::select_stirs(&table.borrow(), task, [x[0], x[1], x[2], x[3]], Some(files::Stirs::start())))
                            } else if matches!(syscall::call(number), Some(Call::Ppoll)) {
                                let x = m.task.as_mut().unwrap().regs().x;
                                m.task.as_ref().and_then(|task| super::edge::ppoll_stirs(&table.borrow(), task, x[0], x[1], Some(files::Stirs::start())))
                            } else {
                                super::edge::blocked(&table.borrow(), syscall::call(number), fd, tgid)
                            };
                        }
                        m.handed = m.table.clone().zip(m.task.as_mut()).is_some_and(|(t, task)| super::edge::rewaitable(&t.borrow(), task));
                        let regs = m.task.as_mut().unwrap().regs();
                        regs.pc -= SYS_INSN;
                        m.rewound = Some(regs.pc);
                        let (wait, until) = m.stirs.as_ref().map_or((RETRY_US, NEVER), |s| (KEYED_RETRY_US, s.until));
                        let seen = m.stirs.as_ref().map_or_else(files::events, |s| s.seen());
                        m.park = Park::Retry(seen, timer::deadline_us(wait).min(m.retry.unwrap_or(NEVER)).min(until));
                        if let Some((t, seen)) = m.task.as_mut().and_then(|t| t.deferred()) {
                            m.park = Park::Page(t, seen);
                            m.rewound = None;
                        }
                    }
                    Done::Keep => {}
                }
                self.trace_exit(i);
                self.trace_settle(i);
            }
        }
    }

    fn call(&mut self, ctx: &mut Ctx, out: &mut Out, i: usize, call: Call) -> Done {
        let [a0, a1, a2, a3, a4, a5, ..] = self.members[i].task.as_mut().unwrap().regs().x;
        let pid = self.members[i].pid;
        let tgid = self.members[i].tgid;
        process::set_current(tgid);
        match call {
            Call::Exit => {
                self.exit_thread(i, a0);
                Done::Keep
            }
            Call::ExitGroup => {
                self.terminate(pid, ((a0 & 0xff) << 8) as i32);
                Done::Keep
            }
            Call::GetPid => Done::Value(tgid as i64),
            Call::ClockGettime | Call::ClockGetres if super::cputime::decode(a0).is_some() => {
                let ticks = super::cputime::decode(a0).and_then(|which| self.cpu_ticks(i, which));
                Done::Value(super::cputime::answer(self.members[i].task.as_mut().unwrap(), matches!(call, Call::ClockGetres), ticks, a1))
            }
            Call::GetTid => Done::Value(pid as i64),
            Call::Getrusage => {
                let who = a0 as i64 as i32;
                if !(-1..=1).contains(&who) {
                    return Done::Value(syscall::EINVAL);
                }
                let ticks = if who == -1 { 0 } else { process::list().iter().find(|p| p.pid == tgid).map_or(0, |p| p.cpu) };
                let us = timer::ticks_to_us(ticks);
                let mut usage = [0u8; 144];
                usage[..8].copy_from_slice(&(us / 1_000_000).to_le_bytes());
                usage[8..16].copy_from_slice(&(us % 1_000_000).to_le_bytes());
                let task = self.members[i].task.as_mut().unwrap();
                Done::Value(if task.write(a1, &usage) { 0 } else { syscall::EFAULT })
            }
            Call::Futex => self.futex(i, a0, a1, a2, a3, a4, a5),
            Call::SetTidAddress => {
                self.members[i].task.as_mut().unwrap().set_tid_address(a0);
                Done::Value(pid as i64)
            }
            Call::GetPpid => Done::Value(self.members[i].ppid as i64),
            Call::Clone => Done::Value(self.clone_member(i, a0, a1, a2, a3, a4)),
            Call::Seccomp => {
                let v = self.seccomp_call(i, [a0, a1, a2]);
                self.kick_all();
                Done::Value(v)
            }
            Call::Ptrace => self.ptrace(i, a0, a1, a2, a3),
            Call::ProcessVmReadv | Call::ProcessVmWritev => self.vm_rw(i, a0 as u32, (a1, a2), (a3, a4), a5, matches!(call, Call::ProcessVmWritev)),
            Call::Prlimit64 if a0 as u32 != 0 && a0 as u32 != tgid => Done::Value(if process::exists(a0 as u32) { syscall::EPERM } else { syscall::ESRCH }),
            Call::GetRobustList if a0 as u32 != 0 => {
                let Some(k) = self.members.iter().position(|m| m.pid == a0 as u32 && m.task.is_some()) else {
                    return Done::Value(if process::exists(a0 as u32) { syscall::EPERM } else { syscall::ESRCH });
                };
                if self.members[k].tgid != tgid && !self.may_trace(i, k) {
                    return Done::Value(syscall::EPERM);
                }
                let head = self.members[k].task.as_ref().unwrap().robust();
                Done::Value(super::app::robust_out(self.members[i].task.as_mut().unwrap(), head, a1, a2))
            }
            Call::Getrlimit if a0 == RLIMIT_CORE => Done::Value(self.core_limit(i, 0, 0, a1)),
            Call::Setrlimit if a0 == RLIMIT_CORE => Done::Value(self.core_limit(i, 0, a1, 0)),
            Call::Prlimit64 if a1 == RLIMIT_CORE => Done::Value(self.core_limit(i, a0 as u32, a2, a3)),
            Call::Prctl if let Some(v) = self.dumpable(i, a0, a1) => Done::Value(v),
            Call::Prctl if a0 == 16 && pid != tgid && super::threads::name(pid).is_some() => {
                let mut name = [0u8; 16];
                let given = super::threads::name(pid).unwrap_or_default();
                name[..given.len().min(15)].copy_from_slice(&given.as_bytes()[..given.len().min(15)]);
                Done::Value(if self.members[i].task.as_mut().unwrap().write(a1, &name) { 0 } else { syscall::EFAULT })
            }
            Call::Execve => self.execve(ctx, i, a0, a1, a2),
            Call::Wait4 => self.wait4(i, a0, a1, a2, a3),
            Call::Kill => Done::Value(self.kill(i, a0 as i64 as i32, a1)),
            Call::Compat(super::compat::SIGQUEUE) => Done::Value(self.queue(i, a0 as i64 as i32, a1, a2)),
            Call::Tkill | Call::Tgkill => {
                let ruid = self.members[i].table().ruid;
                Done::Value(match call {
                    Call::Tkill => self.tkill((tgid, ruid), None, a0 as u32, a1),
                    _ => self.tkill((tgid, ruid), Some(a0 as u32), a1 as u32, a2),
                })
            }
            Call::Pipe2 => Done::Value(self.pipe2(i, a0, a1)),
            Call::Setpgid => Done::Value(self.setpgid(i, a0 as u32, a1 as u32)),
            Call::Getpgid => Done::Value(self.pick_id(i, a0 as u32, |m| m.pgid)),
            Call::Getsid => Done::Value(self.pick_id(i, a0 as u32, |m| m.sid)),
            Call::Setsid => {
                if self.members.iter().any(|o| o.pgid == tgid && o.tgid != tgid) {
                    return Done::Value(syscall::EPERM);
                }
                for m in self.members.iter_mut().filter(|m| m.tgid == tgid) {
                    m.sid = tgid;
                    m.pgid = tgid;
                }
                process::set_group(tgid, tgid, tgid);
                let mut t = self.members[i].table();
                t.ctty = None;
                t.detached = true;
                drop(t);
                self.changed = true;
                Done::Value(tgid as i64)
            }
            Call::RtSigreturn => self.sigreturn(i),
            Call::Ioctl if matches!(a1 as u32 as u64, TIOCGPGRP | TIOCSPGRP | TIOCGSID | TIOCSCTTY | TIOCNOTTY) => Done::Value(self.job_ioctl(i, a0, a1 as u32 as u64, a2)),
            Call::RtSigaction if a0 == SIGKILL as u64 || a0 == SIGSTOP as u64 || a0 == 0 || a0 > NSIG as u64 => Done::Value(EINVAL),
            Call::Nanosleep | Call::ClockNanosleep if self.live() > 1 || self.background => {
                let m = &mut self.members[i];
                let task = m.task.as_mut().unwrap();
                let (spec, absolute) = if matches!(call, Call::Nanosleep) { (a0, false) } else { (a2, a1 & 1 != 0) };
                let Some(ts) = task.read(spec, syscall::TIMESPEC) else { return Done::Value(EFAULT) };
                let Some(us) = syscall::duration_us(&ts) else { return Done::Value(EINVAL) };
                let now_us = if absolute { syscall::clock(a0).and_then(|c| syscall::duration_us(&c)).unwrap_or(0) } else { 0 };
                let until = timer::deadline_us(us.saturating_sub(now_us));
                store_result(task.regs(), 0);
                m.park = Park::Sleep(until);
                Done::Keep
            }
            Call::SchedYield => Done::Value(0),
            Call::SchedGetaffinity | Call::SchedSetaffinity if a0 as u32 != 0 => Done::Value(self.affinity(i, call, a0 as u32, a1, a2)),
            Call::Setitimer => Done::Value(self.itimer(i, a0, a1, a2)),
            Call::Getitimer => Done::Value(self.itimer(i, a0, 0, a1)),
            Call::RtSigtimedwait => self.sigtimedwait(i, a0, a1, a2, a3),
            Call::RtSigsuspend => self.sigsuspend(i, a0, a1),
            Call::Waitid => self.waitid(i, a0, a1, a2, a3, a4),
            Call::CloseRange => {
                if a2 & files::CLOSE_RANGE_UNSHARE != 0 {
                    let copy = self.members[i].table().fork();
                    self.members[i].table = Some(Rc::new(RefCell::new(copy)));
                }
                let shared = self.members[i].table.clone().unwrap();
                let mut table = shared.borrow_mut();
                Done::Value(files::close_range(&mut table, a0 as u32 as u64, a1 as u32 as u64, a2, |id| files::drop_locks(tgid as u64, Some(id))))
            }
            Call::TimerCreate | Call::TimerSettime | Call::TimerGettime | Call::TimerGetoverrun | Call::TimerDelete => Done::Value(self.posix_timer(i, call, [a0, a1, a2, a3])),
            Call::Read if super::event::signal_mask(&self.members[i].table(), a0).is_some() => self.signalfd_read(i, a0, a1, a2),
            Call::RtSigpending => {
                let leader = self.find(tgid).map_or(0, |k| self.members[k].pending);
                let pending = self.members[i].pending | leader;
                let task = self.members[i].task.as_mut().unwrap();
                Done::Value(if a1 != 8 {
                    EINVAL
                } else if task.write(a0, &pending.to_le_bytes()) {
                    0
                } else {
                    EFAULT
                })
            }
            Call::Fcntl if matches!(a1, 5..=7 | 36..=38) => {
                let m = &mut self.members[i];
                let shared = m.table.clone().unwrap();
                let mut table = shared.borrow_mut();
                let task = m.task.as_mut().unwrap();
                match host::fcntl(task, &mut table, tgid, a0, a1, a2) {
                    Ok(v) if v == files::BLOCK => Done::Block,
                    Ok(v) => Done::Value(v),
                    Err(_) => Done::Value(syscall::EINVAL),
                }
            }
            Call::Flock => {
                let shared = self.members[i].table.clone().unwrap();
                let table = shared.borrow();
                match files::flock(&table, a0, tgid, a1) {
                    v if v == files::BLOCK => Done::Block,
                    v => Done::Value(v),
                }
            }
            Call::Close => {
                let file = self.members[i].table().get(a0).map(|f| f.id);
                if let Some(id) = file {
                    files::drop_locks(tgid as u64, Some(id));
                }
                let m = &mut self.members[i];
                let shared = m.table.clone().unwrap();
                let mut table = shared.borrow_mut();
                match files::close_wait(&mut table, a0, &mut m.retry) {
                    v if v == files::BLOCK => Done::Block,
                    v => {
                        m.retry = None;
                        Done::Value(v)
                    }
                }
            }
            Call::Getpriority | Call::Setpriority if a1 != 0 && a1 as u32 != tgid && a0 == 0 => Done::Value(self.priority(i, call, a1 as u32, a2)),
            Call::SchedSetattr | Call::SchedGetattr if a0 as u32 as i32 > 0 && self.find(a0 as u32).is_some_and(|k| self.members[k].tgid == tgid) => {
                let k = self.find(a0 as u32).unwrap();
                let admin = super::admin::nice_admin(&self.members[i].state.admin, &self.members[i].table());
                let mut target = self.members[k].state.clone();
                let table = self.members[i].table.clone().unwrap();
                let task = self.members[i].task.as_mut().unwrap();
                let v = if matches!(call, Call::SchedSetattr) {
                    super::schedattr::set(task, &mut target, &table.borrow(), admin, a1, a2)
                } else {
                    super::schedattr::get(task, &target, a1, a2, a3)
                };
                self.members[k].state.admin = target.admin;
                self.members[k].state.nice = target.nice;
                if v == 0 && matches!(call, Call::SchedSetattr) {
                    self.note_rank(k);
                }
                Done::Value(v)
            }
            Call::SchedSetattr | Call::SchedGetattr if a0 != 0 => Done::Value(syscall::ESRCH),
            Call::SchedSetparam | Call::SchedSetscheduler | Call::SchedGetscheduler | Call::SchedGetparam | Call::SchedRrGetInterval
                if a0 as u32 as i32 > 0 && a0 as u32 != pid && self.find(a0 as u32).is_some() =>
            {
                let k = self.find(a0 as u32).unwrap();
                let admin = super::admin::nice_admin(&self.members[i].state.admin, &self.members[i].table());
                let mut target = self.members[k].state.admin.clone();
                let task = self.members[i].task.as_mut().unwrap();
                let v = super::admin::sched_on(task, &mut target, admin, call, a1, a2);
                self.members[k].state.admin = target;
                if v == 0 && matches!(call, Call::SchedSetparam | Call::SchedSetscheduler) {
                    self.note_rank(k);
                }
                Done::Value(v)
            }
            _ => {
                super::admin::set_caller(tgid, pid);
                let leader = self.find(tgid).map_or(0, |k| self.members[k].pending);
                super::event::set_pending(self.members[i].pending | leader);
                let m = &mut self.members[i];
                let shared = m.table.clone().unwrap();
                let mut table = shared.borrow_mut();
                table.retry_until = m.retry.take();
                let task = m.task.as_mut().unwrap();
                let ids = (table.uid(), table.gid());
                let all = (table.ruid, table.rgid, ids);
                let result = host::run_call(ctx, task, out, &mut m.state, &mut table, call);
                m.retry = table.retry_until.take();
                m.stirs = table.stirs.take();
                if ids != (table.uid(), table.gid()) {
                    m.debug.dumpable = false;
                }
                let moved = all != (table.ruid, table.rgid, (table.uid(), table.gid()));
                drop(table);
                if moved {
                    self.kick_all();
                }
                if matches!(call, Call::RtSigaction | Call::Umask) {
                    self.share_state(i);
                }
                let m = &mut self.members[i];
                let task = m.task.as_mut().unwrap();
                match result {
                    Ok(v) if v == files::BLOCK => Done::Block,
                    Ok(v) => {
                        if matches!(call, Call::Prctl) && a0 == 15 && pid == tgid {
                            let name = host::path_of(task, a1).unwrap_or_default();
                            process::rename(pid, &name);
                        } else if matches!(call, Call::Prctl) && a0 == 15 {
                            super::threads::rename(pid, &host::path_of(task, a1).unwrap_or_default());
                        }
                        if v == syscall::EPIPE && matches!(call, Call::Write | Call::Writev | Call::Pwrite64 | Call::Sendfile | Call::Splice | Call::Tee | Call::Vmsplice) {
                            raise(m, SIGPIPE);
                        }
                        // What a thread runs at is what it lends, so a change of
                        // its own class or nice value moves the table too: these
                        // are the calls that named the thread itself, which the
                        // guards above left to the general path.
                        if v == 0 && matches!(call, Call::Setpriority | Call::SchedSetscheduler | Call::SchedSetparam | Call::SchedSetattr) {
                            pi::note(m.pid, Self::standing(m));
                        }
                        Done::Value(v)
                    }
                    Err(_) if ctx.interrupted => {
                        ctx.interrupted = false;
                        self.signal_pgid(self.fg, SIGINT);
                        Done::Value(syscall::EINTR)
                    }
                    Err(_) if matches!(call, Call::Reboot) && ctx.action.is_some() => {
                        let all: Vec<u32> = self.members.iter().filter(|m| m.alive() && m.pid != pid).map(|m| m.pid).collect();
                        for p in all {
                            self.terminate(p, SIGKILL as i32);
                        }
                        self.terminate(pid, 0);
                        Done::Keep
                    }
                    Err(code) => {
                        self.terminate(pid, (code & 0xff) << 8);
                        Done::Keep
                    }
                }
            }
        }
    }

    fn priority(&mut self, i: usize, call: Call, who: u32, prio: u64) -> i64 {
        let Some(k) = self.members.iter().position(|m| m.pid == who && m.leader() && m.alive()) else {
            return match (process::exists(who), call) {
                (false, _) => syscall::ESRCH,
                (true, Call::Getpriority) => 20,
                (true, _) => 0,
            };
        };
        if matches!(call, Call::Getpriority) {
            return 20 - self.members[k].state.nice as i64;
        }
        let table = self.members[i].table.clone().unwrap();
        let t = table.borrow();
        let v = host::setpriority(&mut self.members[k].state, &t, 0, prio);
        if v == 0 {
            self.note_rank(k);
        }
        v
    }

    fn signalfd_read(&mut self, i: usize, fd: u64, buf: u64, len: u64) -> Done {
        let Some((mask, nonblock)) = super::event::signal_mask(&self.members[i].table(), fd) else { return Done::Value(syscall::EBADF) };
        if len < SIGINFO as u64 {
            return Done::Value(EINVAL);
        }
        let leader = self.find(self.members[i].tgid).unwrap_or(i);
        let mut got = 0;
        while got + SIGINFO as u64 <= len {
            let own = self.members[i].pending & mask;
            let k = if own != 0 { i } else { leader };
            let ready = self.members[k].pending & mask;
            if ready == 0 {
                break;
            }
            let sig = ready.trailing_zeros() + 1;
            let m = &mut self.members[k];
            m.pending &= !bit(sig);
            let info = m.take_info(sig);
            if !self.members[i].task.as_mut().unwrap().write(buf + got, &signalfd_info(sig, &info)) {
                return Done::Value(if got == 0 { EFAULT } else { got as i64 });
            }
            got += SIGINFO as u64;
        }
        match got {
            0 if nonblock => Done::Value(EAGAIN),
            0 => Done::Block,
            n => Done::Value(n as i64),
        }
    }

    fn sigtimedwait(&mut self, i: usize, set: u64, info: u64, timeout: u64, size: u64) -> Done {
        if size != 8 {
            return Done::Value(EINVAL);
        }
        let m = &mut self.members[i];
        let task = m.task.as_mut().unwrap();
        let Some(raw) = task.read(set, 8) else { return Done::Value(EFAULT) };
        let wanted = u64::from_le_bytes(raw[..8].try_into().unwrap()) & !(bit(SIGKILL) | bit(SIGSTOP));
        let ready = m.pending & wanted;
        if ready != 0 {
            let sig = ready.trailing_zeros() + 1;
            m.pending &= !bit(sig);
            m.retry = None;
            let got = m.take_info(sig);
            let task = m.task.as_mut().unwrap();
            if info != 0 && !task.write(info, &siginfo(sig, &got)) {
                return Done::Value(EFAULT);
            }
            return Done::Value(sig as i64);
        }
        let until = match m.retry.take() {
            Some(t) => t,
            None if timeout == 0 => NEVER,
            None => {
                let Some(spec) = task.read(timeout, syscall::TIMESPEC) else { return Done::Value(EFAULT) };
                let Some(us) = syscall::duration_us(&spec) else { return Done::Value(EINVAL) };
                timer::deadline_us(us)
            }
        };
        if timer::now() >= until {
            return Done::Value(EAGAIN);
        }
        m.retry = Some(until);
        Done::Block
    }

    fn sigsuspend(&mut self, i: usize, set: u64, size: u64) -> Done {
        if size != 8 {
            return Done::Value(EINVAL);
        }
        let m = &mut self.members[i];
        let Some(raw) = m.task.as_ref().unwrap().read(set, 8) else { return Done::Value(EFAULT) };
        let mask = u64::from_le_bytes(raw[..8].try_into().unwrap()) & !(bit(SIGKILL) | bit(SIGSTOP));
        if m.suspend.is_none() {
            m.suspend = Some(m.state.sigmask);
        }
        m.state.sigmask = mask.to_le_bytes();
        Done::Block
    }

    #[allow(clippy::too_many_arguments)]
    fn waitid(&mut self, i: usize, kind: u64, id: u64, info: u64, options: u64, rusage: u64) -> Done {
        if options & !(WNOHANG | WAIT_STOPPED | WAIT_EXITED | WAIT_CONTINUED | WAIT_NOWAIT | WAIT_FLAGS) != 0 || options & (WAIT_STOPPED | WAIT_EXITED | WAIT_CONTINUED) == 0 {
            return Done::Value(EINVAL);
        }
        let want = match kind {
            P_ALL => -1,
            P_PID if id as i32 > 0 => id as i32,
            P_PGID if id as i32 >= 0 => -(id as i32),
            // A descriptor is turned into the process it names before anything
            // is waited for, and a descriptor whose process is gone is answered
            // the same way a signal through it is: there is nobody left.
            P_PIDFD => match super::pidfd::pid_of(&self.members[i].table(), id) {
                Ok(pid) => pid as i32,
                Err(e) => return Done::Value(e),
            },
            _ => return Done::Value(EINVAL),
        };
        let found = match self.waitable(i, want, options) {
            None => return Done::Value(syscall::ECHILD),
            Some(None) if options & WNOHANG != 0 => {
                let task = self.members[i].task.as_mut().unwrap();
                return Done::Value(if info == 0 || task.write(info, &[0u8; SIGINFO]) { 0 } else { EFAULT });
            }
            Some(None) => return Done::Block,
            Some(Some(found)) => found,
        };
        let (child, status, dead) = found;
        let uid = process::list().iter().find(|p| p.pid == child).map_or(0, |p| p.uid);
        let report = self
            .trace_info(child, uid, status)
            .or_else(|| self.trace_info_across(child, uid, status))
            .unwrap_or_else(|| child_info(child, uid, status));
        let task = self.members[i].task.as_mut().unwrap();
        if info != 0 && !task.write(info, &report) {
            return Done::Value(EFAULT);
        }
        if rusage != 0 && !task.write(rusage, &[0u8; RUSAGE]) {
            return Done::Value(EFAULT);
        }
        if options & WAIT_NOWAIT == 0 {
            self.waited(i, child, dead);
        }
        Done::Value(0)
    }

    fn reapable(&mut self, i: usize) -> bool {
        let x = self.members[i].task.as_mut().unwrap().regs().x;
        let (want, options) = match syscall::call(x[8]) {
            Some(Call::Wait4) => (x[0] as i64 as i32, x[2] | WAIT_EXITED),
            Some(Call::Waitid) if x[0] == P_ALL => (-1, x[3]),
            Some(Call::Waitid) if x[0] == P_PID => (x[1] as i32, x[3]),
            Some(Call::Waitid) if x[0] == P_PIDFD => {
                let table = self.members[i].table();
                match super::pidfd::pid_of(&table, x[1]) {
                    Ok(pid) => (pid as i32, x[3]),
                    // Nothing to reap, and no reason to keep the process in the
                    // fast path for it: the wait will answer when it runs.
                    Err(_) => return false,
                }
            }
            Some(Call::Waitid) if x[0] == P_PGID => (-(x[1] as i32), x[3]),
            _ => return false,
        };
        matches!(self.waitable(i, want, options), Some(Some(_)))
    }

    fn waited(&mut self, i: usize, child: u32, dead: bool) {
        if self.find(child).is_none() {
            trace::took(self.members[i].tgid, child);
            return;
        }
        if self.find(child).is_some_and(|k| self.members[k].debug.trace.as_ref().is_some_and(|t| t.report)) {
            self.reap_waited(child);
        } else if dead {
            self.reap(child);
        } else if let Some(k) = self.find(child) {
            self.members[k].report = None;
        }
    }

    fn waitable(&self, i: usize, want: i32, options: u64) -> Option<Option<(u32, i32, bool)>> {
        let me = self.members[i].tgid;
        let my_pgid = self.members[i].pgid;
        let matches = |m: &Member| {
            m.ppid == me
                && m.leader()
                && m.pid != me
                && match want {
                    -1 => true,
                    0 => m.pgid == my_pgid,
                    p if p > 0 => m.pid == p as u32,
                    p => m.pgid == p.unsigned_abs(),
                }
        };
        if let Some((pid, status)) = self.trace_report(me, my_pgid, want) {
            return Some(Some((pid, status, false)));
        }
        let across = trace::waitable(me, my_pgid, want);
        if let Some(Some((pid, status))) = across {
            return Some(Some((pid, status, false)));
        }
        if !self.members.iter().any(matches) && !self.traces(me, my_pgid, want) && across.is_none() {
            return None;
        }
        let told = |m: &Member| match (m.alive(), m.report) {
            (false, _) => options & WAIT_EXITED != 0 && !m.debug.trace.as_ref().is_some_and(|t| t.unreported_exit()),
            (true, Some(CONTINUED)) => options & WAIT_CONTINUED != 0,
            (true, Some(_)) => options & WAIT_STOPPED != 0,
            (true, None) => false,
        };
        Some(self.members.iter().find(|m| matches(m) && told(m)).map(|m| (m.pid, m.status.or(m.report).unwrap_or(0), !m.alive())))
    }

    fn pty_job(&mut self, i: usize, fd: u64, request: u64, arg: u64) -> i64 {
        let Some(desc) = self.members[i].table().desc(fd) else { return syscall::EBADF };
        let d = desc.borrow();
        let files::Desc::Pty(p) = &*d else { return syscall::ENOTTY };
        let (m_sid, m_pgid, tgid) = (self.members[i].sid, self.members[i].pgid, self.members[i].tgid);
        let (fg, sid) = p.control();
        match request {
            TIOCSCTTY => {
                if m_sid != tgid || (sid != 0 && sid != m_sid && arg != 1) {
                    return syscall::EPERM;
                }
                p.set_control(Some(m_pgid), Some(m_sid));
                let n = p.number();
                drop(d);
                let mut t = self.members[i].table();
                t.ctty = Some(n);
                t.detached = false;
                0
            }
            TIOCNOTTY => {
                let n = p.number();
                drop(d);
                let mut t = self.members[i].table();
                if t.ctty != Some(n) {
                    return syscall::ENOTTY;
                }
                t.ctty = None;
                t.detached = true;
                0
            }
            TIOCGPGRP | TIOCGSID => {
                if sid == 0 {
                    return syscall::ENOTTY;
                }
                let v = if request == TIOCGPGRP { fg } else { sid };
                drop(d);
                let task = self.members[i].task.as_mut().unwrap();
                if task.write(arg, &v.to_le_bytes()) { 0 } else { EFAULT }
            }
            _ => {
                let task = self.members[i].task.as_ref().unwrap();
                let Some(raw) = task.read(arg, 4) else { return EFAULT };
                let pgid = u32::from_le_bytes(raw[..4].try_into().unwrap());
                if sid != 0 && sid != m_sid {
                    return syscall::ENOTTY;
                }
                if !self.members.iter().any(|m| m.alive() && m.pgid == pgid && m.sid == m_sid) {
                    return syscall::EPERM;
                }
                p.set_control(Some(pgid), None);
                0
            }
        }
    }

    fn job_ioctl(&mut self, i: usize, fd: u64, request: u64, arg: u64) -> i64 {
        if self.members[i].table().pty(fd).is_some() {
            return self.pty_job(i, fd, request, arg);
        }
        if !self.members[i].table().is_terminal(fd) {
            return syscall::ENOTTY;
        }
        if matches!(request, TIOCSCTTY | TIOCNOTTY) {
            let mut t = self.members[i].table();
            t.detached = request == TIOCNOTTY;
            t.ctty = None;
            return 0;
        }
        let sid = self.members[i].sid;
        let task = self.members[i].task.as_mut().unwrap();
        let value = match request {
            TIOCGPGRP => self.fg,
            TIOCGSID => sid,
            _ => {
                let Some(raw) = task.read(arg, 4) else { return EFAULT };
                let pgid = u32::from_le_bytes(raw[..4].try_into().unwrap());
                if !self.members.iter().any(|m| m.alive() && m.pgid == pgid) {
                    return syscall::EPERM;
                }
                self.fg = pgid;
                return 0;
            }
        };
        if task.write(arg, &value.to_le_bytes()) { 0 } else { EFAULT }
    }

    fn pick_id(&self, i: usize, pid: u32, f: impl Fn(&Member) -> u32) -> i64 {
        let at = if pid == 0 { Some(i) } else { self.find(pid) };
        match at {
            Some(k) => f(&self.members[k]) as i64,
            None => syscall::ESRCH,
        }
    }

    fn setpgid(&mut self, i: usize, pid: u32, pgid: u32) -> i64 {
        let me = self.members[i].tgid;
        let target = if pid == 0 { me } else { pid };
        let Some(k) = self.find(target) else { return syscall::ESRCH };
        let target = self.members[k].tgid;
        if target != me && self.members[k].ppid != me {
            return syscall::ESRCH;
        }
        let pgid = if pgid == 0 { target } else { pgid };
        if pgid != target && !self.members.iter().any(|m| m.pgid == pgid && m.sid == self.members[k].sid) {
            return syscall::EPERM;
        }
        for m in self.members.iter_mut().filter(|m| m.tgid == target) {
            m.pgid = pgid;
        }
        process::set_group(target, pgid, self.members[k].sid);
        0
    }

    fn tkill(&mut self, from: (u32, u32), tgid: Option<u32>, tid: u32, sig: u64) -> i64 {
        if sig > NSIG as u64 {
            return EINVAL;
        }
        let Some(k) = self.find(tid).filter(|&k| self.members[k].running() && tgid.is_none_or(|g| self.members[k].tgid == g)) else {
            return syscall::ESRCH;
        };
        if sig != 0 {
            let tgid = self.members[k].tgid;
            self.sent(tgid, sig as u32);
            raise_info(&mut self.members[k], sig as u32, Info { code: SI_TKILL, pid: from.0, uid: from.1, ..Info::default() });
        }
        0
    }

    fn kill(&mut self, i: usize, pid: i32, sig: u64) -> i64 {
        if sig > NSIG as u64 {
            return EINVAL;
        }
        let me = self.members[i].tgid;
        let pgid = self.members[i].pgid;
        let (uid, ruid) = {
            let t = self.members[i].table();
            (t.uid(), t.ruid)
        };
        let hits = |p: u32, g: u32| match pid {
            q if q > 0 => p == q as u32,
            0 => g == pgid,
            -1 => p != me,
            q => g == q.unsigned_abs(),
        };
        let local: Vec<u32> = self.members.iter().filter(|m| m.leader() && m.alive() && hits(m.pid, m.pgid)).map(|m| m.pid).collect();
        let mut found = !local.is_empty() || self.members.iter().any(|m| m.leader() && m.pid != me && hits(m.pid, m.pgid));
        let mut denied = false;
        if sig != 0 {
            let info = Info { code: SI_USER, pid: me, uid: ruid, ..Info::default() };
            for t in local {
                self.signal_info(t, sig as u32, info);
            }
        }
        let mut posted = false;
        for p in process::list() {
            if p.pid <= 1 || p.kind == Kind::Kernel || self.find(p.pid).is_some() || !hits(p.pid, p.pgid) {
                continue;
            }
            // The one rule for signalling rights, shared with pkill, killall and the
            // window-signal queue: the kernel is never signalled, a user without root
            // reaches only their own processes.
            if process::may_signal(uid, ruid, &p).is_err() {
                denied = true;
                continue;
            }
            found = true;
            if sig == 0 || p.zombie {
                continue;
            }
            if p.kind == Kind::Window {
                let name = self.members[i].name.clone();
                super::procfs::signal(&name, uid, ruid, p.pid as i64, sig as i64);
            } else {
                posted |= process::post(p.pid, sig as u32, me, ruid);
            }
        }
        if posted {
            files::wake();
        }
        match (found, denied) {
            (true, _) => 0,
            (false, true) => syscall::EPERM,
            (false, false) => syscall::ESRCH,
        }
    }

    fn queue(&mut self, i: usize, pid: i32, sig: u64, at: u64) -> i64 {
        let Some(data) = self.members[i].task.as_mut().unwrap().read(at, 32) else { return syscall::EFAULT };
        let value = u64::from_le_bytes(data[24..32].try_into().unwrap());
        if pid <= 0 || sig == 0 || sig > NSIG as u64 || !self.members.iter().any(|m| m.leader() && m.alive() && m.pid == pid as u32) {
            return self.kill(i, pid, sig);
        }
        if sig as u32 >= SIGRTMIN && self.members.iter().any(|m| m.tgid == pid as u32 && m.info.len() >= QUEUED_MAX) {
            return syscall::EAGAIN;
        }
        let info = Info { code: SI_QUEUE, pid: self.members[i].tgid, uid: self.members[i].table().ruid, value, ..Info::default() };
        self.signal_info(pid as u32, sig as u32, info);
        0
    }

    fn pipe2(&mut self, i: usize, at: u64, flags: u64) -> i64 {
        if flags & !(files::O_CLOEXEC | files::O_NONBLOCK) != 0 {
            return EINVAL;
        }
        let m = &mut self.members[i];
        let mut table = m.table.as_ref().unwrap().borrow_mut();
        let (r, w) = match table.pipe(flags & files::O_NONBLOCK != 0, flags & files::O_CLOEXEC != 0) {
            Ok(v) => v,
            Err(e) => return e,
        };
        let mut b = [0u8; 8];
        b[..4].copy_from_slice(&(r as i32).to_le_bytes());
        b[4..].copy_from_slice(&(w as i32).to_le_bytes());
        if !m.task.as_mut().unwrap().write(at, &b) {
            table.clear(r);
            table.clear(w);
            return EFAULT;
        }
        0
    }

    fn clone_member(&mut self, i: usize, flags: u64, stack: u64, ptid: u64, tls: u64, ctid: u64) -> i64 {
        let thread = flags & CLONE_THREAD != 0;
        if thread && (flags & CLONE_VM == 0 || flags & CLONE_SIGHAND == 0 || stack == 0) {
            return EINVAL;
        }
        if !thread && (flags & CLONE_SIGHAND != 0 || (flags & CLONE_VM != 0 && flags & CLONE_VFORK == 0)) {
            return syscall::ENOSYS;
        }
        if self.members.len() >= MEMBERS_MAX || !self.members[i].table().may_fork() {
            return syscall::EAGAIN;
        }
        let began = timer::now();
        let parent = &mut self.members[i];
        let source = parent.task.as_ref().unwrap();
        let mut child = if thread {
            source.thread(stack)
        } else if flags & CLONE_VM != 0 {
            source.borrowed(stack)
        } else {
            match source.fork(stack) {
                Ok(t) => t,
                Err(_) => return syscall::ENOMEM,
            }
        };
        let copied = timer::now();
        let uid = parent.table().uid();
        let pid = if thread {
            process::next_id()
        } else {
            let pid = process::start(parent.tgid, uid, host::comm(&parent.name), Kind::App);
            // A fork carries its parent's command line until an execve replaces it.
            process::copy_args(parent.tgid, pid);
            pid
        };
        if thread {
            super::threads::add(pid, parent.tgid, host::comm(&parent.name));
        }
        if flags & CLONE_SETTLS != 0 {
            child.set_tls(tls);
        }
        let id = pid.to_le_bytes();
        if flags & CLONE_PARENT_SETTID != 0 {
            parent.task.as_mut().unwrap().write(ptid, &id);
            if !thread {
                child.write(ptid, &id);
            }
        }
        if flags & CLONE_CHILD_SETTID != 0 {
            child.write(ctid, &id);
        }
        if flags & CLONE_CHILD_CLEARTID != 0 {
            child.set_tid_address(ctid);
        }
        let named = timer::now();
        let table = if thread && flags & CLONE_FILES != 0 {
            parent.table.clone()
        } else {
            Some(Rc::new(RefCell::new(parent.table().fork())))
        };
        let tabled = timer::now();
        let mut member = Member {
            pid,
            tgid: if thread { parent.tgid } else { pid },
            ppid: if thread { parent.ppid } else { parent.tgid },
            pgid: parent.pgid,
            sid: parent.sid,
            name: parent.name.clone(),
            task: Some(Box::new(child)),
            table,
            retry: None,
            rewound: None,
            handed: false,
            wanted: 0,
            reposted: false,
            stirs: None,
            state: parent.state.clone(),
            status: None,
            park: Park::Run,
            pending: 0,
            suspend: None,
            info: Vec::new(),
            on_core: None,
            landed: false,
            away: false,
            usage: Usage::new(),
            shell: None,
            timers: Timers::default(),
            debug: parent.debug.inherit(),
            stopped: false,
            report: None,
            fast: Fast::new(),
            pi_wait: false,
            kicked: false,
            stamp: 0,
            queued: false,
            touched: false,
        };
        member.state.admin.fork();
        if thread && flags & CLONE_VFORK == 0 {
            member.state.alt = Default::default();
        }
        member.state.pdeathsig = 0;
        super::seccomp::inherit(pid, &member.state.seccomp);
        if !thread {
            process::set_group(pid, member.pgid, member.sid);
        }
        if flags & CLONE_VFORK != 0 {
            parent.park = Park::Vfork(pid);
        }
        self.q.reset();
        self.members.push(member);
        self.changed = true;
        self.trace_clone(i, pid, flags);
        let at = if thread { 0 } else if flags & CLONE_VM != 0 { 10 } else { 5 };
        let now = timer::now();
        for (k, v) in [1, copied - began, named - copied, tabled - named, now - tabled].into_iter().enumerate() {
            CLONE_TIME[at + k].fetch_add(v, core::sync::atomic::Ordering::Relaxed);
        }
        pid as i64
    }

    fn strings(task: &Task, at: u64, total: &mut usize) -> Result<Vec<String>, i64> {
        let mut out = Vec::new();
        if at == 0 {
            return Ok(out);
        }
        for k in 0..=ARGS_MAX {
            if k == ARGS_MAX {
                return Err(E2BIG);
            }
            let raw = task.read(at + 8 * k as u64, 8).ok_or(EFAULT)?;
            let p = u64::from_le_bytes(raw[..8].try_into().unwrap());
            if p == 0 {
                break;
            }
            let s = read_cstr(task, p, ARG_BYTES.saturating_sub(*total)).ok_or(EFAULT)?;
            *total += s.len() + 1;
            if *total > ARG_BYTES {
                return Err(E2BIG);
            }
            out.push(s);
        }
        Ok(out)
    }

    fn execve(&mut self, ctx: &mut Ctx, i: usize, path_at: u64, argv_at: u64, envp_at: u64) -> Done {
        let m = &mut self.members[i];
        let task = m.task.as_ref().unwrap();
        let Some(path) = super::compat::path_of(task, path_at) else { return Done::Value(EFAULT) };
        let table = m.table();
        let mut total = 0;
        let argv = match Self::strings(task, argv_at, &mut total) {
            Ok(v) => v,
            Err(e) => return Done::Value(e),
        };
        let env = match Self::strings(task, envp_at, &mut total) {
            Ok(v) => v,
            Err(e) => return Done::Value(e),
        };

        // A program started from another program by name reaches us as /bin/NAME, because that is
        // where PATH points and /bin holds a zero-byte stub for every shell command and nothing for
        // anything else: a stub is not a program and the rest is not there, so the answer was EACCES
        // and gzip was out of reach of any app that forks it. The table the shell consults for a bare
        // name - /Packages, then /Applications, then /usr/bin from the devtools archive - is consulted
        // here too, so an installed app can be reached from another installed app. `sh` and `zsh` are
        // zsh from /usr/bin when it is there and the built-in shell when it is not. The windowed
        // engine resolves through this same function, so a program forked from an app answers the
        // way a program forked from the terminal does.
        let caller = m.name.clone();
        let tgid = m.tgid;
        let shell = |full: &str, argv: &[String]| shell_job(tgid, full, argv);
        let res = match super::exe::resolve(ctx, &table, &path, &argv, &shell) {
            super::exe::Outcome::Shell { once } => {
                if table.permissions & app::PERM_SHELL == 0 || m.state.seccomp.on() {
                    return Done::Value(syscall::EACCES);
                }
                drop(table);
                let login = host::comm(m.name.rsplit('/').next().unwrap_or(&m.name)) == "dropbear";
                return self.become_shell(ctx, i, once, (&path, &argv), &env, login);
            }
            super::exe::Outcome::Rejected(super::exe::Rejection::NoAccess { path: p, from }) => {
                match from {
                    Some(f) => println!("exec: {p} (resolved from {f}) is outside what {caller} may see"),
                    None => println!("exec: {p} is outside what {caller} may see"),
                }
                return Done::Value(syscall::EACCES);
            }
            super::exe::Outcome::Rejected(super::exe::Rejection::NoExec(e)) => return Done::Value(e),
            super::exe::Outcome::Rejected(super::exe::Rejection::Unreadable { errno, path: p, detail }) => {
                if let Some(why) = detail {
                    println!("exec: {p}: cannot read the program ({why})");
                }
                return Done::Value(errno);
            }
            super::exe::Outcome::Rejected(super::exe::Rejection::Pkg { real, why }) => {
                println!("exec: {real}: {why}");
                if let Some(err) = table.desc(2) {
                    let _ = files::put_output(&err, alloc::format!("{real}: {why}\n").as_bytes());
                }
                return Done::Value(syscall::EACCES);
            }
            super::exe::Outcome::Rejected(super::exe::Rejection::NoInterpreter) => return Done::Value(ENOEXEC),
            super::exe::Outcome::Resolved(res) => res,
        };
        let full = res.program;
        let file = res.file;
        let real = res.real;
        let argv = res.argv;
        let path = res.path;
        let parsed = match app::open_program(&file, app::PERM_PROGRAM, &real) {
            Ok(a) => a,
            Err(_) => return Done::Value(ENOEXEC),
        };
        if parsed.permissions & app::PERM_WINDOW != 0 {
            if table.permissions & app::PERM_SHELL == 0 || !super::unavail::desktop_active() || m.state.seccomp.on() {
                return Done::Value(syscall::EACCES);
            }
            drop(table);
            return self.become_shell(ctx, i, Some(quoted(&quote(&full), &argv)), (&real, &argv), &env, false);
        }
        let (uid, gid) = (table.uid(), table.gid());
        let mut random = [0u8; 16];
        calls::getrandom(&mut random);
        let secure = app::set_id(&real) || uid != table.ruid || gid != table.rgid;
        let start = Start { argv: &argv, env: &env, path: &path, uid, gid, secure };
        let mut fresh = match Task::load(&parsed, &file, &start, random, host::memory_limit(ctx)) {
            Ok(t) => t,
            Err(_) => return Done::Value(syscall::ENOMEM),
        };
        if real.starts_with("/System/") {
            fresh.page_out_last();
        }
        let exe = app::program_path(&real, &argv, &table.cwd);
        // The window-server role: a system program running as root out of
        // CoreServices, not sealed by seccomp. The Wyse grants it like the
        // Pi boards since launchd arrived there.
        let server = crate::winserver::granted(table.permissions & app::PERM_SYSTEM != 0, &real, table.uid()) && !m.state.seccomp.nnp;
        // The screen-sharing role: its own grant, checked the same way.
        let sharing = crate::winserver::vnc::granted(table.permissions & app::PERM_SYSTEM != 0, &real, table.uid()) && !m.state.seccomp.nnp;
        drop(table);
        let (pid, tgid) = (m.pid, m.tgid);
        let former = pid;
        self.drop_threads(tgid, pid);
        let i = self.become_leader(pid);
        let m = &mut self.members[i];
        super::seccomp::publish(m.pid, &m.state.seccomp);
        if let Some(t) = &m.task {
            fresh.set_affinity(t.affinity());
        }
        m.task = Some(Box::new(fresh));
        let own = m.table().fork();
        m.table = Some(Rc::new(RefCell::new(own)));
        let shell = m.table().permissions & app::PERM_SHELL != 0 && !m.state.seccomp.nnp;
        m.table().exec(parsed.permissions);
        if shell {
            m.table().permissions = parsed.permissions;
        }
        if server {
            m.table().permissions |= app::PERM_SERVER;
        }
        if sharing {
            m.table().permissions |= app::PERM_VNC;
        }
        m.table().exe = exe;
        m.table().limit(m.task.as_ref().unwrap());
        self.changed = true;
        let m = &mut self.members[i];
        m.state.sigactions.retain(|(_, a)| word(a, 0) == SIG_IGN);
        m.state.alt = Default::default();
        m.state.admin.exec();
        m.name = String::from(real.rsplit('/').next().unwrap_or(&real));
        m.away = false;
        let pid = m.pid;
        process::rename(pid, host::comm(&m.name.clone()));
        let argv_refs: Vec<&str> = argv.iter().map(|s| s.as_str()).collect();
        process::set_args(pid, &argv_refs);
        self.release_vfork(pid);
        self.trace_exec(i, former, secure);
        Done::Keep
    }

    fn become_leader(&mut self, pid: u32) -> usize {
        let i = self.find(pid).unwrap();
        let tgid = self.members[i].tgid;
        if pid == tgid {
            return i;
        }
        self.q.reset();
        let me = self.members.remove(i);
        Self::trace_dropped(&me);
        super::threads::forget(me.pid);
        self.changed = true;
        let l = self.find(tgid).unwrap();
        let leader = &mut self.members[l];
        leader.task = me.task;
        leader.table = me.table;
        leader.state = me.state;
        leader.pending |= me.pending;
        leader.info.extend(me.info);
        futex::finish(leader.fast.sleeper());
        leader.park = Park::Run;
        leader.retry = None;
        // A call it came back with belonged to the old program.
        leader.landed = false;
        l
    }

    fn wait4(&mut self, i: usize, pid: u64, status_at: u64, options: u64, rusage: u64) -> Done {
        if options & !WAIT_FLAGS != 0 {
            return Done::Value(EINVAL);
        }
        let Some(found) = self.waitable(i, pid as i64 as i32, options | WAIT_EXITED) else { return Done::Value(syscall::ECHILD) };
        let Some((child, status, dead)) = found else {
            return if options & WNOHANG != 0 { Done::Value(0) } else { Done::Block };
        };
        let task = self.members[i].task.as_mut().unwrap();
        if status_at != 0 && !task.write(status_at, &status.to_le_bytes()) {
            return Done::Value(EFAULT);
        }
        if rusage != 0 && !task.write(rusage, &[0u8; RUSAGE]) {
            return Done::Value(EFAULT);
        }
        self.waited(i, child, dead);
        Done::Value(child as i64)
    }
}

/// When a background program wants its turn. A command in the foreground of the console runs the
/// loop that gives it.
fn services_wake() -> u64 {
    super::service::next_wake().unwrap_or(NEVER)
}

fn shell_job(pid: u32, full: &str, argv: &[String]) -> Option<Option<String>> {
    if full == "/bin/sh" {
        return Some(super::script::invocation(pid, argv));
    }
    let missing = || vfs::with(|fs| fs.resolve(vfs::ROOT, full).is_err()).unwrap_or(true);
    let name = full.strip_prefix("/bin/").or_else(|| full.strip_prefix("/usr/bin/").filter(|_| missing()))?;
    if name.contains('/') || !commands::names().any(|n| n == name) {
        return None;
    }
    Some(Some(quoted(name, argv)))
}

fn quoted(name: &str, argv: &[String]) -> String {
    let mut line = String::from(name);
    for a in argv.iter().skip(1) {
        line.push(' ');
        line.push_str(&quote(a));
    }
    line
}

fn quote(word: &str) -> String {
    alloc::format!("'{}'", word.replace('\'', "'\\''"))
}

fn raise_info(m: &mut Member, sig: u32, info: Info) {
    let before = m.pending & bit(sig) != 0;
    if !raise(m, sig) {
        return;
    }
    if !before {
        m.info.retain(|(s, _)| *s != sig);
    }
    // A timer has one signal waiting at most; it counts the rest as its overrun.
    let again = info.code == SI_TIMER && m.info.iter().any(|(s, i)| *s == sig && i.code == SI_TIMER && i.pid == info.pid);
    if !before || (sig >= SIGRTMIN && !again && m.info.len() < QUEUED_MAX) {
        m.info.push((sig, info));
    }
}

/// Make a signal pending; false when the process ignores it.
fn raise(m: &mut Member, sig: u32) -> bool {
    if !m.alive() {
        return false;
    }
    let handler = word(&m.action(sig), 0);
    let ignored = sig != SIGKILL && m.debug.trace.is_none() && m.blocked() & bit(sig) == 0 && (handler == SIG_IGN || (handler == SIG_DFL && ignored_by_default(sig) && !stops(sig)));
    if !ignored {
        if m.pending & bit(sig) == 0 {
            files::wake();
        }
        m.pending |= bit(sig);
        touch(m);
        if let Some(core) = m.on_core {
            smp::kick(core);
        }
    }
    if sig == SIGKILL && m.park == Park::Traced {
        m.park = Park::Run;
        touch(m);
    }
    !ignored
}

fn read_cstr(task: &Task, mut at: u64, max: usize) -> Option<String> {
    let mut raw = Vec::new();
    loop {
        let room = (PAGE - at % PAGE).min(256);
        let chunk = task.read(at, room)?;
        if let Some(end) = chunk.iter().position(|&b| b == 0) {
            raw.extend_from_slice(&chunk[..end]);
            break;
        }
        raw.extend_from_slice(&chunk);
        if raw.len() > max {
            return None;
        }
        at += room;
    }
    String::from_utf8(raw).ok()
}

