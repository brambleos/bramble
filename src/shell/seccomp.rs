use alloc::format;
use alloc::sync::Arc;
use alloc::string::String;
use alloc::vec::Vec;

use super::admin::{self, Local};
use super::files::Table;
use super::group::SIGINFO;
use crate::sync::SpinLock;
use crate::syscall::{EACCES, EFAULT, EINVAL, ENOMEM, ENOSYS, EOPNOTSUPP, ESRCH};
use crate::task::Task;
use crate::{println, process, timer};

mod bpf;

const SET_MODE_STRICT: u64 = 0;
const SET_MODE_FILTER: u64 = 1;
const GET_ACTION_AVAIL: u64 = 2;
const GET_NOTIF_SIZES: u64 = 3;
const NOTIF_SIZES: [u16; 3] = [80, 24, 64];
const FLAG_TSYNC: u64 = 1;
const FLAG_LOG: u64 = 2;
const FLAG_SPEC_ALLOW: u64 = 4;
const FLAG_TSYNC_ESRCH: u64 = 16;
const FLAGS: u64 = FLAG_TSYNC | FLAG_LOG | FLAG_SPEC_ALLOW | FLAG_TSYNC_ESRCH;

const MODE_STRICT: u8 = 1;
const MODE_FILTER: u8 = 2;

const RET_KILL_PROCESS: u32 = 0x8000_0000;
const RET_KILL_THREAD: u32 = 0;
const RET_TRAP: u32 = 0x0003_0000;
const RET_ERRNO: u32 = 0x0005_0000;
const RET_USER_NOTIF: u32 = 0x7fc0_0000;
const RET_TRACE: u32 = 0x7ff0_0000;
const RET_LOG: u32 = 0x7ffc_0000;
const RET_ALLOW: u32 = 0x7fff_0000;
const ACTION: u32 = 0xffff_0000;
const DATA: u32 = 0xffff;
const MAX_ERRNO: u32 = 4095;
const PATH_MAX: usize = 32768;
const PATH_COST: usize = 4;

// The arch word of seccomp_data, linux/audit.h: the kernel's own arch,
// not the one the binary was built for. On the x86_64 port user space
// runs the x86 numbers, so seccomp reports AUDIT_ARCH_X86_64 there and
// the filters are written against the x86 table.
#[cfg(all(feature = "wyse", target_arch = "x86_64"))]
const AUDIT_ARCH: u32 = 0xc000_003e;
#[cfg(not(all(feature = "wyse", target_arch = "x86_64")))]
const AUDIT_ARCH: u32 = 0xc000_00b7;
pub(super) const SIGSYS: u32 = 31;
const SIGKILL: u32 = 9;
const SYS_SECCOMP: i32 = 1;
const CAP_SYS_ADMIN: u32 = 21;

const PR_GET_SECCOMP: u64 = 21;
const PR_SET_SECCOMP: u64 = 22;
const PR_SET_NO_NEW_PRIVS: u64 = 38;
const PR_GET_NO_NEW_PRIVS: u64 = 39;

// The four strict-mode syscalls: read, write, exit, rt_sigreturn -
// the arm64 dispatcher's set, 63, 64, 93, 139 in that table. On the
// x86_64 port the strict check sees the x86 table number, which numbers
// the same four 0, 1, 60, 15.
#[cfg(all(feature = "wyse", target_arch = "x86_64"))]
const STRICT_CALLS: [u32; 4] = [0, 1, 60, 15];
#[cfg(not(all(feature = "wyse", target_arch = "x86_64")))]
const STRICT_CALLS: [u32; 4] = [63, 64, 93, 139];
const CACHED: usize = 1088;
const LOG_PER_SECOND: u32 = 20;

pub(super) struct Filter {
    code: Vec<bpf::Insn>,
    log: bool,
    allow: [u64; CACHED / 64],
}

