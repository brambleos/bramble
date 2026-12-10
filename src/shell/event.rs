use alloc::rc::{Rc, Weak};
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicU64, Ordering};

use super::commands::Ctx;
use super::files::{self, BLOCK, Desc, Table};
use crate::syscall::{self, EBADF, EFAULT, EINVAL};
use crate::task::Task;
use crate::{notify, timer};

const COUNTER_MAX: u64 = u64::MAX - 1;
const EFD_SEMAPHORE: u64 = 1;
const TFD_TIMER_ABSTIME: u64 = 1;
const ITIMERSPEC: u64 = 32;
const EPOLL_EVENT: u64 = 16;
const EPOLL_CTL_ADD: u64 = 1;
const EPOLL_CTL_DEL: u64 = 2;
const EPOLL_CTL_MOD: u64 = 3;
const EPOLLIN: u32 = 0x001;
const EPOLLPRI: u32 = 0x002;
const EPOLLOUT: u32 = 0x004;
const EPOLLERR: u32 = 0x008;
const EPOLLHUP: u32 = 0x010;
const EPOLLRDNORM: u32 = 0x040;
const EPOLLWRNORM: u32 = 0x100;
const EPOLLRDHUP: u32 = 0x2000;
const EPOLLONESHOT: u32 = 1 << 30;
const EVENTS_MAX: u64 = 1024;
const WATCH_MAX: usize = 4096;
const EPERM: i64 = -1;
const ENOENT: i64 = -2;
const EEXIST: i64 = -17;
const UNBLOCKABLE: u64 = 1 << 8 | 1 << 18;

static PENDING: AtomicU64 = AtomicU64::new(0);

pub enum Kind {
    Counter { count: u64, semaphore: bool },
    Timer { clock: u64, at: Option<u64>, every: u64, fired: u64 },
    Epoll(Vec<Watch>),
    Inotify(crate::notify::Handle),
    Queue(super::mqueue::Mqd),
    Signal(u64),
}

pub struct Watch {
    fd: u64,
    desc: Weak<RefCell<Desc>>,
    events: u32,
    data: u64,
    armed: bool,
}

pub struct Event {
    pub kind: Kind,
    pub nonblock: bool,
}

impl Event {
    pub fn name(&self) -> String {
        String::from(match &self.kind {
            Kind::Counter { .. } => "anon_inode:[eventfd]",
            Kind::Timer { .. } => "anon_inode:[timerfd]",
            Kind::Epoll(_) => "anon_inode:[eventpoll]",
            Kind::Inotify(_) => "anon_inode:inotify",
            Kind::Signal(_) => "anon_inode:[signalfd]",
            Kind::Queue(q) => return q.name(),
        })
    }

    pub fn access(&self) -> i64 {
        match &self.kind {
            Kind::Queue(q) => q.access(),
            _ => 2,
        }
    }

    pub fn poll(&self) -> (bool, bool) {
        match &self.kind {
            Kind::Counter { count, .. } => (*count > 0, *count < COUNTER_MAX),
            Kind::Timer { at, fired, .. } => (*fired > 0 || at.is_some_and(|t| timer::now() >= t), false),
            Kind::Epoll(_) => (false, false),
            Kind::Inotify(h) => (h.ready(), false),
            Kind::Queue(q) => q.poll(),
            Kind::Signal(mask) => (PENDING.load(Ordering::Relaxed) & mask != 0, false),
        }
    }

    pub fn queued(&self) -> usize {
        match &self.kind {
            Kind::Inotify(h) => h.queued(),
            _ => 0,
        }
    }

    fn tick(&mut self) {
        let Kind::Timer { at, every, fired, .. } = &mut self.kind else { return };
        let now = timer::now();
        let Some(t) = at.filter(|&t| now >= t) else { return };
        match (now - t).checked_div(*every) {
            Some(late) => {
                *fired = fired.saturating_add(late + 1);
                *at = Some(t + (late + 1) * *every);
            }
            None => {
                *fired = fired.saturating_add(1);
                *at = None;
            }
        }
    }

