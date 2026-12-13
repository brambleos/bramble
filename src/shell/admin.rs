use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use super::Action;
use super::commands::Ctx;
use super::files::{self, Table};
use crate::fs::FileSystem;
use crate::fs::part;
use crate::sync::SpinLock;
use crate::syscall::{self, EFAULT, EINVAL, EPERM, TIMESPEC};
use crate::task::Task;
use crate::vfs::{self, Error, Top};
use crate::{block, clock, fs, println, process, ramfs};

const NANOS: u64 = 1_000_000_000;
const EBUSY: i64 = -16;
const ENODEV: i64 = -19;
const ENOTBLK: i64 = -15;
const EACCES: i64 = -13;
const ENOMEM: i64 = -12;
const EAGAIN: i64 = -11;
const EOPNOTSUPP: i64 = -95;

const CAP_IPC_LOCK: u32 = 14;
const CAP_SYS_CHROOT: u32 = 18;
const CAP_SYS_ADMIN: u32 = 21;
const CAP_SYS_BOOT: u32 = 22;
const CAP_SYS_NICE: u32 = 23;
const CAP_SYS_RESOURCE: u32 = 24;
const CAP_SYS_TIME: u32 = 25;
const CAP_ALL: u64 = (1 << 41) - 1;
const CAP_V1: u32 = 0x1998_0330;
const CAP_V2: u32 = 0x2007_1026;
const CAP_V3: u32 = 0x2008_0522;

const MS_RDONLY: u64 = 1;
const MS_REMOUNT: u64 = 32;
const MS_BIND: u64 = 4096;
const MS_MOVE: u64 = 8192;
const MS_PROPAGATION: u64 = (1 << 17) | (1 << 18) | (1 << 19) | (1 << 20);
const MS_MGC_MSK: u64 = 0xffff_0000;
const MS_MGC_VAL: u64 = 0xc0ed_0000;
const MNT_FORCE: u64 = 1;
const MNT_DETACH: u64 = 2;
const MNT_EXPIRE: u64 = 4;
const UMOUNT_NOFOLLOW: u64 = 8;

const MAGIC1: u64 = 0xfee1_dead;
const MAGIC2: [u64; 4] = [672_274_793, 85_072_278, 369_367_448, 537_993_216];
const RB_RESTART: u32 = 0x0123_4567;
const RB_HALT: u32 = 0xcdef_0123;
const RB_POWER_OFF: u32 = 0x4321_fedc;
const RB_RESTART2: u32 = 0xa1b2_c3d4;
const RB_CAD_ON: u32 = 0x89ab_cdef;
const RB_CAD_OFF: u32 = 0;
const RB_SW_SUSPEND: u32 = 0xd000_fce2;

const CLOCK_REALTIME: u64 = 0;
const TIMEX: u64 = 208;
const ADJ_OFFSET: u32 = 0x0001;
const ADJ_FREQUENCY: u32 = 0x0002;
const ADJ_MAXERROR: u32 = 0x0004;
const ADJ_ESTERROR: u32 = 0x0008;
const ADJ_STATUS: u32 = 0x0010;
const ADJ_TIMECONST: u32 = 0x0020;
const ADJ_TAI: u32 = 0x0080;
const ADJ_SETOFFSET: u32 = 0x0100;
const ADJ_MICRO: u32 = 0x1000;
const ADJ_NANO: u32 = 0x2000;
const ADJ_TICK: u32 = 0x4000;
const ADJ_ADJTIME: u32 = 0x8000;
const ADJ_OFFSET_READONLY: u32 = 0x2000;
const STA_PLL: i64 = 0x0001;
const STA_UNSYNC: i64 = 0x0040;
const STA_NANO: i64 = 0x2000;
const STA_RONLY: i64 = 0xff00;
const MAXPHASE: i64 = 500_000_000;
const MAXFREQ: i64 = 500 << 16;
const PPM_SCALE: i64 = 1000 << 16;
const PHASE_LIMIT: i64 = 16_000_000;
const TIME_OK: i64 = 0;
const TIME_ERROR: i64 = 5;
const USER_HZ: i64 = 100;
const SETTOD_MAX: i64 = 8_277_292_036;

const SCHED_OTHER: u64 = 0;
const SCHED_FIFO: u64 = 1;
const SCHED_RR: u64 = 2;
const SCHED_BATCH: u64 = 3;
const SCHED_IDLE: u64 = 5;
const SCHED_RESET_ON_FORK: u64 = 0x4000_0000;
const RR_SLICE_NS: u64 = 100_000_000;
const SLICE_NS: u64 = 10_000_000;

const MCL_CURRENT: u64 = 1;
const MCL_FUTURE: u64 = 2;
const MCL_ONFAULT: u64 = 4;
const MLOCK_ONFAULT: u64 = 1;
const MEMLOCK_MAX: u64 = 8 << 20;
const PAGE: u64 = 4096;

