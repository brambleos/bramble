use alloc::rc::{Rc, Weak};
use alloc::sync::Arc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use super::commands::Ctx;
use super::files::{self, BLOCK, Desc, Table};
use super::edge::Edge;
use crate::sync::SpinLock;
use crate::syscall::{self, EBADF, EFAULT, EINVAL};
use crate::task::Task;
use crate::{notify, timer};

const COUNTER_MAX: u64 = u64::MAX - 1;

static EPOLL_COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

pub fn epoll_counts() -> [u64; 8] {
    EPOLL_COUNTS.each_ref().map(|c| c.load(Ordering::Relaxed))
}

fn count(i: usize, n: u64) {
    EPOLL_COUNTS[i].fetch_add(n, Ordering::Relaxed);
}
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
const EPOLLET: u32 = 1 << 31;
const QUICK_EVENTS: usize = 64;
const EVENTS_MAX: u64 = 1024;
const WATCH_MAX: usize = 4096;
const EPERM: i64 = -1;
const ENOENT: i64 = -2;
const EEXIST: i64 = -17;
const UNBLOCKABLE: u64 = 1 << 8 | 1 << 18;

static PENDING: AtomicU64 = AtomicU64::new(0);

pub struct Counter {
    count: AtomicU64,
    semaphore: bool,
}

impl Counter {
    /// A counter for a descriptor that becomes readable for a reason other than
    /// a value written into it: a process descriptor is raised once when the
    /// process it names ends. It starts empty, and is not a semaphore, because
    /// nothing is ever read out of one.
    pub fn watch() -> Arc<Counter> {
        Arc::new(Counter { count: AtomicU64::new(0), semaphore: false })
    }

    /// Raise it and wake whoever is parked on it. One atomic and one hash take,
    /// and only ever for a descriptor some process has open.
    pub fn ring(&self) {
        let _ = self.add(1);
        super::files::stir(self.key());
    }

    /// Whether anything is waiting to be taken out of it, without the second
    /// answer a counter usually gives: a process descriptor is never writable.
    pub fn ready(&self) -> bool {
        self.count.load(Ordering::Acquire) > 0
    }

    pub fn state(&self) -> (bool, bool, bool) {
        let n = self.count.load(Ordering::Acquire);
        (n > 0, n < COUNTER_MAX, false)
    }

    fn take(&self) -> Option<u64> {
        let semaphore = self.semaphore;
        let old = self.count.try_update(Ordering::AcqRel, Ordering::Acquire, |n| match n {
            0 => None,
            n if semaphore => Some(n - 1),
            _ => Some(0),
        });
        old.ok().map(|n| if semaphore { 1 } else { n })
    }

    fn add(&self, add: u64) -> bool {
        self.count.try_update(Ordering::AcqRel, Ordering::Acquire, |n| (COUNTER_MAX - n >= add).then(|| n + add)).is_ok()
    }

    pub(super) fn key(&self) -> usize {
        core::ptr::from_ref(self) as usize
    }

    pub fn quick_read(&self, ptr: u64, len: u64) -> Option<i64> {
        if len < 8 || self.count.load(Ordering::Acquire) == 0 || !crate::exception::store_user(ptr, 0) {
            return None;
        }
        let value = self.take()?;
        if !crate::exception::store_user(ptr, value) {
            let _ = self.count.try_update(Ordering::AcqRel, Ordering::Acquire, |n| Some(n.saturating_add(value).min(COUNTER_MAX)));
            return None;
        }
        files::stir(self.key());
        Some(8)
    }

    pub fn quick_write(&self, ptr: u64, len: u64) -> Option<i64> {
        if len < 8 {
            return None;
        }
        let add = crate::exception::load_user(ptr)?;
        if add == u64::MAX || !self.add(add) {
            return None;
        }
        files::stir(self.key());
        Some(8)
    }
}

