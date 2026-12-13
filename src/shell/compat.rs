use alloc::string::String;

use super::files;
use crate::syscall::{self, EFAULT, EINVAL, ENOSYS};
use crate::task::Task;

pub(super) fn path_of(task: &Task, ptr: u64) -> Option<String> {
    let path = super::app::path_of(task, ptr)?;
    Some(if task.compat() { crate::compat::redirect(path) } else { path })
}

const GETTIMEOFDAY: u64 = 169;
pub(super) const SIGQUEUE: u64 = 138;
const READAHEAD: u64 = 213;
const IOPRIO_SET: u64 = 30;
const IOPRIO_GET: u64 = 31;
const IOPRIO_DEFAULT: i64 = (2 << 13) | 4;
const FCHMODAT2: u64 = 452;
const SENDMMSG: u64 = 269;
const MMSGHDR: u64 = 64;
const MSG_LEN_AT: u64 = 56;
const UIO_MAXIOV: u64 = 1024;

pub(super) fn call(task: &mut Task, table: &mut files::Table, n: u64, a: [u64; 6]) -> i64 {
    match n {
        GETTIMEOFDAY => gettimeofday(task, a[0], a[1]),
        FCHMODAT2 => match path_of(task, a[1]) {
            Some(path) => files::chmod_at(table, a[0] as u32 as i32 as i64, &path, a[2], a[3]),
            None => EFAULT,
        },
        SENDMMSG => sendmmsg(task, table, a[0], a[1], a[2], a[3]),
        READAHEAD | IOPRIO_SET => 0,
        IOPRIO_GET => IOPRIO_DEFAULT,
        _ => ENOSYS,
    }
}

fn gettimeofday(task: &mut Task, tv: u64, tz: u64) -> i64 {
    let Some(now) = syscall::clock(0) else { return EINVAL };
    let sec = u64::from_le_bytes(now[..8].try_into().unwrap());
    let usec = u64::from_le_bytes(now[8..16].try_into().unwrap()) / 1000;
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&sec.to_le_bytes());
    out[8..].copy_from_slice(&usec.to_le_bytes());
    if tv != 0 && !task.write(tv, &out) {
        return EFAULT;
    }
    if tz != 0 && !task.write(tz, &[0u8; 8]) {
        return EFAULT;
    }
    0
}

fn sendmmsg(task: &mut Task, table: &mut files::Table, fd: u64, at: u64, count: u64, flags: u64) -> i64 {
    let mut retry = table.retry_until.take();
    let mut sent = 0;
    while sent < count.min(UIO_MAXIOV) {
        let entry = at + sent * MMSGHDR;
        let n = super::sock::sendmsg(task, table, fd, entry, flags, &mut retry);
        if n < 0 {
            if sent == 0 {
                table.retry_until = if n == files::BLOCK { retry } else { None };
                return n;
            }
            break;
        }
        if !task.write(entry + MSG_LEN_AT, &(n as u32).to_le_bytes()) {
            return if sent == 0 { EFAULT } else { sent as i64 };
        }
        sent += 1;
    }
    sent as i64
}
