use alloc::string::String;

use super::files;
use crate::syscall::{self, EAGAIN, EFAULT, EINVAL, ENOSYS};
use crate::task::Task;
use crate::timer;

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
const RECVMMSG: u64 = 243;
const MMSGHDR: u64 = 64;
const MSG_LEN_AT: u64 = 56;
const MSG_DONTWAIT: u64 = 0x40;
const MSG_WAITFORONE: u64 = 0x10000;
const TIMESPEC: u64 = 16;
const UIO_MAXIOV: u64 = 1024;

pub(super) fn call(task: &mut Task, table: &mut files::Table, n: u64, a: [u64; 6]) -> i64 {
    match n {
        GETTIMEOFDAY => gettimeofday(task, a[0], a[1]),
        FCHMODAT2 => match path_of(task, a[1]) {
            Some(path) => files::chmod_at(table, a[0] as u32 as i32 as i64, &path, a[2], a[3]),
            None => EFAULT,
        },
        SENDMMSG => sendmmsg(task, table, a[0], a[1], a[2] as u32 as u64, a[3]),
        RECVMMSG => recvmmsg(task, table, a[0], a[1], a[2] as u32 as u64, a[3], a[4]),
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

/// `recvmmsg(fd, msgvec, vlen, flags, timeout)`. It waits for the first message
/// only, as with `MSG_WAITFORONE`: a call that waits is started again from the
/// beginning, and messages already handed over cannot be put back, so once one
/// is in hand an empty queue ends the call. The time limit is for the whole call
/// and is looked at after a message or when there is none, never before the
/// first look, so a limit of zero still takes what is there (recvmmsg(2)).
fn recvmmsg(task: &mut Task, table: &mut files::Table, fd: u64, at: u64, count: u64, flags: u64, timeout: u64) -> i64 {
    // Set while this call has been waiting: the earlier of its own limit and the
    // socket's. Both are fixed at the first try.
    let before = table.retry_until.take();
    let limit = match (timeout, before) {
        (0, _) => None,
        (_, Some(t)) => Some(t),
        (_, None) => {
            let Some(spec) = task.read(timeout, TIMESPEC) else { return EFAULT };
            let Some(us) = syscall::duration_us(&spec) else { return EINVAL };
            Some(timer::deadline_us(us))
        }
    };
    let late = || limit.is_some_and(|t| timer::now() >= t);
    let mut retry = before;
    let mut got = 0;
    while got < count.min(UIO_MAXIOV) && (got == 0 || !late()) {
        let entry = at.wrapping_add(got * MMSGHDR);
        let wait = if got == 0 { 0 } else { MSG_DONTWAIT };
        let n = super::sock::recvmsg(task, table, fd, entry, flags & !MSG_WAITFORONE | wait, &mut retry);
        if n < 0 {
            if got > 0 {
                break;
            }
            if n == files::BLOCK {
                if late() {
                    return EAGAIN;
                }
                table.retry_until = retry.into_iter().chain(limit).min();
            }
            return n;
        }
        if !task.write(entry + MSG_LEN_AT, &(n as u32).to_le_bytes()) {
            return if got == 0 { EFAULT } else { got as i64 };
        }
        got += 1;
    }
    got as i64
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