    fn wait(&self) -> i64 {
        if self.nonblock { syscall::EAGAIN } else { BLOCK }
    }
}

pub fn read(task: &mut Task, e: &mut Event, ptr: u64, len: u64) -> i64 {
    if let Kind::Inotify(h) = &e.kind {
        return match h.take(len.min(1 << 20) as usize) {
            Ok(data) if data.is_empty() => e.wait(),
            Ok(data) => if task.write(ptr, &data) { data.len() as i64 } else { EFAULT },
            Err(err) => err,
        };
    }
    if let Kind::Queue(q) = &mut e.kind {
        return q.status(task, ptr, len);
    }
    if len < 8 {
        return EINVAL;
    }
    e.tick();
    let value = match &mut e.kind {
        Kind::Counter { count: 0, .. } | Kind::Timer { fired: 0, .. } => return e.wait(),
        Kind::Counter { count, semaphore: true } => {
            *count -= 1;
            1
        }
        Kind::Counter { count, .. } | Kind::Timer { fired: count, .. } => core::mem::take(count),
        Kind::Epoll(_) | Kind::Inotify(_) | Kind::Queue(_) | Kind::Signal(_) => return EINVAL,
    };
    files::wake();
    if task.write(ptr, &value.to_le_bytes()) { 8 } else { EFAULT }
}

pub fn write(task: &Task, e: &mut Event, ptr: u64, len: u64) -> i64 {
    if len < 8 {
        return EINVAL;
    }
    let Some(raw) = task.read(ptr, 8) else { return EFAULT };
    let add = u64::from_le_bytes(raw[..8].try_into().unwrap());
    let wait = e.wait();
    let Kind::Counter { count, .. } = &mut e.kind else { return EINVAL };
    if add == u64::MAX {
        return EINVAL;
    }
    if COUNTER_MAX - *count < add {
        return wait;
    }
    *count += add;
    files::wake();
    8
}

fn install(table: &mut Table, kind: Kind, flags: u64) -> i64 {
    let e = Event { kind, nonblock: flags & files::O_NONBLOCK != 0 };
    table.install(Desc::Event(e), flags & files::O_CLOEXEC != 0).map_or(syscall::EMFILE, |fd| fd as i64)
}

pub fn eventfd(table: &mut Table, initial: u64, flags: u64) -> i64 {
    if flags & !(files::O_CLOEXEC | files::O_NONBLOCK | EFD_SEMAPHORE) != 0 {
        return EINVAL;
    }
    install(table, Kind::Counter { count: initial & 0xffff_ffff, semaphore: flags & EFD_SEMAPHORE != 0 }, flags)
}

pub fn timerfd(table: &mut Table, clock: u64, flags: u64) -> i64 {
    if flags & !(files::O_CLOEXEC | files::O_NONBLOCK) != 0 || syscall::clock(clock).is_none() {
        return EINVAL;
    }
    install(table, Kind::Timer { clock, at: None, every: 0, fired: 0 }, flags)
}

pub fn set_pending(signals: u64) {
    PENDING.store(signals, Ordering::Relaxed);
}

pub fn signalfd(task: &Task, table: &mut Table, fd: u64, set: u64, size: u64, flags: u64) -> i64 {
    if size != 8 || flags & !(files::O_CLOEXEC | files::O_NONBLOCK) != 0 {
        return EINVAL;
    }
    let Some(raw) = task.read(set, 8) else { return EFAULT };
    let mask = u64::from_le_bytes(raw[..8].try_into().unwrap()) & !UNBLOCKABLE;
    if fd as i64 == -1 {
        return install(table, Kind::Signal(mask), flags);
    }
    match with_event(table, fd, |e| match &mut e.kind {
        Kind::Signal(m) => {
            *m = mask;
            files::wake();
            fd as i64
        }
        _ => EINVAL,
    }) {
        Ok(v) | Err(v) => v,
    }
}

