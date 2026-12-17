use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::{app, bit, cld, files, raise, raise_info, siginfo, touch, word, Ctx, Done, Group, Info, Out, Park, NSIG, SIGCHLD, SIGINFO, SIGKILL, SIGSTOP, SIG_IGN, SI_KERNEL, SI_USER};
use crate::process;
use crate::smp;
use crate::sync::SpinLock;
use crate::syscall::{EFAULT, EINVAL, EIO, EPERM, ESRCH};
#[cfg(target_arch = "x86_64")]
use crate::user_regs;

mod across;
pub(in super::super) use across::calls_waiting;
pub(super) use across::{drop_call, took, tracer_gone, waitable, withdraw};

const PTRACE_TRACEME: u64 = 0;
const PTRACE_PEEKTEXT: u64 = 1;
const PTRACE_PEEKDATA: u64 = 2;
#[cfg(target_arch = "x86_64")]
const PTRACE_PEEKUSER: u64 = 3;
const PTRACE_POKETEXT: u64 = 4;
const PTRACE_POKEDATA: u64 = 5;
#[cfg(target_arch = "x86_64")]
const PTRACE_POKEUSER: u64 = 6;
const PTRACE_CONT: u64 = 7;
const PTRACE_KILL: u64 = 8;
const PTRACE_SINGLESTEP: u64 = 9;
// The x86_64 forms a debugger uses: the raw user_regs_struct and the raw
// FXSAVE image at the data pointer, and a word of the user area at addr
// (PEEKUSER and POKEUSER reach the FS and GS bases there, and the debug
// registers at X86_DEBUGREG).
#[cfg(target_arch = "x86_64")]
const X86_DEBUGREG: u64 = 848;
#[cfg(target_arch = "x86_64")]
const PTRACE_GETREGS: u64 = 12;
#[cfg(target_arch = "x86_64")]
const PTRACE_SETREGS: u64 = 13;
#[cfg(target_arch = "x86_64")]
const PTRACE_GETFPREGS: u64 = 14;
#[cfg(target_arch = "x86_64")]
const PTRACE_SETFPREGS: u64 = 15;
const PTRACE_ATTACH: u64 = 16;
const PTRACE_DETACH: u64 = 17;
const PTRACE_SYSCALL: u64 = 24;
const PTRACE_SETOPTIONS: u64 = 0x4200;
const PTRACE_GETEVENTMSG: u64 = 0x4201;
const PTRACE_GETSIGINFO: u64 = 0x4202;
const PTRACE_SETSIGINFO: u64 = 0x4203;
const PTRACE_GETREGSET: u64 = 0x4204;
const PTRACE_SETREGSET: u64 = 0x4205;
const PTRACE_SEIZE: u64 = 0x4206;
const PTRACE_INTERRUPT: u64 = 0x4207;
const PTRACE_GETSIGMASK: u64 = 0x420a;
const PTRACE_SETSIGMASK: u64 = 0x420b;

const O_TRACESYSGOOD: u64 = 1;
const O_TRACEFORK: u64 = 2;
const O_TRACEVFORK: u64 = 4;
const O_TRACECLONE: u64 = 8;
const O_TRACEEXEC: u64 = 0x10;
const O_TRACEVFORKDONE: u64 = 0x20;
const O_TRACEEXIT: u64 = 0x40;
const O_EXITKILL: u64 = 0x10_0000;
const O_ALL: u64 = 0xff | O_EXITKILL;

const EVENT_FORK: u32 = 1;
const EVENT_VFORK: u32 = 2;
const EVENT_CLONE: u32 = 3;
const EVENT_EXEC: u32 = 4;
const EVENT_VFORK_DONE: u32 = 5;
const EVENT_EXIT: u32 = 6;
const EVENT_STOP: u32 = 128;

const NT_PRSTATUS: u64 = 1;
const NT_FPREGSET: u64 = 2;
#[cfg(target_arch = "aarch64")]
const NT_ARM_TLS: u64 = 0x401;
#[cfg(target_arch = "aarch64")]
const NT_ARM_HW_BREAK: u64 = 0x402;
#[cfg(target_arch = "aarch64")]
const NT_ARM_HW_WATCH: u64 = 0x403;
#[cfg(target_arch = "aarch64")]
const NT_ARM_SYSTEM_CALL: u64 = 0x404;
#[cfg(target_arch = "aarch64")]
const DEBUG_ARCH_V8: u32 = 6;
#[cfg(target_arch = "aarch64")]
const HW_DEBUG: usize = 8 + 16 * 16;
/// The length, in bytes, of the instruction an entered-syscall stop rewinds
/// over when it is resumed: 4 for arm64 `svc`, 2 for x86 `syscall`.
#[cfg(target_arch = "aarch64")]
const SVC_LEN: u64 = 4;
#[cfg(target_arch = "x86_64")]
const SVC_LEN: u64 = 2;

/// The user-visible answer register of a syscall, per architecture. The x86-64
/// SYSCALL entry rewrites the frame to the arm64 view: the number and the
/// answer both sit in `x[8]` (RAX), the arguments in `x[0..5]`. On arm64 the
/// answer sits in `x[0]`. The restart bookkeeping keeps the answer a traced
/// program sees in the right slot on both, so it is named here once instead of
/// scattering cfgs across the file.
#[cfg(target_arch = "aarch64")]
fn answer_reg(x: &mut [u64; 31]) -> &mut u64 {
    &mut x[0]
}
#[cfg(target_arch = "x86_64")]
fn answer_reg(x: &mut [u64; 31]) -> &mut u64 {
    &mut x[8]
}

pub(super) const SIGTRAP: u32 = 5;
#[cfg(target_arch = "aarch64")]
const TRAP_BRKPT: i32 = 1;
const TRAP_TRACE: i32 = 2;
const CLD_TRAPPED: i32 = 4;
const ERESTARTSYS: i64 = -512;
const EC_SOFTWARE_STEP: u64 = 0x32;
const EC_BRK: u64 = 0x3c;
// The SPSR single-step bit (the kernel's TF), the shared code's bit 21.
#[cfg(target_arch = "x86_64")]
const SS_BIT: u64 = 1 << 21;
const NZCV: u64 = 0xf << 28;
const PR_GET_DUMPABLE: u64 = 3;
const PR_SET_DUMPABLE: u64 = 4;
const CLONE_THREAD: u64 = 0x10000;
const CLONE_VFORK: u64 = 0x4000;
const SIGNAL_MASK: u64 = 0xff;