pub enum Kind {
    Counter(Arc<Counter>),
    /// `key` is what its waiters are filed under: nothing but its own deadline and a new setting
    /// can make a timer ready, so no other change in the system has to run them again.
    Timer { clock: u64, at: Option<u64>, every: u64, fired: u64, key: usize },
    Epoll(Epoll),
    Inotify(crate::notify::Handle),
    Queue(super::mqueue::Mqd),
    Signal(u64),
}

pub struct Epoll {
    descs: Vec<(u64, u64, Weak<RefCell<Desc>>)>,
    set: Arc<Set>,
}

pub struct Set {
    state: SpinLock<SetState>,
}

struct SetState {
    watches: Vec<Shared>,
    next: u64,
    drops: u64,
}

struct Shared {
    id: u64,
    events: u32,
    data: u64,
    armed: bool,
    edge: Edge,
    quick: Option<files::Quick>,
}

impl Set {
    pub fn key(&self) -> usize {
        core::ptr::from_ref(self) as usize
    }
}

impl Epoll {
    fn new() -> Self {
        let state = SetState { watches: Vec::new(), next: 1, drops: files::drops() };
        Epoll { descs: Vec::new(), set: Arc::new(Set { state: SpinLock::new(state) }) }
    }

    fn prune(&mut self) {
        let drops = files::drops();
        let before = self.descs.len();
        self.descs.retain(|(_, _, d)| d.strong_count() > 0);
        let mut st = self.set.state.lock();
        if self.descs.len() != before {
            let descs = &self.descs;
            st.watches.retain(|w| descs.binary_search_by_key(&w.id, |d| d.0).is_ok());
        }
        st.drops = drops;
    }

    fn desc(&self, id: u64) -> Option<Rc<RefCell<Desc>>> {
        let i = self.descs.binary_search_by_key(&id, |d| d.0).ok()?;
        self.descs[i].2.upgrade()
    }

    fn watched(&self) -> Vec<Rc<RefCell<Desc>>> {
        let st = self.set.state.lock();
        st.watches.iter().filter(|w| w.armed).filter_map(|w| self.desc(w.id)).collect()
    }
}

fn bits(r: bool, w: bool, hup: bool, err: bool) -> u32 {
    (if r { EPOLLIN | EPOLLRDNORM } else { 0 }) | (if w { EPOLLOUT | EPOLLWRNORM } else { 0 }) | (if hup { EPOLLHUP | EPOLLRDHUP } else { 0 }) | if err { EPOLLERR } else { 0 }
}

pub fn quick_wait(set: &Set, at: u64, max: usize) -> Option<usize> {
    let r = quick_scan(set, at, max);
    count(match r {
        Some(0) => 6,
        Some(_) => 5,
        None => 7,
    }, 1);
    r
}

