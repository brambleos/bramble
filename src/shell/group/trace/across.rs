//! A tracer in another group.
//!
//! `trace.rs` works on the members of one group, and `strace -p` or `gdb -p` from a second shell
//! asks for a process of another. Such a request is left here as a `Call` and its thread waits as
//! in a read that blocks; the tracee's group finds it on its next step, serves it with the code its
//! own tracers use and leaves the answer. Stops go the other way, in a `Hand` per tracee. Nobody
//! holds the list longer than a look takes, and a machine where nobody traces across groups pays
//! two loads per step.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};

use super::super::super::threads;
use super::*;

/// The most one call carries. `process_vm_readv` may answer short, and every register note is
/// smaller.
const CARRY: u64 = 4096;

#[derive(Clone, Copy, PartialEq)]
enum Wish {
    Ptrace(u64),
    Read,
    Write,
}

/// What a call needs of its caller's memory, read before it waits.
#[derive(Default)]
struct Load {
    given: Vec<u8>,
    want: u64,
    ranges: Vec<(u64, u64)>,
}

struct Call {
    id: u64,
    tracer: u32,
    tracee: u32,
    at: (Wish, u64, u64),
    who: Who,
    load: Load,
    /// The tracee's group has begun with it, so it cannot be taken back.
    taken: bool,
    answer: Option<(i64, Vec<u8>)>,
}

struct Stop {
    status: i32,
    exited: bool,
    taken: bool,
}

/// A tracee whose tracer is in another group, made by an attach that was allowed; or a traced
/// thread that has ended, for which its group keeps no entry.
struct Hand {
    tracee: u32,
    tgid: u32,
    tracer: u32,
    stop: Option<Stop>,
    /// The tracer has ended; the tracee's group lets the tracee go.
    left: bool,
}

struct Desk {
    calls: Vec<Call>,
    hands: Vec<Hand>,
}

static DESK: SpinLock<Desk> = SpinLock::new(Desk { calls: Vec::new(), hands: Vec::new() });
static BUSY: AtomicBool = AtomicBool::new(false);
static NEXT: AtomicU64 = AtomicU64::new(1);
/// Moves when a group has something to look for here.
static RINGS: AtomicU64 = AtomicU64::new(0);

fn desk<R>(f: impl FnOnce(&mut Desk) -> R) -> R {
    let mut d = DESK.lock();
    let r = f(&mut d);
    BUSY.store(!(d.calls.is_empty() && d.hands.is_empty()), Release);
    r
}

fn busy() -> bool {
    BUSY.load(Acquire)
}

pub(in super::super::super) fn calls_waiting() -> u64 {
    RINGS.load(Acquire)
}

fn ring() {
    RINGS.fetch_add(1, Release);
    files::wake();
}

/// The process a thread number belongs to, while there is one. Numbers are never used twice.
fn owner(tid: u32) -> Option<u32> {
    if process::exists(tid) { Some(tid) } else { threads::group_of(tid) }
}

impl Desk {
    fn hand(&mut self, tracee: u32) -> Option<&mut Hand> {
        self.hands.iter_mut().find(|h| h.tracee == tracee)
    }

    /// Records nobody will ask for again.
    fn tidy(&mut self) {
        self.hands.retain(|h| owner(h.tracee).is_some() || !(h.left || h.stop.as_ref().is_some_and(|s| s.taken)) && process::exists(h.tracer));
        self.calls.retain(|c| process::exists(c.tracer));
    }
}

pub(super) fn hold(tracee: u32, tgid: u32, tracer: u32) {
    desk(|d| d.hands.push(Hand { tracee, tgid, tracer, stop: None, left: false }));
}

/// Whether somebody still listens to this tracee.
pub(super) fn held(tracee: u32) -> bool {
    desk(|d| d.hand(tracee).is_some_and(|h| !h.left))
}

pub(super) fn forget(tracee: u32) {
    desk(|d| d.hands.retain(|h| h.tracee != tracee));
}

/// The tracee runs again: a stop its tracer did not ask about is no news any more.
pub(super) fn hush(tracee: u32) {
    desk(|d| {
        if let Some(h) = d.hand(tracee) {
            h.stop = None;
        }
    });
}

/// A stop, or the end, for the tracer to hear of.
pub(super) fn tell(tracee: u32, uid: u32, status: i32, exited: bool) {
    let tracer = desk(|d| {
        let h = d.hand(tracee).filter(|h| !h.left)?;
        h.stop = Some(Stop { status, exited, taken: false });
        Some(h.tracer)
    });
    if let Some(tracer) = tracer {
        process::post(tracer, SIGCHLD, tracee, uid);
    }
    files::wake();
}