static AUXV: SpinLock<Vec<(u32, Vec<u8>)>> = SpinLock::new(Vec::new());
static LIMITS: SpinLock<Vec<(u32, u64)>> = SpinLock::new(Vec::new());

pub fn auxv(pid: u32) -> Option<Vec<u8>> {
    AUXV.lock().iter().find(|(p, _)| *p == pid).map(|(_, a)| a.clone())
}

fn publish(pid: u32, data: Vec<u8>) {
    let mut t = AUXV.lock();
    t.retain(|(p, _)| *p != pid && process::exists(*p));
    t.push((pid, data));
}

fn session_limit(session: u32) -> u64 {
    LIMITS.lock().iter().find(|(s, _)| *s == session).map_or(0, |(_, l)| *l)
}

pub fn ulimit(ctx: &mut Ctx, a: &[String], _: Option<&[u8]>, out: &mut Out) -> i32 {
    let show = |l: u64| if l == u64::MAX { String::from("unlimited") } else { format!("{}", l / 512) };
    let core = session_limit(ctx.pid);
    let text = match a.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        [] | ["-c"] => format!("{}\n", show(core)),
        ["-a"] => format!("core file size (blocks, -c) {}\nopen files (-n) {}\nstack size (kbytes, -s) {}\n", show(core), files::FD_MAX, 8192),
        ["-n"] => format!("{}\n", files::FD_MAX),
        ["-s"] => String::from("8192\n"),
        ["-c", value] => {
            let limit = match *value {
                "unlimited" => u64::MAX,
                v => match v.parse::<u64>() {
                    Ok(n) => n.saturating_mul(512),
                    Err(_) => {
                        ctx.emit(out, format!("ulimit: {v}: not a number\n").as_bytes());
                        return 1;
                    }
                },
            };
            let mut t = LIMITS.lock();
            t.retain(|(s, _)| *s != ctx.pid && process::exists(*s));
            t.push((ctx.pid, limit));
            return 0;
        }
        _ => {
            ctx.emit(out, b"usage: ulimit [-a] [-c [N|unlimited]] [-n] [-s]\n");
            return 2;
        }
    };
    ctx.emit(out, text.as_bytes());
    0
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Cont,
    Syscall,
    Step,
}

pub(super) struct Debug {
    pub(super) trace: Option<Box<Traced>>,
    pub(super) dumpable: bool,
    pub(super) core_limit: u64,
    /// The call this thread has left with another group (`across`), 0 for none.
    pub(super) call: u64,
}

impl Debug {
    pub(super) fn new(session: u32) -> Self {
        Self { trace: None, dumpable: true, core_limit: session_limit(session), call: 0 }
    }

    /// A tracer wants the thread stopped as soon as it is back from its core.
    pub(super) fn halting(&self) -> bool {
        self.trace.as_ref().is_some_and(|t| t.halt.is_some())
    }

    pub(super) fn inherit(&self) -> Self {
        Self { trace: None, dumpable: self.dumpable, core_limit: self.core_limit, call: 0 }
    }
}

pub(super) struct Traced {
    tracer: u32,
    options: u64,
    seized: bool,
    mode: Mode,
    status: i32,
    pub(super) report: bool,
    exited: bool,
    signal: bool,
    fault: bool,
    sig: u32,
    info: Info,
    msg: u64,
    resume: Park,
    entered: bool,
    in_syscall: bool,
    restart: Option<u64>,
    passed: u32,
    /// The tracer is in another group and hears of this one through `across`.
    foreign: bool,
    halt: Option<(i32, u32, bool)>,
    leaving: Option<i32>,
    left: bool,
}

impl Traced {
    fn new(tracer: u32, options: u64, seized: bool) -> Box<Self> {
        Box::new(Self {
            tracer,
            options,
            seized,
            mode: Mode::Cont,
            status: 0,
            report: false,
            exited: false,
            signal: false,
            fault: false,
            sig: 0,
            info: Info::default(),
            msg: 0,
            resume: Park::Run,
            entered: false,
            in_syscall: false,
            restart: None,
            passed: 0,
            foreign: false,
            halt: None,
            leaving: None,
            left: false,
        })
    }

    pub(super) fn unreported_exit(&self) -> bool {
        self.exited && self.report
    }
}

fn wanted(m: &super::Member, my_pgid: u32, want: i32) -> bool {
    match want {
        -1 => true,
        0 => m.pgid == my_pgid,
        p if p > 0 => m.pid == p as u32,
        p => m.pgid == p.unsigned_abs(),
    }
}

fn stopped(sig: u32) -> i32 {
    ((sig as i32) << 8) | 0x7f
}

fn event(ev: u32, sig: u32) -> i32 {
    stopped(sig | (ev << 8))
}

/// Who asks to trace.
#[derive(Clone, Copy)]
struct Who {
    uid: u32,
    gid: u32,
    permissions: u32,
}

impl Who {
    fn of(t: &files::Table) -> Self {
        Self { uid: t.uid(), gid: t.gid(), permissions: t.permissions }
    }
}

/// A tracer can make its tracee do anything, so it has to be allowed everything the tracee is.
/// A program with `shell` starts others with what their bundles ask for, so it holds all that a
/// bundle can ask for. What the system grants, and a seal, it has to have itself.
fn covers(mine: u32, theirs: u32) -> bool {
    let held = if mine & app::PERM_SHELL != 0 { mine | !(app::PERM_SYSTEM | app::PERM_SERVER) } else { mine };
    (mine & app::PERM_SEALED == 0 || theirs & app::PERM_SEALED != 0) && theirs & !(held | app::PERM_SEALED) == 0
}

/// The tracer's end of a request: a member of this group, whose memory is at hand, or one of
/// another group, which sent the bytes along (`given`), said how much it can take (`want`) and
/// gets its answer in `out`.
enum Peer {
    Member(usize),
    Across { given: Vec<u8>, want: u64, out: Vec<u8> },
}