impl Filter {
    fn new(code: Vec<bpf::Insn>, log: bool) -> Self {
        let mut allow = [0u64; CACHED / 64];
        let mut data = [0u32; bpf::WORDS];
        data[1] = AUDIT_ARCH;
        for nr in 0..CACHED {
            data[0] = nr as u32;
            if bpf::probe(&code, &data).is_some_and(|r| r & ACTION == RET_ALLOW) {
                allow[nr / 64] |= 1 << (nr % 64);
            }
        }
        Filter { code, log, allow }
    }

    fn run(&self, data: &[u32; bpf::WORDS]) -> u32 {
        let nr = data[0] as usize;
        if nr < CACHED && self.allow[nr / 64] & (1 << (nr % 64)) != 0 {
            return RET_ALLOW;
        }
        bpf::run(&self.code, data)
    }
}

#[derive(Clone, Default)]
pub(super) struct Seccomp {
    mode: u8,
    pub(super) nnp: bool,
    chain: Chain,
    memo: Option<[u32; bpf::WORDS]>,
}

impl Seccomp {
    #[inline]
    pub(super) fn on(&self) -> bool {
        self.mode != 0
    }

    fn quiet(&self) -> bool {
        self.mode == 0 && !self.nnp
    }

    pub(super) fn fast(&self) -> (bool, Option<Chain>) {
        match self.mode {
            0 => (false, None),
            MODE_FILTER => (false, Some(self.chain.clone())),
            _ => (true, None),
        }
    }
}

pub(super) fn allows(chain: &[Arc<Filter>], task: &mut Task) -> bool {
    let d = data(task);
    chain.iter().all(|f| f.run(&d) & ACTION == RET_ALLOW)
}

pub(super) type Chain = Arc<Vec<Arc<Filter>>>;

pub(super) enum Verdict {
    Run,
    Value(i64),
    Trap([u8; SIGINFO]),
    Kill(u32, bool),
}

fn data(task: &mut Task) -> [u32; bpf::WORDS] {
    let r = task.regs();
    // On the x86_64 port the dispatcher sees the call rewritten into the
    // arm64 number and argument order; a filter written against the x86
    // table must see the call the program made.
    #[cfg(all(feature = "wyse", target_arch = "x86_64"))]
    let (nr, args) = r.x86_syscall_view().unwrap_or((r.x[8], [r.x[0], r.x[1], r.x[2], r.x[3], r.x[4], r.x[5]]));
    #[cfg(not(all(feature = "wyse", target_arch = "x86_64")))]
    let (nr, args) = (r.x[8], [r.x[0], r.x[1], r.x[2], r.x[3], r.x[4], r.x[5]]);
    let mut d = [0u32; bpf::WORDS];
    d[0] = nr as u32;
    d[1] = AUDIT_ARCH;
    d[2] = r.pc as u32;
    d[3] = (r.pc >> 32) as u32;
    for (k, a) in args.iter().enumerate() {
        d[4 + 2 * k] = *a as u32;
        d[5 + 2 * k] = (*a >> 32) as u32;
    }
    d
}

fn pc_of(d: &[u32; bpf::WORDS]) -> u64 {
    d[2] as u64 | (d[3] as u64) << 32
}

fn sigsys(d: &[u32; bpf::WORDS], errno: u32) -> [u8; SIGINFO] {
    let mut b = [0u8; SIGINFO];
    b[0..4].copy_from_slice(&SIGSYS.to_le_bytes());
    b[4..8].copy_from_slice(&errno.to_le_bytes());
    b[8..12].copy_from_slice(&SYS_SECCOMP.to_le_bytes());
    b[16..24].copy_from_slice(&pc_of(d).to_le_bytes());
    b[24..28].copy_from_slice(&d[0].to_le_bytes());
    b[28..32].copy_from_slice(&d[1].to_le_bytes());
    b
}

static LOGGED: SpinLock<(u64, u32, u32)> = SpinLock::new((0, 0, 0));

fn log(name: &str, tid: u32, what: &str, d: &[u32; bpf::WORDS]) {
    let now = timer::now();
    let mut l = LOGGED.lock();
    if now.saturating_sub(l.0) >= timer::us_to_ticks(1_000_000) {
        if l.2 > 0 {
            println!("seccomp: {} more messages were not shown", l.2);
        }
        *l = (now, 0, 0);
    }
    if l.1 >= LOG_PER_SECOND {
        l.2 += 1;
        return;
    }
    l.1 += 1;
    drop(l);
    println!("{name}[{tid}]: seccomp {what}: system call {} at pc {:#x}", d[0] as i32, pc_of(d));
}