fn quick_scan(set: &Set, at: u64, max: usize) -> Option<usize> {
    let max = max.min(QUICK_EVENTS);
    let mut st = set.state.lock();
    if st.drops != files::drops() {
        return None;
    }
    let mut seen: Vec<(usize, u32, bool, u64, u64)> = Vec::new();
    seen.try_reserve(st.watches.len()).ok()?;
    let mut hits = 0;
    for (i, w) in st.watches.iter().enumerate() {
        if hits >= max {
            break;
        }
        if !w.armed {
            continue;
        }
        let q = w.quick.as_ref()?;
        let stamp = q.stamp();
        let (r, wr, hup, err) = q.state()?;
        let got = bits(r, wr, hup, err) & (w.events | EPOLLERR | EPOLLHUP) & !(EPOLLPRI | EPOLLONESHOT);
        let hit = got != 0 && w.edge.fresh(w.events, got, stamp);
        if hit {
            let to = at + hits as u64 * EPOLL_EVENT;
            if !crate::exception::store_user(to, got as u64) || !crate::exception::store_user(to + 8, w.data) {
                return None;
            }
            hits += 1;
        }
        seen.push((i, got, hit, stamp, w.id));
    }
    for &(i, got, hit, stamp, _) in &seen {
        let w = &mut st.watches[i];
        w.edge.seen(got, hit, stamp);
        if hit && w.events & EPOLLONESHOT != 0 {
            w.armed = false;
        }
    }
    for &(_, _, _, _, id) in seen.iter().filter(|s| s.2) {
        if let Some(i) = st.watches.iter().position(|w| w.id == id) {
            let w = st.watches.remove(i);
            st.watches.push(w);
        }
    }
    Some(hits)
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
            Kind::Counter(c) => {
                let (r, w, _) = c.state();
                (r, w)
            }
            Kind::Timer { at, fired, .. } => (*fired > 0 || at.is_some_and(|t| timer::now() >= t), false),
            Kind::Epoll(_) => (false, false),
            Kind::Inotify(h) => (h.ready(), false),
            Kind::Queue(q) => q.poll(),
            Kind::Signal(mask) => (PENDING.load(Ordering::Relaxed) & mask != 0, false),
        }
    }

    pub fn stir_key(&self) -> Option<(usize, u64)> {
        match &self.kind {
            Kind::Counter(c) => Some((c.key(), u64::MAX)),
            Kind::Timer { at, key, .. } => Some((*key, at.unwrap_or(u64::MAX))),
            Kind::Inotify(_) | Kind::Signal(_) => Some((0, u64::MAX)),
            Kind::Epoll(_) | Kind::Queue(_) => None,
        }
    }

    pub fn poll_class(&self) -> usize {
        match &self.kind {
            Kind::Inotify(_) => 10,
            Kind::Timer { .. } | Kind::Signal(_) => 11,
            _ => 12,
        }
    }

    pub fn wakes(&self) -> files::Wakes {
        match &self.kind {
            Kind::Counter(_) | Kind::Timer { .. } => files::Wakes::Keyed,
            Kind::Inotify(_) => files::Wakes::Notify,
            _ => files::Wakes::Any,
        }
    }

    pub fn quick(&self) -> Option<files::Quick> {
        match &self.kind {
            Kind::Counter(c) => Some(files::Quick::Counter(c.clone())),
            Kind::Inotify(h) => Some(files::Quick::Notify(h.quick())),
            Kind::Epoll(ep) => Some(files::Quick::Epoll(ep.set.clone())),
            _ => None,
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
    let key = match &e.kind {
        Kind::Counter(c) => c.key(),
        _ => core::ptr::from_ref(e) as usize,
    };
    let value = match &mut e.kind {
        Kind::Counter(c) => match c.take() {
            Some(v) => v,
            None => return e.wait(),
        },
        Kind::Timer { fired: 0, .. } => return e.wait(),
        Kind::Timer { fired: count, .. } => core::mem::take(count),
        Kind::Epoll(_) | Kind::Inotify(_) | Kind::Queue(_) | Kind::Signal(_) => return EINVAL,
    };
    files::stir(key);
    if task.write(ptr, &value.to_le_bytes()) { 8 } else { EFAULT }
}

pub fn write(task: &Task, e: &mut Event, ptr: u64, len: u64) -> i64 {
    if len < 8 {
        return EINVAL;
    }
    let Some(raw) = task.read(ptr, 8) else { return EFAULT };
    let add = u64::from_le_bytes(raw[..8].try_into().unwrap());
    let wait = e.wait();
    let Kind::Counter(c) = &e.kind else { return EINVAL };
    if add == u64::MAX {
        return EINVAL;
    }
    if !c.add(add) {
        return wait;
    }
    files::stir(c.key());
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
    let counter = Counter { count: AtomicU64::new(initial & 0xffff_ffff), semaphore: flags & EFD_SEMAPHORE != 0 };
    install(table, Kind::Counter(Arc::new(counter)), flags)
}

pub fn timerfd(table: &mut Table, clock: u64, flags: u64) -> i64 {
    if flags & !(files::O_CLOEXEC | files::O_NONBLOCK) != 0 || syscall::clock(clock).is_none() {
        return EINVAL;
    }
    static TIMERS: AtomicUsize = AtomicUsize::new(0);
    // No object's address, like the keys of the tunnels.
    let key = 0x7e00_0000_0000_0000 | TIMERS.fetch_add(1, Ordering::Relaxed) & 0xffff_ffff_ffff;
    install(table, Kind::Timer { clock, at: None, every: 0, fired: 0, key }, flags)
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
        let Kind::Timer { clock, at, every: period, fired, key } = &mut e.kind else { return EINVAL };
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
        files::stir(*key);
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
    install(table, Kind::Epoll(Epoll::new()), flags)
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
    let quick = files::quick_desc(&target.borrow());
    with_event(table, epfd, |e| {
        let Kind::Epoll(ep) = &mut e.kind else { return EINVAL };
        ep.prune();
        let found = ep.descs.iter().position(|(_, f, d)| *f == fd && d.upgrade().is_some_and(|d| Rc::ptr_eq(&d, &target)));
        match (op, found) {
            (EPOLL_CTL_ADD, Some(_)) => EEXIST,
            (EPOLL_CTL_ADD, None) => {
                if ep.descs.len() >= WATCH_MAX || ep.descs.try_reserve(1).is_err() {
                    return syscall::ENOMEM;
                }
                let mut st = ep.set.state.lock();
                if st.watches.try_reserve(1).is_err() {
                    return syscall::ENOMEM;
                }
                let stale: Vec<u64> = ep.descs.iter().filter(|(_, f, _)| *f == fd).map(|(id, _, _)| *id).collect();
                st.watches.retain(|w| !stale.contains(&w.id));
                ep.descs.retain(|(_, f, _)| *f != fd);
                let id = st.next;
                st.next += 1;
                st.watches.push(Shared { id, events, data, armed: true, edge: Edge::default(), quick });
                drop(st);
                ep.descs.push((id, fd, Rc::downgrade(&target)));
                files::stir(ep.set.key());
                0
            }
            (EPOLL_CTL_MOD, Some(i)) => {
                let id = ep.descs[i].0;
                if let Some(w) = ep.set.state.lock().watches.iter_mut().find(|w| w.id == id) {
                    w.events = events;
                    w.data = data;
                    w.armed = true;
                    w.edge = Edge::default();
                }
                files::stir(ep.set.key());
                0
            }
            (EPOLL_CTL_DEL, Some(i)) => {
                let (id, _, _) = ep.descs.remove(i);
                ep.set.state.lock().watches.retain(|w| w.id != id);
                0
            }
            (EPOLL_CTL_MOD | EPOLL_CTL_DEL, None) => ENOENT,
            _ => EINVAL,
        }
    })
    .unwrap_or_else(|e| e)
}

fn readiness(ctx: &mut Ctx, table: &Table, desc: &Desc) -> Option<u32> {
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
        Desc::Pidfd(h) => bits(h.ready(), false, false, false),
        Desc::Event(e) => {
            let (r, w) = e.poll();
            bits(r, w, false, false)
        }
        Desc::Sound(s) => {
            let (r, w, hup) = s.poll();
            bits(r, w, hup, false)
        }
        Desc::Tun(t) => {
            let (r, w, e) = crate::net::tun::poll_state(t.token);
            bits(r, w, e, false)
        }
        Desc::File(_) | Desc::Device(_) | Desc::Proc(_) | Desc::Shm(_) => bits(true, true, false, false),
    })
}