impl Group {
    fn trace_stop(&mut self, k: usize, status: i32, sig: u32, info: Info, signal: bool) {
        let m = &mut self.members[k];
        let Some(t) = m.debug.trace.as_mut() else { return };
        if m.park != Park::Traced {
            t.resume = m.park;
        }
        m.park = Park::Traced;
        t.status = status;
        t.sig = sig;
        t.info = info;
        t.signal = signal;
        t.fault = false;
        t.report = true;
        t.halt = None;
        let (pid, tgid, tracer) = (m.pid, m.tgid, t.tracer);
        let uid = m.table.as_ref().map_or(0, |t| t.borrow().ruid);
        if let Some(task) = &m.task {
            publish(tgid, task.auxv());
        }
        if t.foreign {
            across::tell(pid, uid, status, false);
            return;
        }
        self.signal_info(tracer, SIGCHLD, Info { code: CLD_TRAPPED, pid, uid, status: sig as i32, ..Info::default() });
        files::wake();
    }

    fn syscall_stop(&mut self, i: usize) {
        let good = self.members[i].debug.trace.as_ref().is_some_and(|t| t.options & O_TRACESYSGOOD != 0);
        let sig = SIGTRAP | if good { 0x80 } else { 0 };
        self.trace_stop(i, stopped(sig), SIGTRAP, Info { code: SI_KERNEL, ..Info::default() }, false);
    }

    fn halt(&mut self, k: usize, status: i32, sig: u32, signal: bool) {
        let m = &mut self.members[k];
        let Some(t) = m.debug.trace.as_mut() else { return };
        if m.park == Park::Traced || m.park == Park::Gone {
            return;
        }
        // A thread whose trap is still to be looked at may go to sleep in it, and that would undo
        // the stop: it stops when `after` is through with it, like one that is on its core.
        if m.on_core.is_some() || m.landed {
            t.halt = Some((status, sig, signal));
            if let Some(core) = m.on_core {
                smp::kick(core);
            }
            return;
        }
        let info = Info { code: SI_USER, pid: t.tracer, ..Info::default() };
        self.trace_stop(k, status, sig, info, signal);
    }

    pub(super) fn trace_settle(&mut self, i: usize) {
        let m = &mut self.members[i];
        let ready = m.alive() && m.on_core.is_none() && m.park != Park::Traced;
        let Some(t) = m.debug.trace.as_mut() else { return };
        let Some((status, sig, signal)) = t.halt.take() else { return };
        if ready {
            let info = Info { code: SI_USER, pid: t.tracer, ..Info::default() };
            self.trace_stop(i, status, sig, info, signal);
        }
    }

    pub(super) fn trace_entry(&mut self, i: usize) -> bool {
        let m = &mut self.members[i];
        let Some(t) = m.debug.trace.as_mut() else { return false };
        if t.entered {
            t.entered = false;
            t.in_syscall = true;
            return false;
        }
        if t.in_syscall {
            return false;
        }
        if t.mode != Mode::Syscall {
            t.in_syscall = true;
            return false;
        }
        t.entered = true;
        self.syscall_stop(i);
        true
    }

    pub(super) fn trace_skipped(&self, i: usize, number: u64) -> bool {
        number == u64::MAX && self.members[i].debug.trace.is_some()
    }

    pub(super) fn trace_exit(&mut self, i: usize) {
        let m = &mut self.members[i];
        let Some(t) = m.debug.trace.as_mut() else { return };
        if matches!(m.park, Park::Retry(..)) {
            if t.mode == Mode::Step {
                m.task.as_mut().unwrap().set_step(true);
            }
            return;
        }
        if m.park != Park::Run || !t.in_syscall {
            return;
        }
        t.in_syscall = false;
        if t.mode == Mode::Syscall {
            self.syscall_stop(i);
        }
    }

    pub(super) fn trace_woke(&mut self, i: usize, was: Park, pc: u64, interrupted: bool) -> bool {
        let m = &mut self.members[i];
        let Some(t) = m.debug.trace.as_mut() else { return false };
        if !t.in_syscall {
            return false;
        }
        let finished = match was {
            Park::Retry(..) => interrupted,
            Park::Run | Park::Sleep(_) | Park::Futex(..) | Park::Vfork(_) => true,
            _ => false,
        };
        if !finished {
            return false;
        }
        t.in_syscall = false;
        let regs = m.task.as_mut().unwrap().regs();
        let restart = matches!(was, Park::Retry(..)) && regs.pc == pc;
        if t.mode != Mode::Syscall {
            return false;
        }
        if restart {
            let ans = answer_reg(&mut regs.x);
            t.restart = Some(*ans);
            *ans = ERESTARTSYS as u64;
        }
        self.syscall_stop(i);
        true
    }

    pub(super) fn trace_signal(&mut self, i: usize, sig: u32, info: Info) -> bool {
        let m = &mut self.members[i];
        let Some(t) = m.debug.trace.as_mut() else { return false };
        if sig == SIGKILL {
            return false;
        }
        if t.passed == sig {
            t.passed = 0;
            return false;
        }
        self.trace_stop(i, stopped(sig), sig, info, true);
        true
    }

    pub(super) fn trace_fault(&mut self, i: usize, signal: i32) -> bool {
        let m = &mut self.members[i];
        let Some(t) = m.debug.trace.as_mut() else { return false };
        let task = m.task.as_mut().unwrap();
        let r = task.regs();
        let sig = signal as u32;
        // A breakpoint stop reports the faulting instruction itself. On x86 the
        // frame's rip is the value the hardware saved, one past the INT3 byte,
        // so si_addr is the byte after the INT3 and the tracer subtracts one
        // itself (the same rule as GETREGSET); on arm64 the saved pc already
        // points at the BRK.
        #[cfg(target_arch = "x86_64")]
        let brk_addr = user_regs::report_rip(r);
        #[cfg(target_arch = "aarch64")]
        let brk_addr = r.pc;
        // A #DB with the step bit set is a single step (TRAP_TRACE); a #BP, or a
        // #DB without it, is a breakpoint. On x86 both map to the break ESR
        // class, so the SPSR step bit (the kernel's TF) tells them apart;
        // aarch64 has its own software-step EC and needs no arm here. An x86
        // breakpoint carries si_code SI_KERNEL, which is what a debugger there
        // looks for; arm64 keeps TRAP_BRKPT.
        #[cfg(target_arch = "x86_64")]
        const BRK_CODE: i32 = SI_KERNEL;
        #[cfg(target_arch = "aarch64")]
        const BRK_CODE: i32 = TRAP_BRKPT;
        let info = match r.esr >> 26 {
            EC_SOFTWARE_STEP if sig == SIGTRAP => Info { code: TRAP_TRACE, addr: r.pc, ..Info::default() },
            #[cfg(target_arch = "x86_64")]
            EC_BRK if sig == SIGTRAP && r.spsr & SS_BIT != 0 => Info { code: TRAP_TRACE, addr: r.pc, ..Info::default() },
            EC_BRK if sig == SIGTRAP => Info { code: BRK_CODE, addr: brk_addr, ..Info::default() },
            _ => Info { code: SI_KERNEL, addr: r.far, ..Info::default() },
        };
        if t.mode == Mode::Step {
            t.mode = Mode::Cont;
            task.set_step(false);
        }
        self.trace_stop(i, stopped(sig), sig, info, true);
        if let Some(t) = self.members[i].debug.trace.as_mut() {
            t.fault = true;
        }
        true
    }