pub(in super::super) fn tracer_gone(pid: u32) {
    if !busy() {
        return;
    }
    let any = desk(|d| {
        d.calls.retain(|c| c.tracer != pid);
        let mut any = false;
        for h in d.hands.iter_mut().filter(|h| h.tracer == pid) {
            h.left = true;
            any = true;
        }
        d.tidy();
        any
    });
    if any {
        ring();
    }
}

/// What `wait` finds for `me` among tracees of other groups: nothing to wait for, nothing yet, or
/// one with its status.
pub(in super::super) fn waitable(me: u32, my_pgid: u32, want: i32) -> Option<Option<(u32, i32)>> {
    if !busy() {
        return None;
    }
    let wanted = |h: &Hand| match want {
        -1 => true,
        p if p > 0 => h.tracee == p as u32,
        p => process::one(h.tgid).is_some_and(|t| t.pgid == if p == 0 { my_pgid } else { p.unsigned_abs() }),
    };
    desk(|d| {
        let mut some = false;
        for h in d.hands.iter().filter(|h| h.tracer == me && !h.left && wanted(h)) {
            match &h.stop {
                Some(s) if !s.taken => return Some(Some((h.tracee, s.status))),
                Some(s) if s.exited => {}
                _ if owner(h.tracee).is_none() => return Some(Some((h.tracee, SIGKILL as i32))),
                _ => some = true,
            }
        }
        some.then_some(None)
    })
}

/// `me` has been told what `waitable` found.
pub(in super::super) fn took(me: u32, tracee: u32) {
    let ended = desk(|d| {
        let Some(h) = d.hand(tracee).filter(|h| h.tracer == me) else { return false };
        let gone = owner(tracee).is_none();
        let s = h.stop.get_or_insert(Stop { status: SIGKILL as i32, exited: gone, taken: false });
        s.taken = true;
        let ended = s.exited;
        d.tidy();
        ended
    });
    if ended {
        ring();
    }
}

/// Take a call back, for a signal to its thread. False once the tracee's group has it.
pub(in super::super) fn withdraw(id: u64) -> bool {
    desk(|d| {
        let Some(at) = d.calls.iter().position(|c| c.id == id) else { return true };
        if !d.calls[at].taken {
            d.calls.swap_remove(at);
        }
        at >= d.calls.len() || d.calls[at].id != id
    })
}

pub(in super::super) fn drop_call(id: u64) {
    desk(|d| d.calls.retain(|c| c.id != id));
}

enum Reply {
    New,
    Wait,
    Here(i64, Vec<u8>),
}

impl Group {
    /// What became of the call this thread waits with.
    fn reply(&mut self, i: usize, tracee: u32, at: (Wish, u64, u64)) -> Reply {
        let id = core::mem::take(&mut self.members[i].debug.call);
        if id == 0 {
            return Reply::New;
        }
        let reply = desk(|d| {
            let Some(n) = d.calls.iter().position(|c| c.id == id) else { return Reply::New };
            let same = d.calls[n].tracee == tracee && d.calls[n].at == at;
            if same && d.calls[n].answer.is_none() && owner(tracee).is_some() {
                return Reply::Wait;
            }
            let (value, out) = d.calls.swap_remove(n).answer.unwrap_or((ESRCH, Vec::new()));
            if same { Reply::Here(value, out) } else { Reply::New }
        });
        if matches!(reply, Reply::Wait) {
            self.members[i].debug.call = id;
        }
        reply
    }

    fn leave(&mut self, i: usize, tracee: u32, at: (Wish, u64, u64), load: Load) -> Done {
        let Some(them) = owner(tracee).and_then(process::one).filter(|p| !p.zombie) else { return Done::Value(ESRCH) };
        if them.kind != process::Kind::App {
            return Done::Value(EPERM);
        }
        let m = &mut self.members[i];
        let who = Who::of(&m.table());
        let id = NEXT.fetch_add(1, Relaxed);
        m.debug.call = id;
        let call = Call { id, tracer: m.tgid, tracee, at, who, load, taken: false, answer: None };
        desk(|d| d.calls.push(call));
        ring();
        Done::Block
    }