const NAMES_FILE: &str = "names.conf";

#[derive(Clone, Default)]
pub struct Local {
    policy: u64,
    priority: u64,
    reset: bool,
    persona: u32,
    caps: Option<[u64; 3]>,
    locked: u64,
}

impl Local {
    pub fn sched(&self) -> (u64, u64, bool) {
        (self.policy, self.priority, self.reset)
    }

    pub fn exec(&mut self) {
        self.caps = None;
        self.locked = 0;
    }

    pub fn fork(&mut self) {
        if self.reset {
            self.reset = false;
            if matches!(self.policy, SCHED_FIFO | SCHED_RR) {
                self.policy = SCHED_OTHER;
                self.priority = 0;
            }
        }
        self.locked = 0;
    }
}

static CALLER: AtomicU64 = AtomicU64::new(0);
static EXPIRED: SpinLock<Vec<usize>> = SpinLock::new(Vec::new());
static NTP: SpinLock<Ntp> = SpinLock::new(Ntp { offset: 0, freq: 0, maxerror: PHASE_LIMIT, esterror: PHASE_LIMIT, status: STA_UNSYNC, constant: 2, tick: 1_000_000 / USER_HZ, tai: 0, adjust: 0 });

struct Ntp {
    offset: i64,
    freq: i64,
    maxerror: i64,
    esterror: i64,
    status: i64,
    constant: i64,
    tick: i64,
    tai: i64,
    adjust: i64,
}

pub fn set_caller(tgid: u32, tid: u32) {
    CALLER.store(((tgid as u64) << 32) | tid as u64, Ordering::Relaxed);
}

pub fn caller(ctx: &Ctx) -> (u32, u32) {
    let v = CALLER.load(Ordering::Relaxed);
    if v == 0 { (ctx.pid, ctx.pid) } else { ((v >> 32) as u32, v as u32) }
}

pub fn capable(local: &Local, table: &Table, cap: u32) -> bool {
    if table.uid() != 0 {
        return false;
    }
    local.caps.is_none_or(|c| c[0] & (1 << cap) != 0)
}

fn word(b: &[u8], at: usize) -> i64 {
    i64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

fn half(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn string(task: &Task, at: u64) -> Result<String, i64> {
    super::app::path_of(task, at).ok_or(EFAULT)
}

fn vfs_code(e: Error) -> i64 {
    match e {
        Error::Busy => EBUSY,
        Error::ReadOnly => EACCES,
        Error::Unsupported => EINVAL,
        Error::Gone => ENODEV,
        e => files::code(e),
    }
}

pub fn set_names(host: Option<&[u8]>, domain: Option<&[u8]>) {
    syscall::set_names(host, domain);
    let host = syscall::hostname();
    ramfs::put_etc("hostname", &format!("{host}\n"));
    ramfs::put_etc("hosts", &format!("127.0.0.1\tlocalhost\n127.0.1.1\t{host}\n::1\tlocalhost\n"));
    let text = format!("hostname={host}\ndomainname={}\n", syscall::domainname());
    let _ = vfs::with(|v| v.can_save() && v.save(NAMES_FILE, text.as_bytes()).is_ok());
}

pub fn load_names() {
    let Some(data) = vfs::with(|v| v.load_saved(NAMES_FILE, |d| core::str::from_utf8(d).is_ok())).flatten() else { return };
    let text = core::str::from_utf8(&data).unwrap_or("");
    let field = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)).map(|v| v.as_bytes());
    if let Some(h) = field("hostname=").filter(|h| !h.is_empty()) {
        syscall::set_names(Some(h), field("domainname="));
        let host = syscall::hostname();
        ramfs::put_etc("hostname", &format!("{host}\n"));
        ramfs::put_etc("hosts", &format!("127.0.0.1\tlocalhost\n127.0.1.1\t{host}\n::1\tlocalhost\n"));
    }
}

pub fn set_name(task: &Task, table: &Table, local: &Local, at: u64, len: u64, domain: bool) -> i64 {
    if !capable(local, table, CAP_SYS_ADMIN) {
        return EPERM;
    }
    let len = len as i32;
    if !(0..=syscall::NAME_MAX as i32).contains(&len) {
        return EINVAL;
    }
    let data = if len == 0 { Some(Vec::new()) } else { task.read(at, len as u64) };
    let Some(data) = data else { return EFAULT };
    let end = data.iter().position(|&b| b == 0).unwrap_or(data.len());
    let name = &data[..end];
    if domain { set_names(None, Some(name)) } else { set_names(Some(name), None) }
    0
}