    pub(super) fn trace_clone(&mut self, i: usize, child: u32, flags: u64) {
        let Some(t) = self.members[i].debug.trace.as_ref() else { return };
        let (tracer, options, seized, foreign) = (t.tracer, t.options, t.seized, t.foreign);
        let (ev, want) = if flags & CLONE_VFORK != 0 {
            (EVENT_VFORK, O_TRACEVFORK)
        } else if flags & CLONE_THREAD != 0 || flags & SIGNAL_MASK != SIGCHLD as u64 {
            (EVENT_CLONE, O_TRACECLONE)
        } else {
            (EVENT_FORK, O_TRACEFORK)
        };
        if options & want == 0 {
            return;
        }
        let Some(c) = self.find(child) else { return };
        let mut inherited = Traced::new(tracer, options, seized);
        inherited.foreign = foreign;
        self.members[c].debug.trace = Some(inherited);
        if foreign {
            across::hold(child, self.members[c].tgid, tracer);
        }
        let info = Info { code: SI_USER, pid: tracer, ..Info::default() };
        if seized {
            self.trace_stop(c, event(EVENT_STOP, SIGTRAP), SIGTRAP, info, false);
        } else {
            self.trace_stop(c, stopped(SIGSTOP), SIGSTOP, info, true);
        }
        if let Some(t) = self.members[i].debug.trace.as_mut() {
            t.msg = child as u64;
        }
        self.trace_stop(i, event(ev, SIGTRAP), SIGTRAP, Info { code: SI_KERNEL, ..Info::default() }, false);
    }

    pub(super) fn release_vfork(&mut self, child: u32) {
        for k in 0..self.members.len() {
            let m = &mut self.members[k];
            if m.park == Park::Vfork(child) {
                m.park = Park::Run;
                touch(m);
                // The child ran in this memory and may have set limits of its own.
                if let Some(t) = &m.task {
                    m.table().limit(t);
                }
                if let Some(t) = m.debug.trace.as_mut()
                    && t.options & O_TRACEVFORKDONE != 0
                {
                    t.msg = child as u64;
                    self.trace_stop(k, event(EVENT_VFORK_DONE, SIGTRAP), SIGTRAP, Info { code: SI_KERNEL, ..Info::default() }, false);
                }
            } else if m.park == Park::Traced
                && let Some(t) = m.debug.trace.as_mut()
                && t.resume == Park::Vfork(child)
            {
                t.resume = Park::Run;
            }
        }
    }

    pub(super) fn trace_exec(&mut self, i: usize, former: u32, secure: bool) {
        let m = &mut self.members[i];
        m.debug.dumpable = !secure;
        let Some(t) = m.debug.trace.as_mut() else { return };
        if t.options & O_TRACEEXEC != 0 {
            t.msg = former as u64;
            self.trace_stop(i, event(EVENT_EXEC, SIGTRAP), SIGTRAP, Info { code: SI_KERNEL, ..Info::default() }, false);
        } else {
            raise_info(m, SIGTRAP, Info { code: SI_USER, ..Info::default() });
        }
    }

    pub(super) fn trace_leaving(&mut self, i: usize, status: i32) -> bool {
        let m = &self.members[i];
        let Some(t) = m.debug.trace.as_ref() else { return false };
        let heard = if t.foreign { across::held(m.pid) } else { self.find(t.tracer).is_some_and(|k| self.members[k].alive()) };
        if t.options & O_TRACEEXIT == 0 || t.left || status & 0x7f == SIGKILL as i32 || m.task.is_none() || !heard {
            return false;
        }
        let m = &mut self.members[i];
        let t = m.debug.trace.as_mut().unwrap();
        t.left = true;
        t.leaving = Some(status);
        t.msg = status as u64;
        t.in_syscall = false;
        t.entered = false;
        m.park = Park::Run;
        self.trace_stop(i, event(EVENT_EXIT, SIGTRAP), SIGTRAP, Info { code: SI_KERNEL, ..Info::default() }, false);
        true
    }

    pub(super) fn trace_gone(&mut self, pid: u32, ppid: u32, status: i32) {
        if let Some(k) = self.find(pid)
            && let Some(t) = self.members[k].debug.trace.as_mut()
        {
            t.status = status;
            t.report = true;
            t.exited = true;
            let tracer = t.tracer;
            if t.foreign {
                let uid = process::one(pid).map_or(0, |p| p.uid);
                across::tell(pid, uid, status, true);
            } else if tracer != ppid {
                let (code, value) = cld(status);
                self.signal_info(tracer, SIGCHLD, Info { code, pid, status: value, ..Info::default() });
            }
        }
        let tracees: Vec<(u32, bool)> = self
            .members
            .iter()
            .filter(|m| m.alive())
            .filter_map(|m| m.debug.trace.as_ref().filter(|t| t.tracer == pid).map(|t| (m.pid, t.options & O_EXITKILL != 0)))
            .collect();
        for (victim, kill) in tracees {
            if let Some(k) = self.find(victim) {
                self.detach(k, 0);
            }
            if kill {
                self.terminate(victim, SIGKILL as i32);
            }
        }
        // One that ended before its tracer looked is its parent's now.
        let dead: Vec<u32> = self.members.iter().filter(|m| !m.alive() && m.debug.trace.as_ref().is_some_and(|t| t.tracer == pid)).map(|m| m.pid).collect();
        for d in dead {
            self.give_back(d);
        }
        tracer_gone(pid);
    }

    /// No tracer is left to hear how `pid` ended: the parent may, and where it does not ask the
    /// entry goes.
    fn give_back(&mut self, pid: u32) {
        let Some(k) = self.find(pid) else { return };
        self.members[k].debug.trace = None;
        let ppid = self.members[k].ppid;
        if !self.waits_for_children(ppid) {
            self.reap(pid);
        }
        files::stir(super::super::edge::wait_key(ppid));
    }