pub fn watched(table: &Table, epfd: u64) -> Option<(Vec<Rc<RefCell<Desc>>>, usize)> {
    match &*table.desc(epfd)?.borrow() {
        Desc::Event(Event { kind: Kind::Epoll(ep), .. }) => Some((ep.watched(), ep.set.key())),
        _ => None,
    }
}

pub fn all_quick(table: &Table, epfd: u64) -> bool {
    let Some(desc) = table.desc(epfd) else { return false };
    let Ok(d) = desc.try_borrow() else { return false };
    let Desc::Event(Event { kind: Kind::Epoll(ep), .. }) = &*d else { return false };
    let st = ep.set.state.lock();
    st.drops == files::drops() && st.watches.iter().filter(|w| w.armed).all(|w| w.quick.as_ref().is_some_and(|q| !matches!(q, files::Quick::Epoll(_))))
}

pub fn wait_stirs(table: &Table, epfd: u64, mut stirs: Option<files::Stirs>) -> Option<files::Stirs> {
    let (descs, key) = watched(table, epfd)?;
    for d in descs {
        files::Stirs::add(&mut stirs, &d.borrow());
    }
    files::Stirs::add_key(&mut stirs, key);
    stirs
}

type Scanned = (u64, Rc<RefCell<Desc>>, u32, Edge);

