use crate::smp;
use crate::syscall::{Call, EFAULT, EINVAL, ESRCH};
use crate::task::Task;

const MASK_BYTES: u64 = 8;

pub(super) fn app_usable() -> u64 {
    match smp::runner_mask() {
        0 => 1,
        r => r,
    }
}

pub(super) fn effective(mask: u64, usable: u64) -> u64 {
    match mask & usable {
        0 => usable,
        m => m,
    }
}

pub(super) fn read(task: &Task, len: u64, at: u64, usable: u64) -> Result<u64, i64> {
    let n = len.min(MASK_BYTES);
    let Some(raw) = task.read(at, n) else { return Err(EFAULT) };
    let mut bytes = [0u8; MASK_BYTES as usize];
    bytes[..raw.len()].copy_from_slice(&raw);
    let mask = u64::from_le_bytes(bytes) & usable;
    if mask == 0 { Err(EINVAL) } else { Ok(mask) }
}

pub(super) fn write(task: &mut Task, mask: u64, len: u64, at: u64, usable: u64) -> i64 {
    if len < MASK_BYTES || !len.is_multiple_of(MASK_BYTES) {
        return EINVAL;
    }
    if task.write(at, &effective(mask, usable).to_le_bytes()) { MASK_BYTES as i64 } else { EFAULT }
}

pub(super) fn own(task: &mut Task, call: Call, pid: u64, len: u64, at: u64, usable: u64) -> i64 {
    if pid as u32 != 0 {
        return ESRCH;
    }
    match call {
        Call::SchedSetaffinity => match read(task, len, at, usable) {
            Ok(mask) => {
                task.set_affinity(mask);
                0
            }
            Err(e) => e,
        },
        _ => write(task, task.affinity(), len, at, usable),
    }
}

pub(super) fn other(caller: &mut Task, target: &mut Task, call: Call, len: u64, at: u64, usable: u64) -> i64 {
    match call {
        Call::SchedSetaffinity => match read(caller, len, at, usable) {
            Ok(mask) => {
                target.set_affinity(mask);
                0
            }
            Err(e) => e,
        },
        _ => write(caller, target.affinity(), len, at, usable),
    }
}