    pub(super) fn trace_report(&self, me: u32, my_pgid: u32, want: i32) -> Option<(u32, i32)> {
        let m = self.members.iter().find(|m| wanted(m, my_pgid, want) && m.debug.trace.as_ref().is_some_and(|t| t.tracer == me && t.report))?;
        Some((m.pid, m.debug.trace.as_ref()?.status))
    }

    pub(super) fn traces(&self, me: u32, my_pgid: u32, want: i32) -> bool {
        self.members.iter().any(|m| wanted(m, my_pgid, want) && m.debug.trace.as_ref().is_some_and(|t| t.tracer == me))
    }

    pub(super) fn trace_info(&self, pid: u32, uid: u32, status: i32) -> Option<[u8; SIGINFO]> {
        let m = &self.members[self.find(pid)?];
        m.debug.trace.as_ref().filter(|t| t.report && !t.exited)?;
        Some(siginfo(SIGCHLD, &Info { code: CLD_TRAPPED, pid, uid, status: status >> 8, ..Info::default() }))
    }

    /// The same for a stop of a tracee in another group.
    pub(super) fn trace_info_across(&self, pid: u32, uid: u32, status: i32) -> Option<[u8; SIGINFO]> {
        (status & 0xff == 0x7f && self.find(pid).is_none()).then(|| siginfo(SIGCHLD, &Info { code: CLD_TRAPPED, pid, uid, status: status >> 8, ..Info::default() }))
    }

    pub(super) fn trace_holds(&self, pid: u32) -> bool {
        self.find(pid).is_some_and(|k| self.members[k].debug.trace.as_ref().is_some_and(|t| t.unreported_exit() && t.tracer != self.members[k].ppid))
    }

    pub(super) fn reap_waited(&mut self, pid: u32) {
        let Some(k) = self.find(pid) else { return };
        let ppid = self.members[k].ppid;
        let Some(t) = self.members[k].debug.trace.as_mut().filter(|t| t.report) else {
            self.reap(pid);
            return;
        };
        t.report = false;
        if !t.exited {
            return;
        }
        let tracer = t.tracer;
        self.members[k].debug.trace = None;
        if tracer == ppid || !self.waits_for_children(ppid) {
            self.reap(pid);
        }
        files::stir(super::super::edge::wait_key(ppid));
    }

    fn detach(&mut self, k: usize, sig: u32) {
        let m = &mut self.members[k];
        touch(m);
        let Some(t) = m.debug.trace.take() else { return };
        if t.foreign {
            across::forget(m.pid);
        }
        if let Some(status) = t.leaving {
            m.park = Park::Run;
            let pid = m.pid;
            self.terminate(pid, status);
            return;
        }
        if let Some(task) = m.task.as_mut() {
            task.set_step(false);
            if let Some(x0) = t.restart {
                *answer_reg(&mut task.regs().x) = x0;
            }
            if t.entered && m.park == Park::Traced {
                task.regs().pc -= SVC_LEN;
            }
        }
        if m.park == Park::Traced {
            m.park = t.resume;
            if sig == 0
                && t.signal
                && let Some(old) = m.suspend.take()
            {
                m.state.sigmask = old;
            }
            if sig != 0 && t.signal {
                let info = if sig == t.sig { t.info } else { Info { code: SI_USER, pid: t.tracer, ..Info::default() } };
                raise_info(m, sig, info);
            }
        }
        files::wake();
    }

    fn resume(&mut self, k: usize, mode: Mode, sig: u32) -> i64 {
        if sig > NSIG {
            return EIO;
        }
        let m = &mut self.members[k];
        touch(m);
        let refused = word(&m.action(sig), 0) <= SIG_IGN || m.blocked() & bit(sig) != 0;
        let Some(t) = m.debug.trace.as_mut() else { return ESRCH };
        if let Some(status) = t.leaving.take() {
            m.park = Park::Run;
            let pid = m.pid;
            self.terminate(pid, status);
            return 0;
        }
        let Some(task) = m.task.as_mut() else { return ESRCH };
        t.mode = mode;
        t.report = false;
        if t.foreign {
            across::hush(m.pid);
        }
        if let Some(x0) = t.restart.take() {
            *answer_reg(&mut task.regs().x) = x0;
        }
        if t.entered {
            task.regs().pc -= SVC_LEN;
        }
        task.set_step(mode == Mode::Step);
        m.park = t.resume;
        if t.fault && sig == t.sig && refused {
            let pid = m.pid;
            let pc = task.regs().pc;
            crate::println!("{} crashed: signal {sig} at pc {pc:#x}", m.name);
            self.terminate(pid, sig as i32);
            return 0;
        }
        if sig == 0
            && t.signal
            && let Some(old) = m.suspend.take()
        {
            m.state.sigmask = old;
        }
        if sig != 0 && t.signal {
            let info = if sig == t.sig { t.info } else { Info { code: SI_USER, pid: t.tracer, ..Info::default() } };
            t.passed = sig;
            m.pending |= bit(sig);
            m.info.retain(|(s, _)| *s != sig);
            m.info.push((sig, info));
        }
        files::wake();
        0
    }

    pub(super) fn may_trace(&self, i: usize, k: usize) -> bool {
        self.members[i].table.as_ref().is_some_and(|t| self.admits(k, Who::of(&t.borrow())))
    }

    fn admits(&self, k: usize, who: Who) -> bool {
        let m = &self.members[k];
        let Some(them) = m.table.as_ref().map(|t| t.borrow()) else { return false };
        covers(who.permissions, them.permissions)
            && (who.uid == 0 || m.debug.dumpable && [them.uid(), them.suid, them.ruid].iter().all(|&u| u == who.uid) && [them.gid(), them.sgid, them.rgid].iter().all(|&g| g == who.gid))
    }

    fn attach(&mut self, i: usize, pid: u32, seize: bool, addr: u64, options: u64) -> i64 {
        let me = self.members[i].tgid;
        if seize && (addr != 0 || options & !O_ALL != 0) {
            return if addr != 0 { EIO } else { EINVAL };
        }
        let Some(k) = self.members.iter().position(|m| m.pid == pid && m.alive() && m.task.is_some()) else {
            return if pid != 0 && process::exists(pid) { EPERM } else { ESRCH };
        };
        if self.members[k].tgid == me || self.members[k].debug.trace.is_some() || !self.may_trace(i, k) {
            return EPERM;
        }
        self.members[k].debug.trace = Some(Traced::new(me, if seize { options } else { 0 }, seize));
        if !seize {
            self.halt(k, stopped(SIGSTOP), SIGSTOP, true);
        }
        0
    }