pub fn reboot(ctx: &mut Ctx, task: &Task, table: &Table, local: &Local, [m1, m2, cmd, arg]: [u64; 4]) -> Result<i64, i32> {
    if !capable(local, table, CAP_SYS_BOOT) {
        return Ok(EPERM);
    }
    if m1 as u32 as u64 != MAGIC1 || !MAGIC2.contains(&(m2 as u32 as u64)) {
        return Ok(EINVAL);
    }
    let action = match cmd as u32 {
        RB_CAD_ON | RB_CAD_OFF => return Ok(0),
        RB_RESTART => Action::Reboot,
        RB_RESTART2 => {
            if string(task, arg).is_err() {
                return Ok(EFAULT);
            }
            Action::Reboot
        }
        RB_HALT | RB_POWER_OFF => Action::PowerOff,
        RB_SW_SUSPEND => return Ok(syscall::ENOSYS),
        _ => return Ok(EINVAL),
    };
    println!("{}", if matches!(action, Action::Reboot) { "Restarting." } else { "Shutting down." });
    vfs::sync_all();
    ctx.action = Some(action);
    Err(ctx.end(0))
}

fn timespec_ns(b: &[u8]) -> Option<u64> {
    let (sec, nsec) = (word(b, 0), word(b, 8));
    if !(0..SETTOD_MAX).contains(&sec) || !(0..NANOS as i64).contains(&nsec) {
        return None;
    }
    Some(sec as u64 * NANOS + nsec as u64)
}

pub fn clock_settime(task: &Task, table: &Table, local: &Local, id: u64, at: u64) -> i64 {
    if id != CLOCK_REALTIME {
        return EINVAL;
    }
    let Some(b) = task.read(at, TIMESPEC) else { return EFAULT };
    let Some(ns) = timespec_ns(&b) else { return EINVAL };
    if !capable(local, table, CAP_SYS_TIME) {
        return EPERM;
    }
    clock::set_ns(ns);
    0
}

pub fn settimeofday(task: &Task, table: &Table, local: &Local, tv: u64, tz: u64) -> i64 {
    let ns = if tv == 0 {
        None
    } else {
        let Some(b) = task.read(tv, 16) else { return EFAULT };
        let (sec, usec) = (word(&b, 0), word(&b, 8));
        if !(0..=1_000_000).contains(&usec) {
            return EINVAL;
        }
        let mut t = [0u8; 16];
        t[..8].copy_from_slice(&sec.to_le_bytes());
        t[8..].copy_from_slice(&(usec * 1000).to_le_bytes());
        match timespec_ns(&t) {
            Some(n) => Some(n),
            None => return EINVAL,
        }
    };
    let west = if tz == 0 {
        None
    } else {
        let Some(b) = task.read(tz, 8) else { return EFAULT };
        Some(half(&b, 0) as i32)
    };
    if !capable(local, table, CAP_SYS_TIME) {
        return EPERM;
    }
    if west.is_some_and(|w| !(-15 * 60..=15 * 60).contains(&w)) {
        return EINVAL;
    }
    if let Some(n) = ns {
        clock::set_ns(n);
    }
    0
}