pub fn scheduled_wait(table: &Table) -> bool {
    table.group || table.any_desc(|d| matches!(d, Desc::Event(Event { kind: Kind::Signal(_), .. })))
}

pub fn signal_mask(table: &Table, fd: u64) -> Option<(u64, bool)> {
    match &*table.desc(fd)?.borrow() {
        Desc::Event(Event { kind: Kind::Signal(mask), nonblock }) => Some((*mask, *nonblock)),
        _ => None,
    }
}

fn with_event<R>(table: &Table, fd: u64, f: impl FnOnce(&mut Event) -> R) -> Result<R, i64> {
    let desc = table.desc(fd).ok_or(EBADF)?;
    let mut d = desc.borrow_mut();
    match &mut *d {
        Desc::Event(e) => Ok(f(e)),
        _ => Err(EINVAL),
    }
}

fn spec(task: &mut Task, at: u64, every: u64, left: u64) -> bool {
    let mut b = [0u8; ITIMERSPEC as usize];
    for (n, v) in [every / 1_000_000, every % 1_000_000 * 1000, left / 1_000_000, left % 1_000_000 * 1000].iter().enumerate() {
        b[n * 8..n * 8 + 8].copy_from_slice(&v.to_le_bytes());
    }
    task.write(at, &b)
}

pub fn timer_get(task: &mut Task, table: &Table, fd: u64, at: u64) -> i64 {
    let now = timer::now();
    let got = with_event(table, fd, |e| {
        e.tick();
        match &e.kind {
            Kind::Timer { at, every, .. } => Ok((at.map_or(0, |t| timer::ticks_to_us(t.saturating_sub(now)).max(1)), timer::ticks_to_us(*every))),
            _ => Err(EINVAL),
        }
    });
    let (left, every) = match got {
        Ok(Ok(v)) => v,
        Ok(Err(e)) | Err(e) => return e,
    };
    if at != 0 && !spec(task, at, every, left) {
        return EFAULT;
    }
    0
}

pub fn timer_set(task: &mut Task, table: &Table, fd: u64, flags: u64, new: u64, old: u64) -> i64 {
    if flags & !3 != 0 {
        return EINVAL;
    }
    let Some(raw) = task.read(new, ITIMERSPEC) else { return EFAULT };
    let (Some(every), Some(value)) = (syscall::duration_us(&raw[0..16]), syscall::duration_us(&raw[16..32])) else { return EINVAL };
    if old != 0 {
        let r = timer_get(task, table, fd, old);
        if r != 0 {
            return r;
        }
    }
    with_event(table, fd, |e| {
        let Kind::Timer { clock, at, every: period, fired } = &mut e.kind else { return EINVAL };
        *fired = 0;
        *period = timer::us_to_ticks(every);
        *at = if value == 0 {
            None
        } else if flags & TFD_TIMER_ABSTIME != 0 {
            let now = syscall::clock(*clock).and_then(|c| syscall::duration_us(&c)).unwrap_or(0);
            Some(if value > now { timer::deadline_us(value - now) } else { timer::now() })
        } else {
            Some(timer::deadline_us(value))
        };
        files::wake();
        0
    })
    .unwrap_or_else(|e| e)
}

pub fn inotify_init(table: &mut Table, flags: u64) -> i64 {
    if flags & !(files::O_CLOEXEC | files::O_NONBLOCK) != 0 {
        return EINVAL;
    }
    match notify::Handle::new() {
        Ok(h) => install(table, Kind::Inotify(h), flags),
        Err(e) => e,
    }
}

fn with_inotify<R>(table: &Table, fd: u64, f: impl FnOnce(&notify::Handle) -> R) -> Result<R, i64> {
    let desc = table.desc(fd).ok_or(EBADF)?;
    match &*desc.borrow() {
        Desc::Event(Event { kind: Kind::Inotify(h), .. }) => Ok(f(h)),
        _ => Err(EINVAL),
    }
}