    fn traceme(&mut self, i: usize) -> i64 {
        let (ppid, tgid) = (self.members[i].ppid, self.members[i].tgid);
        if self.members[i].debug.trace.is_some() || ppid == tgid {
            return EPERM;
        }
        if !self.find(ppid).is_some_and(|p| self.members[p].alive() && self.members[p].task.is_some()) {
            return EPERM;
        }
        self.members[i].debug.trace = Some(Traced::new(ppid, 0, false));
        0
    }

    fn put(&mut self, i: usize, at: u64, data: &[u8]) -> i64 {
        if self.members[i].task.as_mut().unwrap().write(at, data) { 0 } else { EFAULT }
    }

    /// The tracer's bytes at `at`.
    fn take(&self, peer: &Peer, at: u64, n: usize) -> Option<Vec<u8>> {
        match peer {
            Peer::Member(i) => self.members[*i].task.as_ref().unwrap().read(at, n as u64),
            Peer::Across { given, .. } => given.get(..n).map(|b| b.to_vec()),
        }
    }

    /// Bytes for the tracer's memory at `at`.
    fn give(&mut self, peer: &mut Peer, at: u64, data: &[u8]) -> i64 {
        match peer {
            Peer::Member(i) => self.put(*i, at, data),
            Peer::Across { out, .. } => {
                out.extend_from_slice(data);
                0
            }
        }
    }

    pub(super) fn ptrace(&mut self, i: usize, request: u64, pid: u64, addr: u64, data: u64) -> Done {
        let pid = pid as u32;
        let me = self.members[i].tgid;
        let answer = match request {
            PTRACE_TRACEME => self.traceme(i),
            PTRACE_ATTACH | PTRACE_SEIZE if self.find(pid).is_some() => self.attach(i, pid, request == PTRACE_SEIZE, addr, data),
            PTRACE_SEIZE if addr != 0 => EIO,
            PTRACE_SEIZE if data & !O_ALL != 0 => EINVAL,
            _ if self.find(pid).is_none() => return self.ptrace_across(i, request, pid, addr, data),
            _ => {
                let any = matches!(request, PTRACE_KILL | PTRACE_INTERRUPT);
                let found = self.members.iter().position(|m| {
                    m.pid == pid && m.alive() && m.task.is_some() && m.debug.trace.as_ref().is_some_and(|t| t.tracer == me) && (any || m.park == Park::Traced)
                });
                match found {
                    Some(k) => self.request(&mut Peer::Member(i), k, request, addr, data),
                    None => ESRCH,
                }
            }
        };
        Done::Value(answer)
    }

    fn request(&mut self, peer: &mut Peer, k: usize, request: u64, addr: u64, data: u64) -> i64 {
        match request {
            PTRACE_PEEKTEXT | PTRACE_PEEKDATA => {
                let Some(raw) = self.members[k].task.as_ref().unwrap().read(addr, 8) else { return EIO };
                self.give(peer, data, &raw)
            }
            PTRACE_POKETEXT | PTRACE_POKEDATA => {
                if self.members[k].task.as_mut().unwrap().poke(addr, &data.to_le_bytes()) { 0 } else { EIO }
            }
            PTRACE_CONT => self.resume(k, Mode::Cont, data as u32),
            PTRACE_SYSCALL => self.resume(k, Mode::Syscall, data as u32),
            PTRACE_SINGLESTEP => self.resume(k, Mode::Step, data as u32),
            PTRACE_KILL => {
                raise(&mut self.members[k], SIGKILL);
                files::wake();
                0
            }
            PTRACE_DETACH => {
                if data > NSIG as u64 {
                    return EIO;
                }
                self.detach(k, data as u32);
                0
            }
            PTRACE_SETOPTIONS => {
                if data & !O_ALL != 0 {
                    return EINVAL;
                }
                self.members[k].debug.trace.as_mut().unwrap().options = data;
                0
            }
            PTRACE_GETEVENTMSG => {
                let msg = self.members[k].debug.trace.as_ref().unwrap().msg;
                self.give(peer, data, &msg.to_le_bytes())
            }
            PTRACE_GETSIGINFO => {
                let t = self.members[k].debug.trace.as_ref().unwrap();
                if !t.signal {
                    return EINVAL;
                }
                let b = siginfo(t.sig, &t.info);
                self.give(peer, data, &b)
            }
            PTRACE_SETSIGINFO => {
                let Some(b) = self.take(peer, data, SIGINFO) else { return EFAULT };
                let t = self.members[k].debug.trace.as_mut().unwrap();
                if !t.signal {
                    return EINVAL;
                }
                t.info.code = i32::from_le_bytes(b[8..12].try_into().unwrap());
                t.info.addr = word(&b, 16);
                0
            }
            PTRACE_GETREGSET | PTRACE_SETREGSET => self.regset(peer, k, addr, data, request == PTRACE_SETREGSET),
            #[cfg(target_arch = "x86_64")]
            PTRACE_GETREGS => {
                let b = user_regs::user_regs_bytes(self.members[k].task.as_mut().unwrap().regs());
                self.give(peer, data, &b)
            }
            #[cfg(target_arch = "x86_64")]
            PTRACE_SETREGS => {
                let Some(raw) = self.take(peer, data, user_regs::REGS_SIZE) else { return EFAULT };
                let mut words = [0u64; user_regs::NGREG];
                for (j, w) in words.iter_mut().enumerate() {
                    *w = word(&raw, j * 8);
                }
                let task = self.members[k].task.as_mut().unwrap();
                if !user_regs::set_user_regs(task.regs(), &words) {
                    return EIO;
                }
                task.set_tls(words[21]);
                0
            }
            #[cfg(target_arch = "x86_64")]
            PTRACE_GETFPREGS => {
                let img = user_regs::fxsave(self.members[k].task.as_mut().unwrap().regs());
                self.give(peer, data, &img)
            }
            #[cfg(target_arch = "x86_64")]
            PTRACE_SETFPREGS => {
                let Some(raw) = self.take(peer, data, user_regs::FXSAVE_SIZE) else { return EFAULT };
                let mut img = [0u8; user_regs::FXSAVE_SIZE];
                img.copy_from_slice(&raw);
                if !user_regs::fxrestore(self.members[k].task.as_mut().unwrap().regs(), &img) {
                    return EIO;
                }
                0
            }
            #[cfg(target_arch = "x86_64")]
            PTRACE_PEEKUSER => {
                // The user area is the register image at offset 0 (struct user,
                // x86_64) followed by the debug registers at X86_DEBUGREG. Only
                // the register words and the eight DR words are answered: the
                // DR words read zero because no hardware breakpoint is ever
                // programmed.
                if addr & 7 != 0 {
                    return EIO;
                }
                if addr / 8 >= X86_DEBUGREG / 8 && addr < X86_DEBUGREG + 8 * 8 {
                    return self.give(peer, data, &0u64.to_le_bytes());
                }
                if addr / 8 >= user_regs::NGREG as u64 {
                    return EIO;
                }
                let words = user_regs::user_regs(self.members[k].task.as_mut().unwrap().regs());
                self.give(peer, data, &words[(addr / 8) as usize].to_le_bytes())
            }
            #[cfg(target_arch = "x86_64")]
            PTRACE_POKEUSER => {
                if addr & 7 != 0 || addr / 8 >= user_regs::NGREG as u64 {
                    return EIO;
                }
                // POKEUSER's `data` is the word itself, not a pointer to it
                // (ptrace(2): "Copy the word data to offset addr", as
                // POKEDATA). Reading it as an address took the tracer's
                // pointer for a value or answered EFAULT for a plain number.
                let mut words = user_regs::user_regs(self.members[k].task.as_mut().unwrap().regs());
                words[(addr / 8) as usize] = data;
                let task = self.members[k].task.as_mut().unwrap();
                if !user_regs::set_user_regs(task.regs(), &words) {
                    return EIO;
                }
                task.set_tls(words[21]);
                0
            }
            PTRACE_INTERRUPT => {
                if !self.members[k].debug.trace.as_ref().unwrap().seized {
                    return EIO;
                }
                self.halt(k, event(EVENT_STOP, SIGTRAP), SIGTRAP, false);
                0
            }
            PTRACE_GETSIGMASK => {
                if addr != 8 {
                    return EINVAL;
                }
                let mask = self.members[k].state.sigmask;
                self.give(peer, data, &mask)
            }
            PTRACE_SETSIGMASK => {
                if addr != 8 {
                    return EINVAL;
                }
                let Some(b) = self.take(peer, data, 8) else { return EFAULT };
                let mask = word(&b, 0) & !(bit(SIGKILL) | bit(SIGSTOP));
                self.members[k].state.sigmask = mask.to_le_bytes();
                touch(&mut self.members[k]);
                0
            }
            _ => EIO,
        }
    }