pub(super) fn enter(s: &mut Seccomp, task: &mut Task, name: &str, tid: u32, retry: bool) -> Verdict {
    let d = data(task);
    if s.mode == MODE_STRICT {
        if STRICT_CALLS.contains(&d[0]) {
            return Verdict::Run;
        }
        log(name, tid, "strict mode kill", &d);
        return Verdict::Kill(SIGKILL, true);
    }
    if retry && s.memo == Some(d) {
        return Verdict::Run;
    }
    let (mut best, mut flagged) = (RET_ALLOW, false);
    for f in s.chain.iter().rev() {
        let r = f.run(&d);
        if ((r & ACTION) as i32) < ((best & ACTION) as i32) {
            best = r;
            flagged = f.log;
        }
    }
    let data = best & DATA;
    let (verdict, what, logged) = match best & ACTION {
        RET_ALLOW => {
            s.memo = Some(d);
            return Verdict::Run;
        }
        RET_LOG => {
            s.memo = Some(d);
            (Verdict::Run, "log", true)
        }
        RET_ERRNO => (Verdict::Value(-(data.min(MAX_ERRNO) as i64)), "errno", flagged),
        RET_TRAP => (Verdict::Trap(sigsys(&d, data)), "trap", flagged),
        RET_TRACE => (Verdict::Value(ENOSYS), "trace", flagged),
        RET_USER_NOTIF => (Verdict::Value(ENOSYS), "user_notif", flagged),
        RET_KILL_THREAD => (Verdict::Kill(SIGSYS, true), "kill_thread", true),
        _ => (Verdict::Kill(SIGSYS, false), "kill_process", true),
    };
    if logged {
        log(name, tid, what, &d);
    }
    verdict
}

fn strict(tid: u32, s: &mut Seccomp) -> i64 {
    if s.mode == MODE_FILTER {
        return EINVAL;
    }
    s.mode = MODE_STRICT;
    publish(tid, s);
    0
}

fn program(task: &Task, s: &Seccomp, admin: &Local, table: &Table, at: u64) -> Result<Vec<bpf::Insn>, i64> {
    let head = task.read(at, 16).ok_or(EFAULT)?;
    let len = u16::from_le_bytes([head[0], head[1]]) as usize;
    let code = u64::from_le_bytes(head[8..16].try_into().unwrap());
    if len == 0 || len > bpf::MAX_INSNS {
        return Err(EINVAL);
    }
    if !s.nnp && !admin::capable(admin, table, CAP_SYS_ADMIN) {
        return Err(EACCES);
    }
    let raw = task.read(code, (len * bpf::INSN) as u64).ok_or(EFAULT)?;
    let code = bpf::decode(&raw);
    if !bpf::check(&code) {
        return Err(EINVAL);
    }
    Ok(code)
}

fn ancestor(of: &Seccomp, s: &Seccomp) -> bool {
    match s.mode {
        0 => true,
        MODE_FILTER => s.chain.len() <= of.chain.len() && s.chain.iter().zip(of.chain.iter()).all(|(a, b)| Arc::ptr_eq(a, b)),
        _ => false,
    }
}