pub fn adjtime(task: &mut Task, table: &Table, local: &Local, id: u64, at: u64) -> i64 {
    match id as i64 {
        0 => {}
        1..=9 | 11 => return EOPNOTSUPP,
        _ => return EINVAL,
    }
    let Some(mut b) = task.read(at, TIMEX) else { return EFAULT };
    let modes = half(&b, 0);
    let admin = capable(local, table, CAP_SYS_TIME);
    if modes & ADJ_ADJTIME != 0 {
        if modes & ADJ_OFFSET_READONLY == 0 && !admin {
            return EPERM;
        }
    } else {
        if modes != 0 && !admin {
            return EPERM;
        }
        if modes & ADJ_TICK != 0 && !(900_000 / USER_HZ..=1_100_000 / USER_HZ).contains(&word(&b, 88)) {
            return EINVAL;
        }
    }
    let shift = if modes & ADJ_SETOFFSET != 0 {
        let (sec, frac) = (word(&b, 72), word(&b, 80));
        let nano = modes & ADJ_NANO != 0;
        if frac < 0 || frac >= if nano { NANOS as i64 } else { 1_000_000 } {
            return EINVAL;
        }
        Some(sec.saturating_mul(NANOS as i64).saturating_add(if nano { frac } else { frac * 1000 }))
    } else {
        None
    };
    if modes & ADJ_FREQUENCY != 0 && !(i64::MIN / PPM_SCALE..=i64::MAX / PPM_SCALE).contains(&word(&b, 16)) {
        return EINVAL;
    }
    let mut n = NTP.lock();
    let old_adjust = n.adjust;
    if let Some(d) = shift {
        clock::set_ns(clock::now_ns().wrapping_add(d as u64));
    }
    if modes & ADJ_ADJTIME != 0 {
        if modes & ADJ_OFFSET_READONLY == 0 {
            let delta = word(&b, 8);
            clock::set_ns(clock::now_ns().wrapping_add((delta.saturating_mul(1000)) as u64));
            n.adjust = 0;
        }
    } else {
        if modes & ADJ_NANO != 0 {
            n.status |= STA_NANO;
        }
        if modes & ADJ_MICRO != 0 {
            n.status &= !STA_NANO;
        }
        if modes & ADJ_STATUS != 0 {
            n.status = (n.status & STA_RONLY) | (word(&b, 40) as i32 as i64 & !STA_RONLY);
        }
        if modes & ADJ_MAXERROR != 0 {
            n.maxerror = word(&b, 24).clamp(0, PHASE_LIMIT);
        }
        if modes & ADJ_ESTERROR != 0 {
            n.esterror = word(&b, 32).clamp(0, PHASE_LIMIT);
        }
        if modes & ADJ_TIMECONST != 0 {
            n.constant = word(&b, 48).clamp(0, 10);
        }
        if modes & ADJ_TAI != 0 && word(&b, 48) >= 0 {
            n.tai = word(&b, 48);
        }
        if modes & ADJ_FREQUENCY != 0 {
            n.freq = word(&b, 16).clamp(-MAXFREQ, MAXFREQ);
        }
        if modes & ADJ_TICK != 0 {
            n.tick = word(&b, 88);
        }
        if modes & ADJ_OFFSET != 0 && n.status & STA_PLL != 0 {
            let v = word(&b, 8);
            let ns = if n.status & STA_NANO != 0 { v } else { v.saturating_mul(1000) };
            n.offset = ns.clamp(-MAXPHASE, MAXPHASE);
        }
    }
    let nano = n.status & STA_NANO != 0;
    let now = clock::now_ns();
    let offset = if modes & ADJ_ADJTIME != 0 { old_adjust } else if nano { n.offset } else { n.offset / 1000 };
    let frac = if nano { now % NANOS } else { now % NANOS / 1000 };
    b[0..4].copy_from_slice(&modes.to_le_bytes());
    for (at, v) in [
        (8, offset),
        (16, n.freq),
        (24, n.maxerror),
        (32, n.esterror),
        (48, n.constant),
        (56, 1),
        (64, MAXFREQ),
        (72, (now / NANOS) as i64),
        (80, frac as i64),
        (88, n.tick),
        (96, 0),
        (104, 0),
        (120, 0),
        (128, 0),
        (136, 0),
        (144, 0),
        (152, 0),
    ] {
        b[at..at + 8].copy_from_slice(&v.to_le_bytes());
    }
    b[40..44].copy_from_slice(&(n.status as i32).to_le_bytes());
    b[112..116].copy_from_slice(&0i32.to_le_bytes());
    b[160..164].copy_from_slice(&(n.tai as i32).to_le_bytes());
    let state = if n.status & STA_UNSYNC != 0 { TIME_ERROR } else { TIME_OK };
    drop(n);
    if !task.write(at, &b) {
        return EFAULT;
    }
    state
}

fn valid_policy(policy: u64) -> bool {
    matches!(policy, SCHED_OTHER | SCHED_FIFO | SCHED_RR | SCHED_BATCH | SCHED_IDLE)
}

fn realtime(policy: u64) -> bool {
    matches!(policy, SCHED_FIFO | SCHED_RR)
}

pub fn priority_bound(policy: u64, max: bool) -> i64 {
    match policy {
        SCHED_FIFO | SCHED_RR => if max { 99 } else { 1 },
        SCHED_OTHER | SCHED_BATCH | SCHED_IDLE | 6 => 0,
        _ => EINVAL,
    }
}

pub fn sched_set(task: &Task, target: &mut Local, admin: bool, policy: Option<u64>, at: u64) -> i64 {
    if at == 0 {
        return EINVAL;
    }
    let Some(b) = task.read(at, 4) else { return EFAULT };
    let prio = half(&b, 0) as i32 as i64;
    let (policy, reset) = match policy.map(|p| p as u32) {
        Some(p) if (p as i32) < 0 => return EINVAL,
        Some(p) => (p as u64 & !SCHED_RESET_ON_FORK, p as u64 & SCHED_RESET_ON_FORK != 0),
        None => (target.policy, target.reset),
    };
    if !valid_policy(policy) {
        return EINVAL;
    }
    let range = if realtime(policy) { 1..=99 } else { 0..=0 };
    if !range.contains(&prio) {
        return EINVAL;
    }
    if !admin && realtime(policy) && (!realtime(target.policy) || prio as u64 > target.priority) {
        return EPERM;
    }
    if !admin && target.reset && !reset {
        return EPERM;
    }
    target.policy = policy;
    target.priority = prio as u64;
    target.reset = reset;
    0
}

