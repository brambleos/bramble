use alloc::vec::Vec;

use super::files::{self, Desc, Stirs, Table};
use crate::syscall::{self, Call};
use crate::task::Task;

const POLLFD: u64 = 8;
const POLL_MAX: u64 = 64;
const SELECT_MAX: u64 = 1024;

const EPOLLET: u32 = 1 << 31;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Edge {
    last: u32,
    stamp: u64,
}

impl Edge {
    pub fn fresh(&self, events: u32, got: u32, now: u64) -> bool {
        events & EPOLLET == 0 || got & !self.last != 0 || (got != 0 && now != self.stamp)
    }

    pub fn seen(&mut self, got: u32, reported: bool, now: u64) {
        self.last = got;
        if reported {
            self.stamp = now;
        }
    }
}

pub fn stamp(desc: &Desc) -> u64 {
    files::stamp(desc)
}

fn add(stirs: &mut Option<Stirs>, desc: &Desc) {
    match desc {
        Desc::Pipe(_) | Desc::Socket(_) | Desc::Event(_) | Desc::Pty(_) => Stirs::add(stirs, desc),
        _ => *stirs = None,
    }
}

/// Edge stirs for a slow-path ppoll that is about to park: the same shape
/// `handed` arms for a handed-off one. `blocked` does not know the call, so
/// without this every parked ppoll came back unkeyed and retried at the flat
/// 10 ms deadline.
pub fn ppoll_stirs(table: &Table, task: &Task, fds: u64, count: u64, stirs: Option<Stirs>) -> Option<Stirs> {
    if count == 0 || count > POLL_MAX {
        return None;
    }
    let mut stirs = stirs;
    let raw = task.read(fds, count * POLLFD)?;
    for chunk in raw.chunks(POLLFD as usize) {
        let fd = i32::from_le_bytes(chunk[..4].try_into().ok()?);
        if fd >= 0 {
            Stirs::add(&mut stirs, &table.desc(fd as u64)?.borrow());
        }
    }
    stirs
}

/// What a process's `wait` waits on: odd, so it is no object's address.
pub fn wait_key(tgid: u32) -> usize {
    (tgid as usize) << 1 | 1
}

pub fn blocked(table: &Table, call: Option<Call>, fd: u64, tgid: u32) -> Option<Stirs> {
    blocked_from(table, call, fd, tgid, Stirs::start())
}

pub fn blocked_from(table: &Table, call: Option<Call>, fd: u64, tgid: u32, from: Stirs) -> Option<Stirs> {
    let mut stirs = Some(from);
    match call? {
        Call::Read | Call::Readv | Call::Recvmsg | Call::Recvfrom | Call::Write | Call::Writev | Call::Sendmsg | Call::Sendto => add(&mut stirs, &table.desc(fd)?.borrow()),
        Call::EpollPwait | Call::EpollPwait2 => return super::event::wait_stirs(table, fd, stirs),
        Call::Wait4 | Call::Waitid => Stirs::add_key(&mut stirs, wait_key(tgid)),
        Call::RtSigsuspend => {}
        _ => return None,
    }
    stirs
}

fn select_fds(task: &Task, [nfds, r, w, e]: [u64; 4]) -> Option<Vec<u64>> {
    if nfds > SELECT_MAX {
        return None;
    }
    let bytes = nfds.div_ceil(64) * 8;
    let mut fds = Vec::new();
    for at in [r, w, e] {
        if at == 0 {
            continue;
        }
        let raw = task.read(at, bytes)?;
        for fd in 0..nfds {
            if raw[(fd / 8) as usize] & (1 << (fd % 8)) != 0 && !fds.contains(&fd) {
                fds.push(fd);
            }
        }
    }
    (fds.len() as u64 <= POLL_MAX).then_some(fds)
}

pub fn select_stirs(table: &Table, task: &Task, sets: [u64; 4], mut stirs: Option<Stirs>) -> Option<Stirs> {
    for fd in select_fds(task, sets)? {
        add(&mut stirs, &table.desc(fd)?.borrow());
    }
    stirs.filter(|s| !s.loose())
}

pub fn rewaitable(table: &Table, task: &mut Task) -> bool {
    let [a0, a1, a2, a3, a4, a5, ..] = task.regs().x;
    match syscall::call(task.regs().x[8]) {
        Some(Call::Pselect6) if a5 == 0 || task.read(a5, 8).is_some_and(|b| b.iter().all(|&x| x == 0)) => select_fds(task, [a0, a1, a2, a3]).is_some_and(|fds| {
            fds.iter().all(|&fd| table.desc(fd).is_some_and(|d| d.try_borrow().ok().and_then(|d| files::quick_desc(&d)).is_some()))
        }),
        Some(Call::Ppoll) if a3 == 0 && a1 > 0 && a1 <= POLL_MAX => {
            let Some(raw) = task.read(a0, a1 * POLLFD) else { return false };
            raw.chunks(POLLFD as usize).all(|c| {
                let fd = i32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                fd < 0 || table.desc(fd as u64).is_some_and(|d| d.try_borrow().ok().and_then(|d| files::quick_desc(&d)).is_some())
            })
        }
        Some(Call::EpollPwait) if a4 == 0 => super::event::all_quick(table, a0),
        _ => false,
    }
}

pub fn handed(table: &Table, task: &Task, [nr, a0, a1, a2, a3]: [u64; 5], seen: u64) -> Option<Stirs> {
    let mut stirs = Some(Stirs::after(seen));
    match syscall::call(nr)? {
        Call::Pselect6 => return select_stirs(table, task, [a0, a1, a2, a3], stirs),
        Call::EpollPwait => stirs = super::event::wait_stirs(table, a0, stirs),
        Call::Ppoll if a1 <= POLL_MAX => {
            let raw = task.read(a0, a1 * POLLFD)?;
            for chunk in raw.chunks(POLLFD as usize) {
                let fd = i32::from_le_bytes(chunk[..4].try_into().ok()?);
                if fd >= 0 {
                    Stirs::add(&mut stirs, &table.desc(fd as u64)?.borrow());
                }
            }
        }
        _ => return None,
    }
    stirs.filter(|s| !s.loose())
}