fn filter(task: &Task, (tid, me): (u32, &mut Seccomp), admin: &Local, table: &Table, flags: u64, at: u64, others: &mut [(u32, &mut Seccomp)]) -> i64 {
    if flags & !FLAGS != 0 {
        return EINVAL;
    }
    let code = match program(task, me, admin, table, at) {
        Ok(c) => c,
        Err(e) => return e,
    };
    if me.mode == MODE_STRICT {
        return EINVAL;
    }
    let path = me.chain.iter().map(|f| f.code.len() + PATH_COST).sum::<usize>() + code.len();
    if path > PATH_MAX {
        return ENOMEM;
    }
    if flags & FLAG_TSYNC != 0
        && let Some((other, _)) = others.iter().find(|(_, o)| !ancestor(me, o))
    {
        return if flags & FLAG_TSYNC_ESRCH != 0 { ESRCH } else { *other as i64 };
    }
    Arc::make_mut(&mut me.chain).push(Arc::new(Filter::new(code, flags & FLAG_LOG != 0)));
    me.mode = MODE_FILTER;
    me.memo = None;
    publish(tid, me);
    if flags & FLAG_TSYNC != 0 {
        for (other, o) in others.iter_mut() {
            o.chain.clone_from(&me.chain);
            o.mode = MODE_FILTER;
            o.nnp |= me.nnp;
            publish(*other, o);
        }
    }
    0
}

pub(super) fn call(task: &mut Task, me: (u32, &mut Seccomp), admin: &Local, table: &Table, [op, flags, at]: [u64; 3], others: &mut [(u32, &mut Seccomp)]) -> i64 {
    match op {
        SET_MODE_STRICT if flags != 0 || at != 0 => EINVAL,
        SET_MODE_STRICT => strict(me.0, me.1),
        SET_MODE_FILTER => filter(task, me, admin, table, flags, at, others),
        GET_ACTION_AVAIL if flags != 0 => EINVAL,
        GET_ACTION_AVAIL => match task.read(at, 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])) {
            None => EFAULT,
            Some(RET_KILL_PROCESS | RET_KILL_THREAD | RET_TRAP | RET_ERRNO | RET_TRACE | RET_LOG | RET_ALLOW) => 0,
            Some(_) => EOPNOTSUPP,
        },
        GET_NOTIF_SIZES if flags != 0 => EINVAL,
        GET_NOTIF_SIZES => {
            let b: Vec<u8> = NOTIF_SIZES.iter().flat_map(|n| n.to_le_bytes()).collect();
            if task.write(at, &b) { 0 } else { EFAULT }
        }
        _ => EINVAL,
    }
}

pub(super) fn prctl_option(option: u64) -> bool {
    matches!(option, PR_GET_SECCOMP | PR_SET_SECCOMP | PR_SET_NO_NEW_PRIVS | PR_GET_NO_NEW_PRIVS)
}

pub(super) fn prctl(task: &Task, (tid, me): (u32, &mut Seccomp), admin: &Local, table: &Table, [option, a2, a3, a4, a5]: [u64; 5]) -> i64 {
    match option {
        PR_GET_SECCOMP => me.mode as i64,
        PR_SET_SECCOMP if a2 == MODE_STRICT as u64 => strict(tid, me),
        PR_SET_SECCOMP if a2 == MODE_FILTER as u64 => filter(task, (tid, me), admin, table, 0, a3, &mut []),
        PR_SET_NO_NEW_PRIVS if a2 == 1 && a3 | a4 | a5 == 0 => {
            me.nnp = true;
            publish(tid, me);
            0
        }
        PR_GET_NO_NEW_PRIVS if a2 | a3 | a4 | a5 == 0 => me.nnp as i64,
        _ => EINVAL,
    }
}

static SEEN: SpinLock<Vec<(u32, u8, usize, bool)>> = SpinLock::new(Vec::new());

fn live(tid: u32) -> bool {
    process::exists(tid) || super::threads::group_of(tid).is_some()
}

pub(super) fn publish(tid: u32, s: &Seccomp) {
    let mut seen = SEEN.lock();
    seen.retain(|e| e.0 != tid && live(e.0));
    if !s.quiet() {
        seen.push((tid, s.mode, s.chain.len(), s.nnp));
    }
}

pub(super) fn inherit(tid: u32, s: &Seccomp) {
    if !s.quiet() {
        publish(tid, s);
    }
}

pub fn status(pid: u32) -> String {
    let (mode, filters, nnp) = SEEN.lock().iter().find(|e| e.0 == pid).map_or((0, 0, false), |e| (e.1, e.2, e.3));
    format!("NoNewPrivs:\t{}\nSeccomp:\t{mode}\nSeccomp_filters:\t{filters}\n", nnp as u8)
}