fn scan(ctx: &mut Ctx, table: &Table, epfd: u64, max: usize) -> Result<Vec<(u32, u64)>, i64> {
    let desc = table.desc(epfd).ok_or(EBADF)?;
    let (set, watches): (Arc<Set>, Vec<Scanned>) = match &mut *desc.borrow_mut() {
        Desc::Event(Event { kind: Kind::Epoll(ep), .. }) => {
            ep.prune();
            let st = ep.set.state.lock();
            let list = st.watches.iter().filter(|w| w.armed).filter_map(|w| ep.desc(w.id).map(|d| (w.id, d, w.events, w.edge))).collect();
            drop(st);
            (ep.set.clone(), list)
        }
        _ => return Err(EINVAL),
    };
    let began = timer::now();
    count(0, 1);
    count(1, watches.len() as u64);
    let mut seen = Vec::new();
    let mut hits = 0;
    for (id, d, wanted, edge) in watches {
        if hits >= max {
            break;
        }
        let stamp = super::edge::stamp(&d.borrow());
        let Some(now) = readiness(ctx, table, &d.borrow()) else { return Err(syscall::EINTR) };
        let got = now & (wanted | EPOLLERR | EPOLLHUP) & !(EPOLLPRI | EPOLLONESHOT);
        let hit = got != 0 && edge.fresh(wanted, got, stamp);
        let fresh = files::quick_desc(&d.borrow());
        seen.push((id, edge, got, hit, stamp, fresh));
        hits += hit as usize;
    }
    let mut out = Vec::with_capacity(hits);
    let mut reported = Vec::with_capacity(hits);
    let mut st = set.state.lock();
    for (id, before, got, hit, stamp, fresh) in seen {
        let Some(w) = st.watches.iter_mut().find(|w| w.id == id) else { continue };
        w.quick = fresh;
        if w.events & (EPOLLET | EPOLLONESHOT) != 0 && (w.edge != before || !w.armed) {
            continue;
        }
        w.edge.seen(got, hit, stamp);
        if hit {
            out.push((got, w.data));
            reported.push(id);
            if w.events & EPOLLONESHOT != 0 {
                w.armed = false;
            }
        }
    }
    for id in reported {
        if let Some(i) = st.watches.iter().position(|w| w.id == id) {
            let w = st.watches.remove(i);
            st.watches.push(w);
        }
    }
    drop(st);
    count(2, timer::ticks_to_us(timer::now().saturating_sub(began)));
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
        let stirs = Some(files::Stirs::start());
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
            table.stirs = wait_stirs(table, epfd, stirs);
            count(if until.is_none() { 3 } else { 4 }, 1);
            return Ok(BLOCK);
        }
        timer::wake_at(until.map_or(timer::deadline_us(SLICE_US), |t| t.min(timer::deadline_us(SLICE_US))));
    }
}

const SLICE_US: u64 = 10_000;
