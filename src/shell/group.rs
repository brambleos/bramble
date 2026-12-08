use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{RefCell, RefMut};

use super::app::{self as host, State, Usage, AWAY_US, HOME_US, MOVE_US, SLICE_US};
use super::commands::{self, Ctx, Out};
use super::files;
use crate::process::{self, Kind};
use crate::syscall::{self, Call, EFAULT, EINVAL};
use crate::task::{Start, Task, Trap};
use crate::vfs;
use crate::{app, println, smp, syscall as calls, timer};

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
const SA_NOCLDWAIT: u64 = 2;
const SA_RESTORER: u64 = 0x0400_0000;
const SA_RESTART: u64 = 0x1000_0000;
const SA_NODEFER: u64 = 0x4000_0000;
const SA_RESETHAND: u64 = 0x8000_0000;
const SI_USER: i32 = 0;
const SI_KERNEL: i32 = 0x80;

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

const FUTEX_WAIT: u64 = 0;
const FUTEX_WAKE: u64 = 1;
const FUTEX_REQUEUE: u64 = 3;
const FUTEX_CMP_REQUEUE: u64 = 4;
const FUTEX_WAIT_BITSET: u64 = 9;
const FUTEX_WAKE_BITSET: u64 = 10;
const FUTEX_CLOCK_REALTIME: u64 = 256;
const ETIMEDOUT: i64 = -110;
const NEVER: u64 = u64::MAX;

const RETRY_US: u64 = 10_000;
const IDLE_US: u64 = 1_000;
const MEMBERS_MAX: usize = 64;
const ARGS_MAX: usize = 4096;
const ARG_BYTES: usize = 256 << 10;
const PAGE: u64 = 4096;
const ENOEXEC: i64 = -8;
const E2BIG: i64 = -7;

#[derive(Clone, Copy, PartialEq)]
enum Park {
    Run,
    Retry(u64, u64),
    Sleep(u64),
    Vfork(u32),
    Futex(u64, u64),
    Gone,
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
    state: State,
    status: Option<i32>,
    park: Park,
    pending: u64,
    on_core: Option<usize>,
    away: bool,
    usage: Usage,
}

impl Member {
    fn alive(&self) -> bool {
        self.status.is_none()
    }

    fn running(&self) -> bool {
        self.alive() && self.park != Park::Gone
    }

    fn leader(&self) -> bool {
        self.pid == self.tgid
    }

    fn table(&self) -> RefMut<'_, files::Table> {
        self.table.as_ref().unwrap().borrow_mut()
    }

    fn blocked(&self) -> u64 {
        u64::from_le_bytes(self.state.sigmask) & !(bit(SIGKILL) | bit(SIGSTOP))
    }

    fn deliverable(&self) -> bool {
        self.pending & !self.blocked() != 0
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

fn bit(sig: u32) -> u64 {
    1u64 << (sig - 1)
}

fn word(a: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(a[at..at + 8].try_into().unwrap())
}

fn ignored_by_default(sig: u32) -> bool {
    matches!(sig, SIGCHLD | SIGCONT | SIGURG | SIGWINCH | SIGSTOP | SIGTSTP | SIGTTIN | SIGTTOU)
}

fn exit_code(status: i32) -> i32 {
    if status & 0x7f == 0 { (status >> 8) & 0xff } else { 128 + (status & 0x7f) }
}

pub(super) fn run(ctx: &mut Ctx, task: Task, name: &str, out: &mut Out, permissions: u32, pid: u32) -> i32 {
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
        state: State::default(),
        status: None,
        park: Park::Run,
        pending: 0,
        on_core: None,
        away: false,
        usage: Usage { away: 0, local: 0, at: timer::now() },
    };
    let mut g = Group { members: alloc::vec![root], root: pid, fg: pid, next: 0, changed: false, unknown: Vec::new() };
    let status = g.drive(ctx, out);
    g.finish();
    if status == 128 + SIGINT as i32 {
        ctx.interrupted = true;
    }
    status
}

struct Group {
    members: Vec<Member>,
    root: u32,
    fg: u32,
    next: usize,
    changed: bool,
    unknown: Vec<u64>,
}

impl Group {
    fn find(&self, pid: u32) -> Option<usize> {
        self.members.iter().position(|m| m.pid == pid)
    }

    fn live(&self) -> usize {
        self.members.iter().filter(|m| m.alive()).count()
    }