pub fn sched_get(task: &mut Task, target: &Local, call: syscall::Call, at: u64) -> i64 {
    match call {
        syscall::Call::SchedGetscheduler => (target.policy | if target.reset { SCHED_RESET_ON_FORK } else { 0 }) as i64,
        syscall::Call::SchedGetparam => {
            if at == 0 {
                return EINVAL;
            }
            if task.write(at, &(target.priority as u32).to_le_bytes()) { 0 } else { EFAULT }
        }
        _ => {
            let ns = match target.policy {
                SCHED_FIFO => 0,
                SCHED_RR => RR_SLICE_NS,
                _ => SLICE_NS,
            };
            let mut out = [0u8; TIMESPEC as usize];
            out[..8].copy_from_slice(&(ns / NANOS).to_le_bytes());
            out[8..].copy_from_slice(&(ns % NANOS).to_le_bytes());
            if task.write(at, &out) { 0 } else { EFAULT }
        }
    }
}

pub fn nice_admin(local: &Local, table: &Table) -> bool {
    capable(local, table, CAP_SYS_NICE)
}

pub fn sched_on(task: &mut Task, target: &mut Local, admin: bool, call: syscall::Call, a1: u64, a2: u64) -> i64 {
    match call {
        syscall::Call::SchedSetscheduler => sched_set(task, target, admin, Some(a1), a2),
        syscall::Call::SchedSetparam => sched_set(task, target, admin, None, a1),
        _ => sched_get(task, target, call, a1),
    }
}

pub fn sched(ctx: &Ctx, task: &mut Task, table: &Table, local: &mut Local, call: syscall::Call, [pid, a1, a2]: [u64; 3]) -> i64 {
    let pid = pid as u32 as i32;
    if pid < 0 {
        return EINVAL;
    }
    let admin = capable(local, table, CAP_SYS_NICE);
    if pid != 0 && pid as u32 != caller(ctx).1 {
        let Some(p) = process::list().into_iter().find(|p| p.pid == pid as u32) else { return syscall::ESRCH };
        let set = matches!(call, syscall::Call::SchedSetscheduler | syscall::Call::SchedSetparam);
        if set && !admin && p.uid != table.uid() {
            return EPERM;
        }
        return sched_on(task, &mut Local::default(), admin, call, a1, a2);
    }
    sched_on(task, local, admin, call, a1, a2)
}

pub fn getcpu(task: &mut Task, cpu: u64, node: u64) -> i64 {
    let core = task.core() as u32;
    if cpu != 0 && !task.write(cpu, &core.to_le_bytes()) {
        return EFAULT;
    }
    if node != 0 && !task.write(node, &0u32.to_le_bytes()) {
        return EFAULT;
    }
    0
}

fn lock_range(task: &Task, at: u64, len: u64) -> Result<(u64, u64), i64> {
    let start = at & !(PAGE - 1);
    let Some(end) = at.checked_add(len).and_then(|e| e.checked_next_multiple_of(PAGE)) else { return Err(EINVAL) };
    if end < start {
        return Err(EINVAL);
    }
    if end > start && !task.covers(start, end - start) {
        return Err(ENOMEM);
    }
    Ok((start, end - start))
}

pub fn mlock(task: &Task, table: &Table, local: &mut Local, at: u64, len: u64, flags: u64) -> i64 {
    if flags & !MLOCK_ONFAULT != 0 {
        return EINVAL;
    }
    let (start, n) = match lock_range(task, at, len) {
        Ok(r) => r,
        Err(e) => return e,
    };
    if !capable(local, table, CAP_IPC_LOCK) && local.locked + n > MEMLOCK_MAX {
        return ENOMEM;
    }
    if n > 0 && !task.lock(start, n, true, flags & MLOCK_ONFAULT == 0) {
        return ENOMEM;
    }
    local.locked += n;
    0
}

pub fn munlock(task: &Task, local: &mut Local, at: u64, len: u64) -> i64 {
    match lock_range(task, at, len) {
        Ok((start, n)) => {
            if n > 0 {
                task.lock(start, n, false, false);
            }
            local.locked = local.locked.saturating_sub(n);
            0
        }
        Err(e) => e,
    }
}

pub fn mlockall(task: &Task, table: &Table, local: &mut Local, flags: u64) -> i64 {
    if flags == 0 || flags & !(MCL_CURRENT | MCL_FUTURE | MCL_ONFAULT) != 0 || flags == MCL_ONFAULT {
        return EINVAL;
    }
    if flags & MCL_CURRENT != 0 && !capable(local, table, CAP_IPC_LOCK) && task.memory() > MEMLOCK_MAX {
        return ENOMEM;
    }
    if flags & MCL_CURRENT != 0 {
        local.locked = task.memory();
    }
    task.lock_all(flags & MCL_CURRENT != 0, flags & MCL_FUTURE != 0, flags & MCL_ONFAULT == 0);
    0
}

pub fn munlockall(task: &Task, local: &mut Local) -> i64 {
    task.unlock_all();
    local.locked = 0;
    0
}

pub fn personality(local: &mut Local, persona: u64) -> i64 {
    let old = local.persona;
    if persona as u32 != u32::MAX {
        local.persona = persona as u32;
    }
    old as i64
}