pub fn inotify_add(table: &Table, fd: u64, path: &str, mask: u64) -> i64 {
    let mask = mask as u32;
    if !notify::valid(mask) {
        return EINVAL;
    }
    if let Err(e) = with_inotify(table, fd, |_| ()) {
        return e;
    }
    let (id, dir) = match files::watch_target(table, path, mask & notify::IN_DONT_FOLLOW == 0) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if mask & notify::IN_ONLYDIR != 0 && !dir {
        return syscall::ENOTDIR;
    }
    match with_inotify(table, fd, |h| h.add(id, mask)) {
        Ok(Ok(wd)) => wd as i64,
        Ok(Err(e)) | Err(e) => e,
    }
}

pub fn inotify_rm(table: &Table, fd: u64, wd: u64) -> i64 {
    match with_inotify(table, fd, |h| h.remove(wd as i32)) {
        Ok(Ok(())) => 0,
        Ok(Err(e)) | Err(e) => e,
    }
}

pub fn epoll_create(table: &mut Table, flags: u64) -> i64 {
    if flags & !files::O_CLOEXEC != 0 {
        return EINVAL;
    }
    install(table, Kind::Epoll(Vec::new()), flags)
}

pub fn epoll_ctl(task: &Task, table: &Table, epfd: u64, op: u64, fd: u64, at: u64) -> i64 {
    let Some(target) = table.desc(fd) else { return EBADF };
    if table.desc(epfd).is_none() {
        return EBADF;
    }
    if epfd == fd || table.desc(epfd).is_some_and(|d| Rc::ptr_eq(&d, &target)) {
        return EINVAL;
    }
    match &*target.borrow() {
        Desc::File(_) | Desc::Proc(_) => return EPERM,
        Desc::Event(Event { kind: Kind::Epoll(_), .. }) => return EINVAL,
        _ => {}
    }
    let (events, data) = if op == EPOLL_CTL_DEL {
        (0, 0)
    } else {
        let Some(raw) = task.read(at, EPOLL_EVENT) else { return EFAULT };
        (u32::from_le_bytes(raw[0..4].try_into().unwrap()), u64::from_le_bytes(raw[8..16].try_into().unwrap()))
    };
    with_event(table, epfd, |e| {
        let Kind::Epoll(list) = &mut e.kind else { return EINVAL };
        list.retain(|w| w.desc.strong_count() > 0);
        let found = list.iter().position(|w| w.fd == fd && w.desc.upgrade().is_some_and(|d| Rc::ptr_eq(&d, &target)));
        match (op, found) {
            (EPOLL_CTL_ADD, Some(_)) => EEXIST,
            (EPOLL_CTL_ADD, None) => {
                if list.len() >= WATCH_MAX {
                    return syscall::ENOMEM;
                }
                list.retain(|w| w.fd != fd);
                list.push(Watch { fd, desc: Rc::downgrade(&target), events, data, armed: true });
                0
            }
            (EPOLL_CTL_MOD, Some(i)) => {
                list[i].events = events;
                list[i].data = data;
                list[i].armed = true;
                0
            }
            (EPOLL_CTL_DEL, Some(i)) => {
                list.remove(i);
                0
            }
            (EPOLL_CTL_MOD | EPOLL_CTL_DEL, None) => ENOENT,
            _ => EINVAL,
        }
    })
    .unwrap_or_else(|e| e)
}

fn readiness(ctx: &mut Ctx, table: &Table, desc: &Desc) -> Option<u32> {
    let bits = |r: bool, w: bool, hup: bool, err: bool| {
        (if r { EPOLLIN | EPOLLRDNORM } else { 0 }) | (if w { EPOLLOUT | EPOLLWRNORM } else { 0 }) | (if hup { EPOLLHUP | EPOLLRDHUP } else { 0 }) | if err { EPOLLERR } else { 0 }
    };
    Some(match desc {
        Desc::Terminal => bits(table.tty.borrow_mut().readable(ctx)?, true, false, false),
        Desc::Pipe(end) => {
            let (r, w, closed) = end.poll();
            if end.is_write() { bits(false, w, false, closed) } else { bits(r || closed, false, closed, false) }
        }
        Desc::Socket(s) => {
            let (r, w, hup) = s.poll();
            bits(r || hup, w, hup, false)
        }
        Desc::Pty(p) => {
            let (r, w, hup) = p.poll();
            bits(r || hup, w, hup, false)
        }
        Desc::Event(e) => {
            let (r, w) = e.poll();
            bits(r, w, false, false)
        }
        Desc::Sound(s) => {
            let (r, w, hup) = s.poll();
            bits(r, w, hup, false)
        }
        Desc::File(_) | Desc::Device(_) | Desc::Proc(_) | Desc::Shm(_) => bits(true, true, false, false),
    })
}