    fn drive(&mut self, ctx: &mut Ctx, out: &mut Out) -> i32 {
        let mut poll_at = 0;
        loop {
            if let Some(status) = self.members[0].status {
                return exit_code(status);
            }
            if timer::now() >= poll_at {
                for m in self.members.iter_mut().filter(|m| m.alive()) {
                    if let Some(t) = &m.task {
                        m.usage.report(m.tgid, t, m.on_core);
                    }
                }
                ctx.poll();
                vfs::poll();
                poll_at = timer::deadline_us(SLICE_US);
            }
            if ctx.interrupted {
                ctx.interrupted = false;
                self.signal_pgid(self.fg, SIGINT);
            }
            if self.collect(ctx, out) {
                poll_at = 0;
            }
            if self.changed {
                self.changed = false;
                let group = self.live() > 1;
                for m in self.members.iter() {
                    if let Some(t) = &m.table {
                        t.borrow_mut().group = group;
                    }
                }
            }
            let Some(i) = self.pick() else {
                if self.members.iter().any(|m| m.on_core.is_some()) {
                    smp::rest(poll_at);
                } else {
                    let wake = self.members.iter().filter(|m| m.alive()).filter_map(|m| match m.park {
                        Park::Retry(_, t) | Park::Sleep(t) | Park::Futex(_, t) => Some(t),
                        _ => None,
                    });
                    let wake = wake.fold(poll_at, u64::min);
                    let seen = files::events();
                    while !ctx.interrupted && timer::now() < wake {
                        ctx.poll();
                        if files::events() != seen {
                            break;
                        }
                        smp::rest(wake.min(timer::deadline_us(IDLE_US)));
                    }
                }
                continue;
            };
            if !self.prepare(i) {
                continue;
            }
            let m = &mut self.members[i];
            if m.away && smp::runners() > 0 {
                let task = m.task.as_mut().unwrap();
                m.on_core = smp::post(task, timer::deadline_us(AWAY_US));
                if m.on_core.is_some() {
                    continue;
                }
            }
            timer::wake_at(poll_at);
            let before = timer::now();
            let trap = m.task.as_mut().unwrap().resume();
            let ran = timer::now() - before;
            m.usage.local += ran;
            if ran >= timer::us_to_ticks(MOVE_US) {
                m.away = true;
            }
            if matches!(trap, Trap::Irq) {
                poll_at = 0;
            }
            self.after(ctx, out, i, trap);
        }
    }

    fn collect(&mut self, ctx: &mut Ctx, out: &mut Out) -> bool {
        let mut done = Vec::new();
        for m in self.members.iter_mut() {
            let Some(core) = m.on_core else { continue };
            if let Some((trap, busy)) = smp::poll(core) {
                m.on_core = None;
                m.usage.away += busy;
                if busy < timer::us_to_ticks(HOME_US) {
                    m.away = false;
                }
                done.push((m.pid, trap));
            }
        }
        let expired = done.iter().any(|(_, t)| matches!(t, Trap::Irq));
        for (pid, trap) in done {
            if let Some(i) = self.find(pid) {
                self.after(ctx, out, i, trap);
            }
        }
        expired
    }

    fn pick(&mut self) -> Option<usize> {
        let n = self.members.len();
        let mut clock = None;
        for k in 0..n {
            let i = (self.next + k) % n;
            let m = &self.members[i];
            if !m.alive() || m.on_core.is_some() {
                continue;
            }
            let ready = match m.park {
                Park::Run => true,
                Park::Vfork(_) | Park::Gone => false,
                park => {
                    let (now, ev) = *clock.get_or_insert_with(|| (timer::now(), files::events()));
                    match park {
                        Park::Retry(seen, until) => seen != ev || now >= until || m.deliverable(),
                        Park::Sleep(until) | Park::Futex(_, until) => now >= until || m.deliverable(),
                        _ => false,
                    }
                }
            };
            if ready {
                self.next = (i + 1) % n;
                return Some(i);
            }
        }
        None
    }