fn cap_version(task: &mut Task, at: u64) -> Result<usize, i64> {
    let b = task.read(at, 4).ok_or(EFAULT)?;
    match half(&b, 0) {
        CAP_V1 => Ok(1),
        CAP_V2 | CAP_V3 => Ok(2),
        _ => {
            if !task.write(at, &CAP_V3.to_le_bytes()) {
                return Err(EFAULT);
            }
            Err(EINVAL)
        }
    }
}

fn caps_of(local: &Local, table: &Table) -> [u64; 3] {
    if table.uid() != 0 {
        return [0; 3];
    }
    local.caps.unwrap_or([CAP_ALL, CAP_ALL, 0])
}

pub fn capget(ctx: &Ctx, task: &mut Task, table: &Table, local: &Local, head: u64, data: u64) -> i64 {
    let words = match cap_version(task, head) {
        Ok(n) => n,
        Err(e) if data == 0 && e == EINVAL => return 0,
        Err(e) => return e,
    };
    if data == 0 {
        return 0;
    }
    let Some(b) = task.read(head + 4, 4) else { return EFAULT };
    let pid = half(&b, 0) as i32;
    if pid < 0 {
        return EINVAL;
    }
    let sets = if pid == 0 || pid as u32 == caller(ctx).1 || pid as u32 == caller(ctx).0 {
        caps_of(local, table)
    } else {
        match process::list().into_iter().find(|p| p.pid == pid as u32) {
            Some(p) if p.uid == 0 => [CAP_ALL, CAP_ALL, 0],
            Some(_) => [0; 3],
            None => return syscall::ESRCH,
        }
    };
    let mut out = Vec::new();
    for w in 0..words {
        for s in sets {
            out.extend_from_slice(&((s >> (32 * w)) as u32).to_le_bytes());
        }
    }
    if task.write(data, &out) { 0 } else { EFAULT }
}

pub fn capset(ctx: &Ctx, task: &mut Task, table: &Table, local: &mut Local, head: u64, data: u64) -> i64 {
    let words = match cap_version(task, head) {
        Ok(n) => n,
        Err(e) => return e,
    };
    let Some(b) = task.read(head + 4, 4) else { return EFAULT };
    let pid = half(&b, 0) as i32;
    if pid != 0 && pid as u32 != caller(ctx).1 {
        return EPERM;
    }
    let Some(raw) = task.read(data, 12 * words as u64) else { return EFAULT };
    let mut sets = [0u64; 3];
    for w in 0..words {
        for (i, s) in sets.iter_mut().enumerate() {
            *s |= (half(&raw, w * 12 + i * 4) as u64) << (32 * w);
        }
    }
    let old = caps_of(local, table);
    let [effective, permitted, inheritable] = sets;
    if inheritable & !(old[2] | old[1]) != 0 || permitted & !old[1] != 0 || effective & !permitted != 0 {
        return EPERM;
    }
    if table.uid() == 0 {
        local.caps = Some([effective & CAP_ALL, permitted & CAP_ALL, inheritable & CAP_ALL]);
    }
    0
}

pub fn chroot(task: &Task, table: &mut Table, local: &Local, at: u64) -> i64 {
    let Some(path) = super::app::path_of(task, at) else { return EFAULT };
    if path.is_empty() {
        return syscall::ENOENT;
    }
    let admin = capable(local, table, CAP_SYS_CHROOT);
    let before = table.root.clone();
    let r = table.chroot(&path);
    if r == 0 && !admin {
        table.root = before;
        return EPERM;
    }
    r
}

fn parse_size(text: &str, total: u64) -> Option<u64> {
    let (num, unit) = text.split_at(text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len()));
    let n: u64 = num.parse().ok()?;
    Some(match unit {
        "" => n,
        "k" | "K" => n << 10,
        "m" | "M" => n << 20,
        "g" | "G" => n << 30,
        "%" => total / 100 * n.min(100),
        _ => return None,
    })
}

fn tmpfs(data: &str, owner: (u32, u32)) -> Result<(Box<dyn FileSystem>, block::Info), i64> {
    let total = process::machine().1.max(64 << 20);
    let mut size = total / 2;
    let mut mode = 0o1777u32;
    let (mut uid, mut gid) = owner;
    for opt in data.split(',').filter(|o| !o.is_empty()) {
        let (k, v) = opt.split_once('=').unwrap_or((opt, ""));
        match k {
            "size" => size = parse_size(v, total).ok_or(EINVAL)?,
            "mode" => mode = u32::from_str_radix(v, 8).map_err(|_| EINVAL)? & 0o7777,
            "uid" => uid = v.parse().map_err(|_| EINVAL)?,
            "gid" => gid = v.parse().map_err(|_| EINVAL)?,
            "nr_inodes" | "nr_blocks" | "huge" | "mpol" | "inode64" | "noswap" | "rw" | "ro" | "nosuid" | "nodev" | "noexec" | "relatime" | "noatime" => {}
            _ => return Err(EINVAL),
        }
    }
    let size = size.clamp(1 << 20, total);
    let handle = block::ram("tmpfs", size);
    let info = handle.info.clone();
    let blocks = info.blocks;
    let dev = fs::bfs::Dev::new(handle, &[(0, blocks)]).map_err(|_| ENOMEM)?;
    fs::bfs::format(&dev, "tmpfs").map_err(|_| ENOMEM)?;
    let mut made = fs::bfs::mount(dev, false).map_err(|_| ENOMEM)?;
    let root = made.root();
    let _ = made.set_mode(root, mode);
    let _ = made.set_owner(root, uid, gid);
    let _ = made.sync();
    Ok((made, info))
}

