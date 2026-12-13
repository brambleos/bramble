use super::app::State;
use super::files::Table;
use crate::syscall::{EFAULT, EINVAL, EPERM};
use crate::task::Task;

const VER0: u32 = 48;
const VER1: u32 = 56;
const E2BIG: i64 = -7;
const EOPNOTSUPP: i64 = -95;
const SCHED_DEADLINE: u32 = 6;
const RESET_ON_FORK: u64 = 0x01;
const KEEP_POLICY: u64 = 0x08;
const KEEP_PARAMS: u64 = 0x10;
const UTIL_CLAMP: u64 = 0x20 | 0x40;
const KNOWN: u64 = RESET_ON_FORK | 0x02 | 0x04 | KEEP_POLICY | KEEP_PARAMS | UTIL_CLAMP;
const SCHED_RESET_ON_FORK: u64 = 0x4000_0000;

fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

pub(super) fn set(task: &mut Task, state: &mut State, table: &Table, admin: bool, at: u64, flags: u64) -> i64 {
    if flags != 0 || at == 0 {
        return EINVAL;
    }
    let Some(head) = task.read(at, 4) else { return EFAULT };
    let size = match word(&head, 0) {
        0 => VER0,
        s if s < VER0 => {
            task.write(at, &VER1.to_le_bytes());
            return E2BIG;
        }
        s => s.min(VER1),
    };
    let Some(b) = task.read(at, size as u64) else { return EFAULT };
    let policy = word(&b, 4);
    let sflags = u64::from_le_bytes(b[8..16].try_into().unwrap());
    let nice = word(&b, 16) as i32;
    if sflags & !KNOWN != 0 {
        return EINVAL;
    }
    if sflags & UTIL_CLAMP != 0 {
        return EOPNOTSUPP;
    }
    if policy == SCHED_DEADLINE {
        return EPERM;
    }
    if sflags & KEEP_POLICY == 0 && sflags & KEEP_PARAMS == 0 {
        let reset = if sflags & RESET_ON_FORK != 0 { SCHED_RESET_ON_FORK } else { 0 };
        let r = super::admin::sched_set(task, &mut state.admin, admin, Some(policy as u64 | reset), at + 20);
        if r != 0 {
            return r;
        }
    }
    let (now, ..) = state.admin.sched();
    if !matches!(now, 1 | 2) && sflags & KEEP_PARAMS == 0 && super::app::setpriority(state, table, 0, nice as i64 as u64) != 0 {
        return EPERM;
    }
    0
}

pub(super) fn get(task: &mut Task, state: &State, at: u64, size: u64, flags: u64) -> i64 {
    if flags != 0 || at == 0 || size < VER0 as u64 || size > 4096 {
        return EINVAL;
    }
    let size = size.min(VER1 as u64) as usize;
    let (policy, priority, reset) = state.admin.sched();
    let mut b = [0u8; VER1 as usize];
    b[0..4].copy_from_slice(&(size as u32).to_le_bytes());
    b[4..8].copy_from_slice(&(policy as u32).to_le_bytes());
    b[8..16].copy_from_slice(&(if reset { RESET_ON_FORK } else { 0 }).to_le_bytes());
    b[16..20].copy_from_slice(&state.nice.to_le_bytes());
    b[20..24].copy_from_slice(&(priority as u32).to_le_bytes());
    b[52..56].copy_from_slice(&1024u32.to_le_bytes());
    if task.write(at, &b[..size]) { 0 } else { EFAULT }
}