    pub(super) fn ptrace_across(&mut self, i: usize, request: u64, pid: u32, addr: u64, data: u64) -> Done {
        let at = (Wish::Ptrace(request), addr, data);
        let (value, out) = match self.reply(i, pid, at) {
            Reply::Wait => return Done::Block,
            Reply::Here(value, out) => (value, out),
            Reply::New => {
                let task = self.members[i].task.as_ref().unwrap();
                let mut want = 0;
                let given = match request {
                    PTRACE_GETREGSET | PTRACE_SETREGSET => {
                        let Some(iov) = task.read(data, 16) else { return Done::Value(EFAULT) };
                        want = word(&iov, 8).min(CARRY);
                        if request == PTRACE_SETREGSET { task.read(word(&iov, 0), want) } else { Some(Vec::new()) }
                    }
                    #[cfg(target_arch = "x86_64")]
                    PTRACE_SETREGS => task.read(data, user_regs::REGS_SIZE as u64),
                    #[cfg(target_arch = "x86_64")]
                    PTRACE_SETFPREGS => task.read(data, user_regs::FXSAVE_SIZE as u64),
                    PTRACE_SETSIGINFO => task.read(data, SIGINFO as u64),
                    PTRACE_SETSIGMASK => task.read(data, 8),
                    _ => Some(Vec::new()),
                };
                let Some(given) = given else { return Done::Value(EFAULT) };
                return self.leave(i, pid, at, Load { given, want, ranges: Vec::new() });
            }
        };
        if value < 0 || out.is_empty() {
            return Done::Value(value);
        }
        if request != PTRACE_GETREGSET {
            return Done::Value(self.put(i, data, &out));
        }
        let task = self.members[i].task.as_mut().unwrap();
        let Some(iov) = task.read(data, 16) else { return Done::Value(EFAULT) };
        let good = task.write(word(&iov, 0), &out) && task.write(data + 8, &(out.len() as u64).to_le_bytes());
        Done::Value(if good { 0 } else { EFAULT })
    }

    pub(super) fn memory_across(&mut self, i: usize, pid: u32, (local, count): (u64, u64), (remote, rcount): (u64, u64), write: bool) -> Done {
        let at = (if write { Wish::Write } else { Wish::Read }, local, remote);
        let reply = self.reply(i, pid, at);
        if matches!(reply, Reply::Wait) {
            return Done::Block;
        }
        let task = self.members[i].task.as_mut().unwrap();
        let list = |task: &crate::task::Task, at: u64, n: u64| -> Option<Vec<(u64, u64)>> {
            let raw = task.read(at, n * 16)?;
            Some(raw.chunks_exact(16).map(|c| (word(c, 0), word(c, 8))).collect())
        };
        let Some(mine) = list(task, local, count) else { return Done::Value(EFAULT) };
        if let Reply::Here(value, out) = reply {
            let mut done = 0;
            for (base, len) in mine {
                let n = (len as usize).min(out.len() - done);
                if n > 0 && !task.write(base, &out[done..done + n]) {
                    return Done::Value(if done > 0 { done as i64 } else { EFAULT });
                }
                done += n;
            }
            return Done::Value(value);
        }
        let Some(ranges) = list(task, remote, rcount) else { return Done::Value(EFAULT) };
        let want = mine.iter().fold(0u64, |n, v| n.saturating_add(v.1)).min(CARRY);
        let mut given = Vec::new();
        for (base, len) in mine.iter().filter(|_| write) {
            let Some(b) = task.read(*base, (*len).min(CARRY - given.len() as u64)) else { return Done::Value(EFAULT) };
            given.extend_from_slice(&b);
        }
        if want == 0 || ranges.iter().all(|r| r.1 == 0) {
            return Done::Value(0);
        }
        self.leave(i, pid, at, Load { given, want, ranges })
    }

    /// Serve what other groups have left for members of this one, and let go of members whose
    /// tracer has ended.
    pub(in super::super) fn serve_tracers(&mut self) {
        let now = calls_waiting();
        if now != self.seen_calls {
            self.seen_calls = now;
            let mut some = false;
            loop {
                let next = desk(|d| {
                    let c = d.calls.iter_mut().find(|c| !c.taken && self.members.iter().any(|m| m.pid == c.tracee))?;
                    c.taken = true;
                    Some((c.id, c.tracee, c.tracer, c.at, c.who, core::mem::take(&mut c.load)))
                });
                let Some((id, tracee, tracer, at, who, load)) = next else { break };
                let answer = self.serve(tracee, tracer, at, who, load);
                desk(|d| {
                    if let Some(c) = d.calls.iter_mut().find(|c| c.id == id) {
                        c.answer = Some(answer);
                    }
                });
                some = true;
            }
            if some {
                ring();
            }
        }
        if busy() {
            self.mind_tracees();
        }
    }