pub(super) fn find_block(source: &str) -> Option<(block::Info, Option<u32>)> {
    let name = source.strip_prefix("/dev/")?;
    let list = block::list();
    if let Some(i) = list.iter().find(|i| i.name == name) {
        return Some((i.clone(), None));
    }
    let digits = name.len() - name.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    if digits == 0 {
        return None;
    }
    let (base, num) = name.split_at(name.len() - digits);
    let index: u32 = num.parse().ok()?;
    let base = match base.strip_suffix('p') {
        Some(b) if b.ends_with(|c: char| c.is_ascii_digit()) => b,
        _ if base.ends_with(|c: char| c.is_ascii_digit()) => return None,
        _ => base,
    };
    list.iter().find(|i| i.name == base).map(|i| (i.clone(), Some(index)))
}

fn open_disk(info: &block::Info, index: Option<u32>, kind: &str, read_only: bool) -> Result<Box<dyn FileSystem>, i64> {
    let handle = block::open(info.id).ok_or(ENODEV)?;
    let (start, blocks) = match index {
        None => (0, info.blocks),
        Some(n) => {
            let parts = part::scan(&handle);
            let p = parts.iter().find(|p| p.index == n).ok_or(ENODEV)?;
            (p.start, p.blocks)
        }
    };
    if kind == "bfs" {
        let spb = (fs::bfs::BS / info.block_size.max(1)).max(1) as u64;
        let dev = fs::bfs::Dev::new(handle, &[(start, blocks / spb * spb)]).map_err(|_| EINVAL)?;
        return fs::bfs::mount(dev, read_only).map_err(|_| EINVAL);
    }
    let mut first = alloc::vec![0u8; info.block_size.max(512)];
    handle.read(start, &mut first).map_err(|_| syscall::EIO)?;
    let exfat = fs::exfat::probe(&first);
    if (kind == "exfat") != exfat || (!exfat && !fs::fat::probe(&first)) {
        return Err(EINVAL);
    }
    fs::mount_any(handle, start, blocks, read_only).map_err(|_| EINVAL)
}

pub fn mount(task: &Task, table: &Table, local: &Local, [src, target, kind, flags, data]: [u64; 5]) -> i64 {
    let flags = if flags & MS_MGC_MSK == MS_MGC_VAL { flags & !MS_MGC_MSK } else { flags };
    let source = if src == 0 { None } else {
        match string(task, src) {
            Ok(s) => Some(s),
            Err(e) => return e,
        }
    };
    let kind = if kind == 0 { None } else {
        match string(task, kind) {
            Ok(s) => Some(s),
            Err(e) => return e,
        }
    };
    let data = if data == 0 { String::new() } else {
        match string(task, data) {
            Ok(s) => s,
            Err(e) => return e,
        }
    };
    let Ok(target) = string(task, target) else { return EFAULT };
    let real = files::real_path(table, &target);
    let found = vfs::with(|v| v.resolve(vfs::ROOT, &real).map(|id| (id, v.node(id).is_some_and(|n| n.is_dir()))));
    let (point, is_dir) = match found {
        Some(Ok(p)) => p,
        Some(Err(e)) => return vfs_code(e),
        None => return EBUSY,
    };
    if !capable(local, table, CAP_SYS_ADMIN) {
        return EPERM;
    }
    let top = || vfs::with(|v| v.top_at(vfs::ROOT, &real, true).ok().flatten()).flatten();
    if flags & MS_REMOUNT != 0 {
        let Some(Top::Mount(root)) = top() else { return EINVAL };
        if flags & MS_BIND != 0 {
            return 0;
        }
        return match vfs::with(|v| v.remount(root, flags & MS_RDONLY != 0)) {
            Some(Ok(())) => 0,
            Some(Err(e)) => vfs_code(e),
            None => EBUSY,
        };
    }
    if flags & MS_PROPAGATION != 0 && flags & MS_BIND == 0 {
        return if top().is_some() || point == vfs::ROOT { 0 } else { EINVAL };
    }
    if flags & MS_MOVE != 0 {
        return EINVAL;
    }
    if flags & MS_BIND != 0 {
        let Some(from) = source.filter(|s| !s.is_empty()) else { return EINVAL };
        let from = files::real_path(table, &from);
        return match vfs::with(|v| v.resolve(vfs::ROOT, &from).and_then(|s| v.bind(point, s))) {
            Some(Ok(())) => 0,
            Some(Err(e)) => vfs_code(e),
            None => EBUSY,
        };
    }
    let Some(kind) = kind else { return EINVAL };
    if !is_dir {
        return syscall::ENOTDIR;
    }
    if point == vfs::ROOT {
        return EBUSY;
    }
    let read_only = flags & MS_RDONLY != 0;
    let (made, info, fstype) = match kind.as_str() {
        "tmpfs" | "ramfs" => match tmpfs(&data, (0, 0)) {
            Ok((f, i)) => (f, i, Some(if kind == "ramfs" { "ramfs" } else { "tmpfs" })),
            Err(e) => return e,
        },
        "vfat" | "msdos" | "fat" | "exfat" | "bfs" | "bramblefs" => {
            let Some(source) = source else { return syscall::ENOENT };
            let Some((info, index)) = find_block(&source) else {
                let real = files::real_path(table, &source);
                return match vfs::with(|v| v.resolve(vfs::ROOT, &real)) {
                    Some(Ok(_)) => ENOTBLK,
                    _ => syscall::ENOENT,
                };
            };
            if vfs::with(|v| v.block_in_use(info.id)).unwrap_or(true) {
                return EBUSY;
            }
            if info.read_only && !read_only {
                return EACCES;
            }
            let wanted = match kind.as_str() {
                "exfat" => "exfat",
                "bfs" | "bramblefs" => "bfs",
                _ => "vfat",
            };
            match open_disk(&info, index, wanted, read_only) {
                Ok(f) => (f, info, None),
                Err(e) => return e,
            }
        }
        _ => return ENODEV,
    };
    match vfs::with(|v| v.mount_on(made, point, &info, read_only, fstype)) {
        Some(Ok(_)) => 0,
        Some(Err(e)) => vfs_code(e),
        None => EBUSY,
    }
}