    fn prepare(&mut self, i: usize) -> bool {
        let m = &mut self.members[i];
        let interrupted = m.deliverable();
        let next = (m.pending & !m.blocked()).trailing_zeros() + 1;
        match m.park {
            Park::Retry(..) if interrupted => {
                m.retry = None;
                if word(&m.action(next), 8) & SA_RESTART == 0 {
                    let t = m.task.as_mut().unwrap();
                    t.regs().pc += 4;
                    t.regs().x[0] = syscall::EINTR as u64;
                }
            }
            Park::Sleep(until) if interrupted && timer::now() < until => m.task.as_mut().unwrap().regs().x[0] = syscall::EINTR as u64,
            Park::Futex(..) => m.task.as_mut().unwrap().regs().x[0] = if interrupted { syscall::EINTR } else { ETIMEDOUT } as u64,
            _ => {}
        }
        m.park = Park::Run;
        if !interrupted {
            return true;
        }
        m.pending &= !bit(next);
        self.deliver(i, next, SI_USER)
    }

    fn deliver(&mut self, i: usize, sig: u32, code: i32) -> bool {
        let m = &mut self.members[i];
        let act = m.action(sig);
        let handler = word(&act, 0);
        if sig == SIGKILL || handler == SIG_DFL {
            if sig != SIGKILL && ignored_by_default(sig) {
                return true;
            }
            let pid = m.pid;
            self.terminate(pid, sig as i32);
            return false;
        }
        if handler == SIG_IGN {
            return true;
        }
        let flags = word(&act, 8);
        let task = m.task.as_mut().unwrap();
        let regs = task.regs().clone();
        let frame = (regs.sp.wrapping_sub(FRAME)) & !15;
        let mut b = alloc::vec![0u8; FRAME as usize];
        b[0..4].copy_from_slice(&(sig as i32).to_le_bytes());
        b[8..12].copy_from_slice(&code.to_le_bytes());
        let u = UCONTEXT as usize;
        b[u + 40..u + 48].copy_from_slice(&m.state.sigmask);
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
            let pid = m.pid;
            self.terminate(pid, SIGSEGV as i32);
            return false;
        }
        let r = task.regs();
        r.x[0] = sig as u64;
        r.x[1] = frame;
        r.x[2] = frame + UCONTEXT;
        r.sp = frame;
        r.pc = handler;
        r.x[30] = if flags & SA_RESTORER != 0 { word(&act, 16) } else { 0 };
        let mut mask = u64::from_le_bytes(m.state.sigmask) | word(&act, 24);
        if flags & SA_NODEFER == 0 {
            mask |= bit(sig);
        }
        m.state.sigmask = mask.to_le_bytes();
        if flags & SA_RESETHAND != 0
            && let Some((_, a)) = m.state.sigactions.iter_mut().find(|(s, _)| *s == sig as u64)
        {
            a[..8].copy_from_slice(&SIG_DFL.to_le_bytes());
            a[8..16].copy_from_slice(&(flags & !SA_SIGINFO).to_le_bytes());
            self.share_state(i);
        }
        true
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
        let task = m.task.as_mut().unwrap();
        let frame = task.regs().sp;
        let Some(b) = task.read(frame, FRAME) else {
            let pid = m.pid;
            self.terminate(pid, SIGSEGV as i32);
            return Done::Keep;
        };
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
        m.state.sigmask = mask.to_le_bytes();
        Done::Keep
    }

    fn signal(&mut self, pid: u32, sig: u32) {
        let Some(i) = self.find(pid) else { return };
        let tgid = self.members[i].tgid;
        let at = self.members.iter().position(|m| m.tgid == tgid && m.running() && m.blocked() & bit(sig) == 0);
        let at = at.or_else(|| self.members.iter().position(|m| m.tgid == tgid && m.running())).unwrap_or(i);
        raise(&mut self.members[at], sig);
    }

    fn signal_pgid(&mut self, pgid: u32, sig: u32) {
        let leaders: Vec<u32> = self.members.iter().filter(|m| m.leader() && m.alive() && m.pgid == pgid).map(|m| m.pid).collect();
        for pid in leaders {
            self.signal(pid, sig);
        }
    }

    fn recall(&mut self, tgid: u32) {
        for m in self.members.iter_mut().filter(|m| m.tgid == tgid) {
            if let Some(core) = m.on_core.take() {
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
        let m = self.members.remove(k);
        if let Some(t) = &m.task {
            let mut usage = m.usage;
            usage.report(m.tgid, t, None);
        }
        self.changed = true;
        if self.next > k {
            self.next -= 1;
        }
    }

    fn drop_threads(&mut self, tgid: u32, keep: u32) {
        self.recall(tgid);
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
        let (pid, tgid) = (self.members[i].pid, self.members[i].tgid);
        if !self.members.iter().any(|m| m.tgid == tgid && m.pid != pid && m.running()) {
            self.terminate(pid, ((code & 0xff) << 8) as i32);
            return;
        }
        let task = self.members[i].task.as_mut().unwrap();
        let at = task.tid_address();
        if at != 0 && task.write(at, &0u32.to_le_bytes()) {
            self.futex_wake(i, at, 1);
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
            self.remove(i);
        }
        files::wake();
    }

    fn futex_wake(&mut self, i: usize, at: u64, count: u64) -> i64 {
        let mut woke = 0;
        for k in 0..self.members.len() {
            if woke >= count {
                break;
            }
            if k == i || !matches!(self.members[k].park, Park::Futex(a, _) if a == at) {
                continue;
            }
            let same = match (&self.members[k].task, &self.members[i].task) {
                (Some(a), Some(b)) => a.shares_memory(b),
                _ => false,
            };
            if same {
                self.members[k].park = Park::Run;
                woke += 1;
            }
        }
        woke as i64
    }

    #[allow(clippy::too_many_arguments)]
    fn futex(&mut self, i: usize, at: u64, op: u64, value: u64, timeout: u64, other: u64, extra: u64) -> Done {
        let cmd = op & 0x7f;
        if !at.is_multiple_of(4) {
            return Done::Value(EINVAL);
        }
        let task = self.members[i].task.as_mut().unwrap();
        let current = |task: &Task, at: u64| task.read(at, 4).map(|r| u32::from_le_bytes(r[..4].try_into().unwrap()) as u64);
        match cmd {
            FUTEX_WAIT | FUTEX_WAIT_BITSET => {
                if cmd == FUTEX_WAIT_BITSET && extra as u32 == 0 {
                    return Done::Value(EINVAL);
                }
                let Some(now) = current(task, at) else { return Done::Value(EFAULT) };
                if now != value as u32 as u64 {
                    return Done::Value(syscall::EAGAIN);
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
                task.regs().x[0] = 0;
                self.members[i].park = Park::Futex(at, until);
                Done::Keep
            }
            FUTEX_WAKE | FUTEX_WAKE_BITSET => Done::Value(self.futex_wake(i, at, value)),
            FUTEX_REQUEUE | FUTEX_CMP_REQUEUE => {
                if cmd == FUTEX_CMP_REQUEUE {
                    let Some(now) = current(task, at) else { return Done::Value(EFAULT) };
                    if now != extra as u32 as u64 {
                        return Done::Value(syscall::EAGAIN);
                    }
                }
                let woke = self.futex_wake(i, at, value);
                let mut moved = 0;
                for k in 0..self.members.len() {
                    if moved >= timeout as i64 {
                        break;
                    }
                    if let Park::Futex(a, until) = self.members[k].park
                        && a == at
                        && k != i
                    {
                        self.members[k].park = Park::Futex(other, until);
                        moved += 1;
                    }
                }
                Done::Value(if cmd == FUTEX_CMP_REQUEUE { woke + moved } else { woke })
            }
            _ => Done::Value(syscall::ENOSYS),
        }
    }

    fn terminate(&mut self, pid: u32, status: i32) {
        let Some(i) = self.find(pid) else { return };
        let tgid = self.members[i].tgid;
        if !self.members[i].alive() {
            return;
        }
        self.drop_threads(tgid, 0);
        let pid = tgid;
        let Some(i) = self.find(pid) else { return };
        let m = &mut self.members[i];
        if let Some(t) = &m.task {
            m.usage.report(m.pid, t, None);
        }
        m.status = Some(status);
        m.park = Park::Run;
        m.task = None;
        m.table = None;
        let ppid = m.ppid;
        process::zombie(pid);
        self.changed = true;
        for c in self.members.iter_mut().filter(|c| c.ppid == pid) {
            c.ppid = self.root;
        }
        for v in self.members.iter_mut() {
            if v.park == Park::Vfork(pid) {
                v.park = Park::Run;
            }
        }
        if let Some(p) = self.find(ppid)
            && self.members[p].alive()
        {
            let act = self.members[p].action(SIGCHLD);
            if word(&act, 0) == SIG_IGN || word(&act, 8) & SA_NOCLDWAIT != 0 {
                self.reap(pid);
            } else {
                self.signal(ppid, SIGCHLD);
            }
        }
        files::wake();
    }

    fn reap(&mut self, pid: u32) {
        if pid == self.root {
            return;
        }
        if let Some(i) = self.find(pid) {
            self.members.remove(i);
            process::end(pid);
            self.changed = true;
            if self.next > i {
                self.next -= 1;
            }
        }
    }

    fn finish(&mut self) {
        for m in self.members.iter_mut() {
            if let Some(core) = m.on_core {
                while smp::poll(core).is_none() {
                    smp::rest(timer::deadline_us(SLICE_US));
                }
                m.on_core = None;
            }
        }
        for m in self.members.drain(..) {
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
        match trap {
            Trap::Irq => {}
            Trap::Fault(kind) => {
                let m = &mut self.members[i];
                let (what, signal) = host::fault(m.task.as_mut().unwrap(), kind);
                let sig = signal as u32;
                let handler = word(&m.action(sig), 0);
                if handler > SIG_IGN && m.blocked() & bit(sig) == 0 {
                    self.deliver(i, sig, SI_KERNEL);
                    return;
                }
                let pc = m.task.as_mut().unwrap().regs().pc;
                println!("{} crashed: {what} at pc {:#x}", m.name, pc);
                self.terminate(pid, signal);
            }
            Trap::Svc => {
                let number = self.members[i].task.as_mut().unwrap().regs().x[8];
                let done = match syscall::call(number) {
                    Some(call) => self.call(ctx, out, i, call),
                    None => {
                        let name = self.members[i].name.clone();
                        Done::Value(host::refuse(&name, number, &mut self.unknown))
                    }
                };
                let Some(i) = self.find(pid) else { return };
                let m = &mut self.members[i];
                if !m.alive() || m.task.is_none() {
                    return;
                }
                match done {
                    Done::Value(v) => m.task.as_mut().unwrap().regs().x[0] = v as u64,
                    Done::Block => {
                        m.task.as_mut().unwrap().regs().pc -= 4;
                        m.park = Park::Retry(files::events(), timer::deadline_us(RETRY_US));
                    }
                    Done::Keep => {}
                }
            }
        }
    }

    fn call(&mut self, ctx: &mut Ctx, out: &mut Out, i: usize, call: Call) -> Done {
        let [a0, a1, a2, a3, a4, a5, ..] = self.members[i].task.as_mut().unwrap().regs().x;
        let pid = self.members[i].pid;
        let tgid = self.members[i].tgid;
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
            Call::GetTid => Done::Value(pid as i64),
            Call::Futex => self.futex(i, a0, a1, a2, a3, a4, a5),
            Call::SetTidAddress => {
                self.members[i].task.as_mut().unwrap().set_tid_address(a0);
                Done::Value(pid as i64)
            }
            Call::GetPpid => Done::Value(self.members[i].ppid as i64),
            Call::Clone => Done::Value(self.clone_member(i, a0, a1, a2, a3, a4)),
            Call::Execve => self.execve(ctx, i, a0, a1, a2),
            Call::Wait4 => self.wait4(i, a0, a1, a2, a3),
            Call::Kill => Done::Value(self.kill(i, a0 as i64 as i32, a1)),
            Call::Tkill => Done::Value(self.tkill(None, a0 as u32, a1)),
            Call::Tgkill => Done::Value(self.tkill(Some(a0 as u32), a1 as u32, a2)),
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
                Done::Value(tgid as i64)
            }
            Call::RtSigreturn => self.sigreturn(i),
            Call::Ioctl if matches!(a1, TIOCGPGRP | TIOCSPGRP | TIOCGSID) => Done::Value(self.job_ioctl(i, a0, a1, a2)),
            Call::RtSigaction if a0 == SIGKILL as u64 || a0 == SIGSTOP as u64 || a0 == 0 || a0 > NSIG as u64 => Done::Value(EINVAL),
            Call::Nanosleep | Call::ClockNanosleep if self.live() > 1 => {
                let m = &mut self.members[i];
                let task = m.task.as_mut().unwrap();
                let (spec, absolute) = if matches!(call, Call::Nanosleep) { (a0, false) } else { (a2, a1 & 1 != 0) };
                let Some(ts) = task.read(spec, syscall::TIMESPEC) else { return Done::Value(EFAULT) };
                let Some(us) = syscall::duration_us(&ts) else { return Done::Value(EINVAL) };
                let now_us = if absolute { syscall::clock(a0).and_then(|c| syscall::duration_us(&c)).unwrap_or(0) } else { 0 };
                let until = timer::deadline_us(us.saturating_sub(now_us));
                task.regs().x[0] = 0;
                m.park = Park::Sleep(until);
                Done::Keep
            }
            Call::SchedYield => Done::Value(0),
            _ => {
                let m = &mut self.members[i];
                let shared = m.table.clone().unwrap();
                let mut table = shared.borrow_mut();
                table.retry_until = m.retry.take();
                let task = m.task.as_mut().unwrap();
                let result = host::run_call(ctx, task, out, &mut m.state, &mut table, call);
                m.retry = table.retry_until.take();
                drop(table);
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
                        }
                        if v == syscall::EPIPE && matches!(call, Call::Write | Call::Writev | Call::Pwrite64) {
                            raise(m, SIGPIPE);
                        }
                        Done::Value(v)
                    }
                    Err(_) if ctx.interrupted => {
                        ctx.interrupted = false;
                        self.signal_pgid(self.fg, SIGINT);
                        Done::Value(syscall::EINTR)
                    }
                    Err(code) => {
                        self.terminate(pid, (code & 0xff) << 8);
                        Done::Keep
                    }
                }
            }
        }
    }

    fn job_ioctl(&mut self, i: usize, fd: u64, request: u64, arg: u64) -> i64 {
        if !self.members[i].table().is_terminal(fd) {
            return syscall::ENOTTY;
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
        0
    }

    fn tkill(&mut self, tgid: Option<u32>, tid: u32, sig: u64) -> i64 {
        if sig > NSIG as u64 {
            return EINVAL;
        }
        let Some(k) = self.find(tid).filter(|&k| self.members[k].running() && tgid.is_none_or(|g| self.members[k].tgid == g)) else {
            return syscall::ESRCH;
        };
        if sig != 0 {
            raise(&mut self.members[k], sig as u32);
        }
        0
    }

    fn kill(&mut self, i: usize, pid: i32, sig: u64) -> i64 {
        if sig > NSIG as u64 {
            return EINVAL;
        }
        let me = self.members[i].tgid;
        let pgid = self.members[i].pgid;
        let leaders = self.members.iter().filter(|m| m.leader() && m.alive());
        let targets: Vec<u32> = match pid {
            p if p > 0 => {
                if self.find(p as u32).is_none_or(|k| !self.members[k].alive()) {
                    return if process::exists(p as u32) { syscall::EPERM } else { syscall::ESRCH };
                }
                alloc::vec![p as u32]
            }
            0 => leaders.filter(|m| m.pgid == pgid).map(|m| m.pid).collect(),
            -1 => leaders.filter(|m| m.pid != me).map(|m| m.pid).collect(),
            p => leaders.filter(|m| m.pgid == p.unsigned_abs()).map(|m| m.pid).collect(),
        };
        if targets.is_empty() {
            return syscall::ESRCH;
        }
        if sig != 0 {
            for t in targets {
                self.signal(t, sig as u32);
            }
        }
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
        if self.members.len() >= MEMBERS_MAX {
            return syscall::EAGAIN;
        }
        let parent = &mut self.members[i];
        let source = parent.task.as_ref().unwrap();
        let mut child = if thread {
            source.thread(stack)
        } else {
            match source.fork(stack) {
                Ok(t) => t,
                Err(_) => return syscall::ENOMEM,
            }
        };
        let uid = parent.table().uid();
        let pid = if thread { process::next_id() } else { process::start(parent.tgid, uid, &parent.name, Kind::App) };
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
        let table = if thread && flags & CLONE_FILES != 0 {
            parent.table.clone()
        } else {
            Some(Rc::new(RefCell::new(parent.table().fork())))
        };
        let member = Member {
            pid,
            tgid: if thread { parent.tgid } else { pid },
            ppid: if thread { parent.ppid } else { parent.tgid },
            pgid: parent.pgid,
            sid: parent.sid,
            name: parent.name.clone(),
            task: Some(Box::new(child)),
            table,
            retry: None,
            state: parent.state.clone(),
            status: None,
            park: Park::Run,
            pending: 0,
            on_core: None,
            away: false,
            usage: Usage { away: 0, local: 0, at: timer::now() },
        };
        if flags & CLONE_VFORK != 0 {
            parent.park = Park::Vfork(pid);
        }
        self.members.push(member);
        self.changed = true;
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
        let Some(path) = host::path_of(task, path_at) else { return Done::Value(EFAULT) };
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
        let full = if path.starts_with('/') { path.clone() } else { commands::join(&table.cwd, &path) };
        if !table.may(&full, false) {
            return Done::Value(syscall::EACCES);
        }
        let file = match commands::read_program(ctx, &full) {
            Ok(f) => f,
            Err(e) => return Done::Value(files::code(e)),
        };
        let real = vfs::with(|fs| fs.resolve(vfs::ROOT, &full).ok().map(|id| fs.path(id))).flatten().unwrap_or(full);
        if !table.may(&real, false) {
            return Done::Value(syscall::EACCES);
        }
        if super::pkg::check(&real, &file).is_err() {
            return Done::Value(syscall::EACCES);
        }
        let parsed = match app::parse(&file) {
            Ok(a) => a,
            Err(_) => return Done::Value(ENOEXEC),
        };
        if parsed.permissions & app::PERM_WINDOW != 0 {
            return Done::Value(syscall::EACCES);
        }
        let (uid, gid) = ctx.ids();
        let mut random = [0u8; 16];
        calls::getrandom(&mut random);
        let start = Start { argv: &argv, env: &env, path: &path, uid, gid };
        let fresh = match Task::load(&parsed, &file, &start, random, host::memory_limit(ctx)) {
            Ok(t) => t,
            Err(_) => return Done::Value(syscall::ENOMEM),
        };
        drop(table);
        let (pid, tgid) = (m.pid, m.tgid);
        self.drop_threads(tgid, pid);
        let i = self.become_leader(pid);
        let m = &mut self.members[i];
        m.task = Some(Box::new(fresh));
        let own = m.table().fork();
        m.table = Some(Rc::new(RefCell::new(own)));
        m.table().exec(parsed.permissions);
        self.changed = true;
        let m = &mut self.members[i];
        m.state.sigactions.retain(|(_, a)| word(a, 0) == SIG_IGN);
        m.name = String::from(real.rsplit('/').next().unwrap_or(&real));
        m.away = false;
        let pid = m.pid;
        process::rename(pid, &m.name.clone());
        for v in self.members.iter_mut() {
            if v.park == Park::Vfork(pid) {
                v.park = Park::Run;
            }
        }
        Done::Keep
    }

    fn become_leader(&mut self, pid: u32) -> usize {
        let i = self.find(pid).unwrap();
        let tgid = self.members[i].tgid;
        if pid == tgid {
            return i;
        }
        let me = self.members.remove(i);
        self.changed = true;
        let l = self.find(tgid).unwrap();
        let leader = &mut self.members[l];
        leader.task = me.task;
        leader.table = me.table;
        leader.state = me.state;
        leader.pending |= me.pending;
        leader.park = Park::Run;
        leader.retry = None;
        l
    }

    fn wait4(&mut self, i: usize, pid: u64, status_at: u64, options: u64, rusage: u64) -> Done {
        if options & !WAIT_FLAGS != 0 {
            return Done::Value(EINVAL);
        }
        let me = self.members[i].tgid;
        let my_pgid = self.members[i].pgid;
        let want = pid as i64 as i32;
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
        if !self.members.iter().any(&matches) {
            return Done::Value(syscall::ECHILD);
        }
        let Some((child, status)) = self.members.iter().find(|m| matches(m) && !m.alive()).map(|m| (m.pid, m.status.unwrap_or(0))) else {
            return if options & WNOHANG != 0 { Done::Value(0) } else { Done::Block };
        };
        let task = self.members[i].task.as_mut().unwrap();
        if status_at != 0 && !task.write(status_at, &status.to_le_bytes()) {
            return Done::Value(EFAULT);
        }
        if rusage != 0 && !task.write(rusage, &[0u8; RUSAGE]) {
            return Done::Value(EFAULT);
        }
        self.reap(child);
        Done::Value(child as i64)
    }
}

fn raise(m: &mut Member, sig: u32) {
    if !m.alive() {
        return;
    }
    let handler = word(&m.action(sig), 0);
    let ignored = sig != SIGKILL && (handler == SIG_IGN || (handler == SIG_DFL && ignored_by_default(sig)));
    if !ignored {
        m.pending |= bit(sig);
    }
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