    fn regset(&mut self, peer: &mut Peer, k: usize, kind: u64, iov: u64, set: bool) -> i64 {
        let (base, len) = match peer {
            Peer::Member(i) => {
                let Some(raw) = self.members[*i].task.as_ref().unwrap().read(iov, 16) else { return EFAULT };
                (word(&raw, 0), word(&raw, 8))
            }
            Peer::Across { want, .. } => (0, *want),
        };
        let task = self.members[k].task.as_mut().unwrap();
        let mut b = match kind {
            #[cfg(target_arch = "aarch64")]
            NT_PRSTATUS => prstatus(task.regs()),
            #[cfg(target_arch = "x86_64")]
            NT_PRSTATUS => user_regs::user_regs_bytes(task.regs()),
            #[cfg(target_arch = "aarch64")]
            NT_FPREGSET => fpregs(task.regs()),
            #[cfg(target_arch = "x86_64")]
            NT_FPREGSET => user_regs::fxsave(task.regs()).to_vec(),
            #[cfg(target_arch = "aarch64")]
            NT_ARM_TLS => task.tls().to_le_bytes().to_vec(),
            #[cfg(target_arch = "aarch64")]
            NT_ARM_HW_BREAK | NT_ARM_HW_WATCH => {
                let mut d = alloc::vec![0u8; HW_DEBUG];
                d[..4].copy_from_slice(&(DEBUG_ARCH_V8 << 8).to_le_bytes());
                d
            }
            #[cfg(target_arch = "aarch64")]
            NT_ARM_SYSTEM_CALL => (task.regs().x[8] as u32).to_le_bytes().to_vec(),
            _ => return EINVAL,
        };
        let n = (len as usize).min(b.len());
        if set {
            #[cfg(target_arch = "aarch64")]
            if matches!(kind, NT_ARM_HW_BREAK | NT_ARM_HW_WATCH) {
                return EINVAL;
            }
            let Some(src) = self.take(peer, base, n) else { return EFAULT };
            b[..n].copy_from_slice(&src);
            let task = self.members[k].task.as_mut().unwrap();
            match kind {
                #[cfg(target_arch = "aarch64")]
                NT_PRSTATUS => {
                    let r = task.regs();
                    for (j, x) in r.x.iter_mut().enumerate() {
                        *x = word(&b, j * 8);
                    }
                    r.sp = word(&b, 248);
                    r.pc = word(&b, 256);
                    r.spsr = (r.spsr & !NZCV) | (word(&b, 264) & NZCV);
                }
                #[cfg(target_arch = "x86_64")]
                NT_PRSTATUS => {
                    let mut words = [0u64; user_regs::NGREG];
                    for (j, w) in words.iter_mut().enumerate() {
                        *w = word(&b, j * 8);
                    }
                    // A non-canonical FS_BASE or GS_BASE is refused with EIO
                    // (user_regs::set_user_regs): WRGSBASE and the FS MSR
                    // would fault in ring 0 on it. The FS base is the task's
                    // thread pointer (Task::resume writes it into the MSR), so
                    // the word lands there too.
                    if !user_regs::set_user_regs(task.regs(), &words) {
                        return EIO;
                    }
                    task.set_tls(words[21]);
                }
                #[cfg(target_arch = "aarch64")]
                NT_FPREGSET => {
                    let r = task.regs();
                    for (j, q) in r.q.iter_mut().enumerate() {
                        *q = u128::from_le_bytes(b[j * 16..j * 16 + 16].try_into().unwrap());
                    }
                    r.fpsr = u32::from_le_bytes(b[512..516].try_into().unwrap()) as u64;
                    r.fpcr = u32::from_le_bytes(b[516..520].try_into().unwrap()) as u64;
                }
                #[cfg(target_arch = "x86_64")]
                NT_FPREGSET => {
                    let mut img = [0u8; user_regs::FXSAVE_SIZE];
                    img[..n].copy_from_slice(&b[..n]);
                    if !user_regs::fxrestore(task.regs(), &img) {
                        return EIO;
                    }
                }
                #[cfg(target_arch = "aarch64")]
                NT_ARM_TLS => task.set_tls(word(&b, 0)),
                #[cfg(target_arch = "aarch64")]
                _ => task.regs().x[8] = i32::from_le_bytes(b[..4].try_into().unwrap()) as i64 as u64,
                #[cfg(target_arch = "x86_64")]
                _ => {}
            }
            return 0;
        }
        match peer {
            Peer::Member(i) => {
                let tracer = self.members[*i].task.as_mut().unwrap();
                if !tracer.write(base, &b[..n]) || !tracer.write(iov + 8, &(n as u64).to_le_bytes()) {
                    return EFAULT;
                }
            }
            Peer::Across { out, .. } => out.extend_from_slice(&b[..n]),
        }
        0
    }