fn scan(ctx: &mut Ctx, table: &Table, epfd: u64, max: usize) -> Result<Vec<(u32, u64)>, i64> {
    let desc = table.desc(epfd).ok_or(EBADF)?;
    let watches: Vec<(usize, Rc<RefCell<Desc>>, u32)> = match &mut *desc.borrow_mut() {
        Desc::Event(Event { kind: Kind::Epoll(list), .. }) => {
            list.retain(|w| w.desc.strong_count() > 0);
            list.iter().enumerate().filter(|(_, w)| w.armed).filter_map(|(i, w)| w.desc.upgrade().map(|d| (i, d, w.events))).collect()
        }
        _ => return Err(EINVAL),
    };
    let mut hits = Vec::new();
    for (i, d, wanted) in watches {
        if hits.len() >= max {
            break;
        }
        let Some(now) = readiness(ctx, table, &d.borrow()) else { return Err(syscall::EINTR) };
        let got = now & (wanted | EPOLLERR | EPOLLHUP) & !(EPOLLPRI | EPOLLONESHOT);
        if got != 0 {
            hits.push((i, got));
        }
    }
    let mut d = desc.borrow_mut();
    let Desc::Event(Event { kind: Kind::Epoll(list), .. }) = &mut *d else { return Err(EINVAL) };
    let mut out = Vec::with_capacity(hits.len());
    for &(i, got) in &hits {
        let w = &mut list[i];
        out.push((got, w.data));
        if w.events & EPOLLONESHOT != 0 {
            w.armed = false;
        }
    }
    let reported: Vec<Watch> = hits.iter().rev().map(|&(i, _)| list.remove(i)).collect();
    list.extend(reported.into_iter().rev());
    Ok(out)
}

pub fn epoll_wait(ctx: &mut Ctx, task: &mut Task, table: &mut Table, epfd: u64, at: u64, max: u64, timeout: Option<u64>) -> Result<i64, i32> {
    if max == 0 || max > EVENTS_MAX * 64 {
        return Ok(EINVAL);
    }
    let until = match table.retry_until.take() {
        Some(t) => Some(t),
        None => timeout.map(timer::deadline_us),
    };
    loop {
        let hits = match scan(ctx, table, epfd, max.min(EVENTS_MAX) as usize) {
            Ok(h) => h,
            Err(e) if e == syscall::EINTR && ctx.interrupted => return Err(ctx.end(128 + 2)),
            Err(e) => return Ok(e),
        };
        if !hits.is_empty() {
            let mut b = Vec::with_capacity(hits.len() * EPOLL_EVENT as usize);
            for (events, data) in &hits {
                b.extend_from_slice(&events.to_le_bytes());
                b.extend_from_slice(&[0; 4]);
                b.extend_from_slice(&data.to_le_bytes());
            }
            return Ok(if task.write(at, &b) { hits.len() as i64 } else { EFAULT });
        }
        if until.is_some_and(|t| timer::now() >= t) {
            return Ok(0);
        }
        if ctx.poll() {
            return Err(ctx.end(128 + 2));
        }
        if scheduled_wait(table) {
            table.retry_until = until;
            return Ok(BLOCK);
        }
        timer::wake_at(until.map_or(timer::deadline_us(SLICE_US), |t| t.min(timer::deadline_us(SLICE_US))));
    }
}

const SLICE_US: u64 = 10_000;