    fn serve(&mut self, tracee: u32, tracer: u32, (wish, addr, data): (Wish, u64, u64), who: Who, load: Load) -> (i64, Vec<u8>) {
        let none = |value| (value, Vec::new());
        let Some(k) = self.members.iter().position(|m| m.pid == tracee && m.alive() && m.task.is_some()) else { return none(ESRCH) };
        match wish {
            Wish::Ptrace(request @ (PTRACE_ATTACH | PTRACE_SEIZE)) => {
                if self.members[k].debug.trace.is_some() || !self.admits(k, who) {
                    return none(EPERM);
                }
                let seize = request == PTRACE_SEIZE;
                let mut t = Traced::new(tracer, if seize { data } else { 0 }, seize);
                t.foreign = true;
                self.members[k].debug.trace = Some(t);
                hold(tracee, self.members[k].tgid, tracer);
                if !seize {
                    self.halt(k, stopped(SIGSTOP), SIGSTOP, true);
                }
                none(0)
            }
            Wish::Ptrace(request) => {
                let any = matches!(request, PTRACE_KILL | PTRACE_INTERRUPT);
                let m = &self.members[k];
                if !m.debug.trace.as_ref().is_some_and(|t| t.tracer == tracer) || !(any || m.park == Park::Traced) {
                    return none(ESRCH);
                }
                let mut peer = Peer::Across { given: load.given, want: load.want, out: Vec::new() };
                let value = self.request(&mut peer, k, request, addr, data);
                let Peer::Across { out, .. } = peer else { return none(value) };
                (value, out)
            }
            Wish::Read | Wish::Write => {
                if !self.admits(k, who) {
                    return none(EPERM);
                }
                let task = self.members[k].task.as_mut().unwrap();
                let (want, mut done, mut out) = (load.want as usize, 0, Vec::new());
                for (base, len) in load.ranges {
                    let n = (len as usize).min(want - done);
                    let good = match wish {
                        Wish::Write => task.write(base, &load.given[done..done + n]),
                        _ => task.read(base, n as u64).map(|b| out.extend_from_slice(&b)).is_some(),
                    };
                    if !good {
                        break;
                    }
                    done += n;
                }
                (if done == 0 { EFAULT } else { done as i64 }, out)
            }
        }
    }

    fn mind_tracees(&mut self) {
        let ours: Vec<u32> = self.members.iter().filter(|m| m.debug.trace.as_ref().is_some_and(|t| t.foreign)).map(|m| m.pid).collect();
        for pid in ours {
            let Some(k) = self.find(pid) else { continue };
            let (gone, heard) = desk(|d| {
                d.hand(pid).map_or((true, true), |h| (h.left || !process::exists(h.tracer), h.stop.as_ref().is_some_and(|s| s.exited && s.taken)))
            });
            if self.members[k].alive() {
                if gone {
                    let kill = self.members[k].debug.trace.as_ref().is_some_and(|t| t.options & O_EXITKILL != 0);
                    self.detach(k, 0);
                    if kill {
                        self.terminate(pid, SIGKILL as i32);
                    }
                }
            } else if gone || heard {
                forget(pid);
                self.give_back(pid);
            }
        }
    }

    /// A member leaves the group with no entry behind that could say how it ended. Its tracer
    /// reads that here, wherever it is.
    pub(in super::super) fn trace_dropped(m: &super::super::Member) {
        if m.debug.call != 0 {
            drop_call(m.debug.call);
        }
        let Some(t) = m.debug.trace.as_ref().filter(|t| !t.exited) else { return };
        if !t.foreign {
            hold(m.pid, m.tgid, t.tracer);
        }
        let uid = m.table.as_ref().map_or(0, |t| t.borrow().ruid);
        tell(m.pid, uid, m.status.unwrap_or(0), true);
    }

    /// Members have moved to a group of their own: a tracer and its tracee may have parted.
    pub(in super::super) fn trace_parted(&mut self) {
        for k in 0..self.members.len() {
            let Some((tracer, report, exited, status)) = self.members[k].debug.trace.as_ref().filter(|t| !t.foreign).map(|t| (t.tracer, t.report, t.exited, t.status)) else {
                continue;
            };
            if self.find(tracer).is_some() {
                continue;
            }
            let (pid, tgid) = (self.members[k].pid, self.members[k].tgid);
            self.members[k].debug.trace.as_mut().unwrap().foreign = true;
            hold(pid, tgid, tracer);
            if report {
                tell(pid, 0, status, exited);
            }
        }
    }
}