pub fn umount(task: &mut Task, table: &Table, local: &Local, at: u64, flags: u64) -> i64 {
    if flags & !(MNT_FORCE | MNT_DETACH | MNT_EXPIRE | UMOUNT_NOFOLLOW) != 0 {
        return EINVAL;
    }
    let Ok(target) = string(task, at) else { return EFAULT };
    let real = files::real_path(table, &target);
    let follow = flags & UMOUNT_NOFOLLOW == 0;
    let top = match vfs::with(|v| v.top_at(vfs::ROOT, &real, follow)) {
        Some(Ok(t)) => t,
        Some(Err(e)) => return vfs_code(e),
        None => return EBUSY,
    };
    let point = real.trim_end_matches('/');
    let share = crate::netfs::mounts().into_iter().find(|m| m.point == point);
    if let Some(m) = share {
        if !capable(local, table, CAP_SYS_ADMIN) && m.owner != table.uid() {
            return EPERM;
        }
        return match crate::netfs::unmount(point, if capable(local, table, CAP_SYS_ADMIN) { 0 } else { table.uid() }) {
            Ok(_) => 0,
            Err(e) => {
                println!("umount: {}", e.text);
                EBUSY
            }
        };
    }
    if !capable(local, table, CAP_SYS_ADMIN) {
        return EPERM;
    }
    let root = match top {
        Some(Top::Bind(p)) => {
            if flags & MNT_EXPIRE != 0 {
                return EAGAIN;
            }
            return match vfs::with(|v| v.unbind(p)) {
                Some(Ok(())) => 0,
                Some(Err(e)) => vfs_code(e),
                None => EBUSY,
            };
        }
        Some(Top::Mount(root)) => root,
        None => return EINVAL,
    };
    match vfs::with(|v| v.is_system(root)).flatten() {
        None => return EINVAL,
        Some(true) => return EBUSY,
        Some(false) => {}
    }
    if flags & MNT_EXPIRE != 0 {
        if flags & (MNT_FORCE | MNT_DETACH) != 0 {
            return EINVAL;
        }
        let mut e = EXPIRED.lock();
        if !e.contains(&root) {
            e.push(root);
            return EAGAIN;
        }
        e.retain(|&r| r != root);
    }
    let seen = crate::block::completions();
    match vfs::with(|v| v.unmount_ready(root)) {
        None => return crate::shell::files::BLOCK,
        Some(Some(until)) => {
            task.defer((until, seen));
            return crate::shell::files::BLOCK;
        }
        Some(None) => {}
    }
    match vfs::with(|v| v.unmount(root, flags & MNT_DETACH != 0)) {
        Some(Ok(_)) => {
            EXPIRED.lock().retain(|&r| r != root);
            0
        }
        Some(Err(e)) => vfs_code(e),
        None => EBUSY,
    }
}

pub fn mq_admin(local: &Local, table: &Table) -> bool {
    capable(local, table, CAP_SYS_RESOURCE)
}