    pub(super) fn core_limit(&mut self, i: usize, pid: u32, new: u64, old: u64) -> i64 {
        let tgid = self.members[i].tgid;
        if pid != 0 && pid != tgid {
            return if process::exists(pid) { EPERM } else { ESRCH };
        }
        let limit = self.members[i].debug.core_limit;
        let task = self.members[i].task.as_mut().unwrap();
        if old != 0 {
            let mut b = [0u8; 16];
            b[..8].copy_from_slice(&limit.to_le_bytes());
            b[8..].copy_from_slice(&u64::MAX.to_le_bytes());
            if !task.write(old, &b) {
                return EFAULT;
            }
        }
        if new != 0 {
            let Some(b) = task.read(new, 16) else { return EFAULT };
            let (cur, max) = (word(&b, 0), word(&b, 8));
            if cur > max {
                return EINVAL;
            }
            for m in self.members.iter_mut().filter(|m| m.tgid == tgid) {
                m.debug.core_limit = cur;
            }
        }
        0
    }

    pub(super) fn dumpable(&mut self, i: usize, option: u64, value: u64) -> Option<i64> {
        let tgid = self.members[i].tgid;
        match option {
            PR_GET_DUMPABLE => Some(self.members[i].debug.dumpable as i64),
            PR_SET_DUMPABLE if value <= 1 => {
                for m in self.members.iter_mut().filter(|m| m.tgid == tgid) {
                    m.debug.dumpable = value == 1;
                }
                Some(0)
            }
            PR_SET_DUMPABLE => Some(EINVAL),
            _ => None,
        }
    }

    pub(super) fn vm_rw(&mut self, i: usize, pid: u32, (local, count): (u64, u64), (remote, rcount): (u64, u64), flags: u64, write: bool) -> Done {
        if flags != 0 || count > 1024 || rcount > 1024 {
            return Done::Value(EINVAL);
        }
        let Some(k) = self.members.iter().position(|m| m.pid == pid && m.alive() && m.task.is_some()) else {
            return self.memory_across(i, pid, (local, count), (remote, rcount), write);
        };
        if k != i && !self.may_trace(i, k) {
            return Done::Value(EPERM);
        }
        let list = |task: &crate::task::Task, at: u64, n: u64| -> Option<Vec<(u64, u64)>> {
            let raw = task.read(at, n * 16)?;
            Some((0..n as usize).map(|j| (word(&raw, j * 16), word(&raw, j * 16 + 8))).collect())
        };
        let me = self.members[i].task.as_ref().unwrap();
        let (Some(mine), Some(theirs)) = (list(me, local, count), list(me, remote, rcount)) else { return Done::Value(EFAULT) };
        let mut done = 0u64;
        let (mut a, mut a_off, mut b, mut b_off) = (0, 0u64, 0, 0u64);
        while a < mine.len() && b < theirs.len() {
            let n = (mine[a].1 - a_off).min(theirs[b].1 - b_off).min(64 << 10);
            if n > 0 {
                let (src_at, dst_at) = if write { (mine[a].0 + a_off, theirs[b].0 + b_off) } else { (theirs[b].0 + b_off, mine[a].0 + a_off) };
                let (from, to) = if write { (i, k) } else { (k, i) };
                let Some(data) = self.members[from].task.as_ref().unwrap().read(src_at, n) else { break };
                if !self.members[to].task.as_mut().unwrap().write(dst_at, &data) {
                    break;
                }
                done += n;
                a_off += n;
                b_off += n;
            }
            if a_off >= mine[a].1 {
                a += 1;
                a_off = 0;
            }
            if b_off >= theirs[b].1 {
                b += 1;
                b_off = 0;
            }
        }
        Done::Value(if done == 0 && mine.iter().any(|v| v.1 > 0) && theirs.iter().any(|v| v.1 > 0) { EFAULT } else { done as i64 })
    }
}

#[cfg(target_arch = "aarch64")]
pub(super) fn prstatus(r: &crate::exception::Regs) -> Vec<u8> {
    let mut b = Vec::with_capacity(272);
    for x in r.x.iter() {
        b.extend_from_slice(&x.to_le_bytes());
    }
    b.extend_from_slice(&r.sp.to_le_bytes());
    b.extend_from_slice(&r.pc.to_le_bytes());
    b.extend_from_slice(&(r.spsr & NZCV).to_le_bytes());
    b
}

// The x86_64 NT_PRSTATUS payload is musl's user_regs_struct: the 27-word
// register area, in the same order the regset serves it. A coredump is a trap
// stop, so RAX carries the return value and orig_rax the syscall number.
#[cfg(target_arch = "x86_64")]
pub(super) fn prstatus(r: &crate::exception::Regs) -> Vec<u8> {
    user_regs::user_regs_bytes(r)
}

#[cfg(target_arch = "aarch64")]
pub(super) fn fpregs(r: &crate::exception::Regs) -> Vec<u8> {
    let mut b = Vec::with_capacity(528);
    for q in r.q.iter() {
        b.extend_from_slice(&q.to_le_bytes());
    }
    b.extend_from_slice(&(r.fpsr as u32).to_le_bytes());
    b.extend_from_slice(&(r.fpcr as u32).to_le_bytes());
    b.extend_from_slice(&[0u8; 8]);
    b
}

// The x86_64 floating-point note is the 512-byte FXSAVE image; Q holds the
// XMM registers.
#[cfg(target_arch = "x86_64")]
pub(super) fn fpregs(r: &crate::exception::Regs) -> Vec<u8> {
    user_regs::fxsave(r).to_vec()
}
