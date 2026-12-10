use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use super::event::{Event, Kind};
use super::files::{self, BLOCK, Desc, PipeEnd, Table};
use crate::sync::SpinLock;
use crate::syscall::{self, EBADF, EFAULT, EINVAL, TIMESPEC};
use crate::task::Task;
use crate::{clock, process, timer};

const O_ACCMODE: u64 = 3;
const O_CREAT: u64 = 0o100;
const O_EXCL: u64 = 0o200;
const MQ_PRIO_MAX: u64 = 32768;
const MSG_MAX: i64 = 10;
const MSGSIZE_MAX: i64 = 8192;
const HARD_MSGMAX: i64 = 65536;
const HARD_MSGSIZEMAX: i64 = 16 << 20;
const QUEUES_MAX: usize = 256;
const BYTES_MAX: u64 = 819_200;
const NODE: u64 = 48;
const NAME_MAX: usize = 255;
const ATTR: u64 = 64;
const SIGEVENT: u64 = 64;
const COOKIE: u64 = 32;
const SIGEV_SIGNAL: u32 = 0;
const SIGEV_NONE: u32 = 1;
const SIGEV_THREAD: u32 = 2;
const WOKEN: u8 = 1;
const REMOVED: u8 = 2;
const WAIT_US: u64 = 50_000;
const NANOS: u64 = 1_000_000_000;
const ENAMETOOLONG: i64 = -36;
const EMSGSIZE: i64 = -90;
const EOVERFLOW: i64 = -75;
const ENOTSOCK: i64 = -88;
const ECONNREFUSED: i64 = -111;
const EBUSY: i64 = -16;

enum Note {
    Quiet,
    Signal { sig: u32, value: u64 },
    Thread { pipe: PipeEnd, cookie: Vec<u8> },
}

struct Watcher {
    pid: u32,
    by: u64,
    note: Note,
}

pub struct Queue {
    name: String,
    mode: u32,
    uid: u32,
    gid: u32,
    maxmsg: u64,
    msgsize: u64,
    msgs: Vec<(u32, Vec<u8>)>,
    watcher: Option<Watcher>,
    waiting: u64,
    charge: (u32, u64),
}

impl Queue {
    fn bytes(&self) -> u64 {
        self.msgs.iter().map(|m| m.1.len() as u64).sum()
    }

    fn unwatch(&mut self) {
        if let Some(Watcher { note: Note::Thread { pipe, mut cookie }, .. }) = self.watcher.take() {
            cookie[COOKIE as usize - 1] = REMOVED;
            pipe.offer(&cookie);
        }
    }

    fn notify(&mut self, from: u32, uid: u32) {
        let Some(w) = self.watcher.take() else { return };
        match w.note {
            Note::Quiet => {}
            Note::Signal { sig: 0, .. } => {}
            Note::Signal { sig, value } => {
                NOTES.lock().0.retain(|n| !(n.0 == w.pid && n.1 == sig));
                NOTES.lock().0.push((w.pid, sig, from, uid, value));
                if !process::post(w.pid, sig, from, uid) {
                    NOTES.lock().0.retain(|n| !(n.0 == w.pid && n.1 == sig));
                }
            }
            Note::Thread { pipe, mut cookie } => {
                cookie[COOKIE as usize - 1] = WOKEN;
                pipe.offer(&cookie);
            }
        }
    }

    fn allows(&self, uid: u32, groups: &[u32], read: bool, write: bool) -> bool {
        if uid == 0 {
            return true;
        }
        let bits = if uid == self.uid {
            self.mode >> 6
        } else if groups.contains(&self.gid) {
            self.mode >> 3
        } else {
            self.mode
        };
        (!read || bits & 4 != 0) && (!write || bits & 2 != 0)
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        let (uid, bytes) = self.charge;
        let mut c = CHARGES.lock();
        if let Some(e) = c.0.iter_mut().find(|e| e.0 == uid) {
            e.1 = e.1.saturating_sub(bytes);
        }
        COUNT.fetch_sub(1, Ordering::Relaxed);
    }
}

pub struct Mqd {
    queue: Rc<RefCell<Queue>>,
    read: bool,
    write: bool,
    serial: u64,
    pos: usize,
}

impl Mqd {
    pub fn poll(&self) -> (bool, bool) {
        let q = self.queue.borrow();
        (!q.msgs.is_empty(), (q.msgs.len() as u64) < q.maxmsg)
    }

    pub fn name(&self) -> String {
        format!("/{}", self.queue.borrow().name)
    }

    pub fn access(&self) -> i64 {
        match (self.read, self.write) {
            (true, true) => 2,
            (false, true) => 1,
            _ => 0,
        }
    }

    pub fn status(&mut self, task: &mut Task, ptr: u64, len: u64) -> i64 {
        let q = self.queue.borrow();
        let (notify, signo, pid) = match &q.watcher {
            Some(Watcher { pid, note: Note::Signal { sig, .. }, .. }) => (SIGEV_SIGNAL, *sig, *pid),
            Some(Watcher { pid, note: Note::Quiet, .. }) => (SIGEV_NONE, 0, *pid),
            Some(Watcher { pid, note: Note::Thread { .. }, .. }) => (SIGEV_THREAD, 0, *pid),
            None => (0, 0, 0),
        };
        let text = format!("QSIZE:{:<10} NOTIFY:{:<5} SIGNO:{:<5} NOTIFY_PID:{:<6}\n", q.bytes(), notify, signo, pid);
        drop(q);
        let rest = &text.as_bytes()[self.pos.min(text.len())..];
        let n = rest.len().min(len as usize);
        if !task.write(ptr, &rest[..n]) {
            return EFAULT;
        }
        self.pos += n;
        n as i64
    }
}

impl Drop for Mqd {
    fn drop(&mut self) {
        let mut q = self.queue.borrow_mut();
        if q.watcher.as_ref().is_some_and(|w| w.by == self.serial) {
            q.unwatch();
        }
    }
}

struct Names(Vec<Rc<RefCell<Queue>>>);

unsafe impl Send for Names {}

static NAMES: SpinLock<Names> = SpinLock::new(Names(Vec::new()));
static CHARGES: SpinLock<Charges> = SpinLock::new(Charges(Vec::new()));
static NOTES: SpinLock<Notes> = SpinLock::new(Notes(Vec::new()));
static COUNT: AtomicUsize = AtomicUsize::new(0);
static SERIAL: AtomicU64 = AtomicU64::new(1);

struct Charges(Vec<(u32, u64)>);
struct Notes(Vec<(u32, u32, u32, u32, u64)>);

pub fn take_note(pid: u32, sig: u32) -> Option<(u32, u32, u64)> {
    let mut n = NOTES.lock();
    let at = n.0.iter().position(|e| e.0 == pid && e.1 == sig)?;
    let e = n.0.swap_remove(at);
    Some((e.2, e.3, e.4))
}

fn check_name(task: &Task, ptr: u64) -> Result<String, i64> {
    if ptr == 0 {
        return Err(EFAULT);
    }
    let name = super::app::path_of(task, ptr).ok_or(EFAULT)?;
    if name.is_empty() {
        return Err(syscall::ENOENT);
    }
    if name.len() > NAME_MAX {
        return Err(ENAMETOOLONG);
    }
    if name.contains('/') || name == "." || name == ".." {
        return Err(syscall::EACCES);
    }
    Ok(name)
}

fn word(b: &[u8], at: usize) -> i64 {
    i64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

fn with_mqd<R>(table: &Table, fd: u64, f: impl FnOnce(&mut Mqd, bool) -> R) -> Result<R, i64> {
    let desc = table.desc(fd).ok_or(EBADF)?;
    let mut d = desc.borrow_mut();
    match &mut *d {
        Desc::Event(Event { kind: Kind::Queue(m), nonblock }) => Ok(f(m, *nonblock)),
        _ => Err(EBADF),
    }
}

pub fn open(task: &Task, table: &mut Table, admin: bool, [at, flags, mode, attr]: [u64; 4], umask: u16) -> i64 {
    let name = match check_name(task, at) {
        Ok(n) => n,
        Err(e) => return e,
    };
    let access = flags & O_ACCMODE;
    let found = NAMES.lock().0.iter().find(|q| q.borrow().name == name).cloned();
    let (read, write) = (access != 1, access != 0);
    let queue = match found {
        Some(_) if flags & O_CREAT != 0 && flags & O_EXCL != 0 => return syscall::EEXIST,
        Some(q) => {
            if access == O_ACCMODE {
                return EINVAL;
            }
            if !q.borrow().allows(table.uid(), &table.groups, read, write) {
                return syscall::EACCES;
            }
            q
        }
        None if flags & O_CREAT == 0 => return syscall::ENOENT,
        None => {
            let (maxmsg, msgsize) = if attr == 0 {
                (MSG_MAX, MSGSIZE_MAX)
            } else {
                let Some(b) = task.read(attr, ATTR) else { return EFAULT };
                let (maxmsg, msgsize) = (word(&b, 8), word(&b, 16));
                if maxmsg <= 0 || msgsize <= 0 {
                    return EINVAL;
                }
                let (hm, hs) = if admin { (HARD_MSGMAX, HARD_MSGSIZEMAX) } else { (MSG_MAX, MSGSIZE_MAX) };
                if maxmsg > hm || msgsize > hs {
                    return EINVAL;
                }
                if (msgsize as u64).checked_mul(maxmsg as u64).is_none() {
                    return EOVERFLOW;
                }
                (maxmsg, msgsize)
            };
            if access == O_ACCMODE {
                return EINVAL;
            }
            if COUNT.load(Ordering::Relaxed) >= QUEUES_MAX && !admin {
                return syscall::ENOSPC;
            }
            let (maxmsg, msgsize) = (maxmsg as u64, msgsize as u64);
            let cost = maxmsg * msgsize + maxmsg * NODE + maxmsg.min(MQ_PRIO_MAX) * NODE;
            let uid = table.uid();
            {
                let mut c = CHARGES.lock();
                let used = c.0.iter().find(|e| e.0 == uid).map_or(0, |e| e.1);
                if used.checked_add(cost).is_none_or(|t| t > BYTES_MAX) {
                    return syscall::EMFILE;
                }
                match c.0.iter_mut().find(|e| e.0 == uid) {
                    Some(e) => e.1 += cost,
                    None => c.0.push((uid, cost)),
                }
            }
            COUNT.fetch_add(1, Ordering::Relaxed);
            let q = Rc::new(RefCell::new(Queue {
                name: name.clone(),
                mode: (mode as u32) & 0o777 & !(umask as u32),
                uid,
                gid: table.gid(),
                maxmsg,
                msgsize,
                msgs: Vec::new(),
                watcher: None,
                waiting: 0,
                charge: (uid, cost),
            }));
            NAMES.lock().0.push(q.clone());
            q
        }
    };
    let m = Mqd { queue, read, write, serial: SERIAL.fetch_add(1, Ordering::Relaxed), pos: 0 };
    let e = Event { kind: Kind::Queue(m), nonblock: flags & files::O_NONBLOCK != 0 };
    table.install(Desc::Event(e), true).map_or(syscall::EMFILE, |fd| fd as i64)
}

pub fn unlink(task: &Task, uid: u32, at: u64) -> i64 {
    let name = match check_name(task, at) {
        Ok(n) => n,
        Err(e) => return e,
    };
    let mut names = NAMES.lock();
    let Some(i) = names.0.iter().position(|q| q.borrow().name == name) else { return syscall::ENOENT };
    if uid != 0 && names.0[i].borrow().uid != uid {
        return syscall::EPERM;
    }
    let gone = names.0.remove(i);
    drop(names);
    drop(gone);
    0
}

fn deadline(task: &Task, at: u64) -> Result<Option<u64>, i64> {
    if at == 0 {
        return Ok(None);
    }
    let spec = task.read(at, TIMESPEC).ok_or(EFAULT)?;
    let (sec, nsec) = (word(&spec, 0), word(&spec, 8));
    if sec < 0 || !(0..NANOS as i64).contains(&nsec) {
        return Err(EINVAL);
    }
    Ok(Some((sec as u64).saturating_mul(NANOS).saturating_add(nsec as u64)))
}

fn wait(until: Option<u64>, retry: &mut Option<u64>) -> i64 {
    match until {
        Some(end) => {
            let now = clock::now_ns();
            if now >= end {
                return syscall::ETIMEDOUT;
            }
            *retry = Some(timer::deadline_us(((end - now) / 1000).max(1)));
            BLOCK
        }
        None => BLOCK,
    }
}

pub fn send(task: &Task, table: &Table, [fd, at, len, prio, timeout]: [u64; 5], from: u32, retry: &mut Option<u64>) -> i64 {
    if prio >= MQ_PRIO_MAX {
        return EINVAL;
    }
    let until = match deadline(task, timeout) {
        Ok(u) => u,
        Err(e) => return e,
    };
    let uid = table.uid();
    let r = with_mqd(table, fd, |m, nonblock| {
        if !m.write {
            return EBADF;
        }
        let mut q = m.queue.borrow_mut();
        if len > q.msgsize {
            return EMSGSIZE;
        }
        let Some(data) = (if len == 0 { Some(Vec::new()) } else { task.read(at, len) }) else { return EFAULT };
        if q.msgs.len() as u64 >= q.maxmsg {
            return if nonblock { syscall::EAGAIN } else { wait(until, retry) };
        }
        let prio = prio as u32;
        let spot = q.msgs.iter().position(|(p, _)| *p < prio).unwrap_or(q.msgs.len());
        q.msgs.insert(spot, (prio, data));
        if q.msgs.len() == 1 && q.waiting <= timer::now() {
            q.notify(from, uid);
        }
        files::wake();
        0
    });
    r.unwrap_or_else(|e| e)
}

pub fn receive(task: &mut Task, table: &Table, [fd, at, len, prio_at, timeout]: [u64; 5], retry: &mut Option<u64>) -> i64 {
    let until = match deadline(task, timeout) {
        Ok(u) => u,
        Err(e) => return e,
    };
    let r = with_mqd(table, fd, |m, nonblock| {
        if !m.read {
            return EBADF;
        }
        let mut q = m.queue.borrow_mut();
        if len < q.msgsize {
            return EMSGSIZE;
        }
        let Some((prio, data)) = q.msgs.first() else {
            if nonblock {
                return syscall::EAGAIN;
            }
            q.waiting = timer::deadline_us(WAIT_US);
            return wait(until, retry);
        };
        if (!data.is_empty() && !task.write(at, data)) || (prio_at != 0 && !task.write(prio_at, &prio.to_le_bytes())) {
            return EFAULT;
        }
        let n = data.len() as i64;
        q.msgs.remove(0);
        q.waiting = 0;
        files::wake();
        n
    });
    r.unwrap_or_else(|e| e)
}

pub fn notify(task: &Task, table: &Table, fd: u64, at: u64, pid: u32) -> i64 {
    let note = if at == 0 {
        None
    } else {
        let Some(b) = task.read(at, SIGEVENT) else { return EFAULT };
        let value = u64::from_le_bytes(b[0..8].try_into().unwrap());
        let signo = u32::from_le_bytes(b[8..12].try_into().unwrap());
        let kind = u32::from_le_bytes(b[12..16].try_into().unwrap());
        Some(match kind {
            SIGEV_NONE => Note::Quiet,
            SIGEV_SIGNAL if signo > 64 => return EINVAL,
            SIGEV_SIGNAL => Note::Signal { sig: signo, value },
            SIGEV_THREAD => {
                let Some(cookie) = task.read(value, COOKIE) else { return EFAULT };
                let Some(desc) = table.desc(signo as u64) else { return EBADF };
                let pipe = match &*desc.borrow() {
                    Desc::Socket(s) => match super::sock::netlink_writer(s) {
                        Some(p) => p,
                        None => return ECONNREFUSED,
                    },
                    _ => return ENOTSOCK,
                };
                Note::Thread { pipe, cookie }
            }
            _ => return EINVAL,
        })
    };
    let r = with_mqd(table, fd, |m, _| {
        let mut q = m.queue.borrow_mut();
        match note {
            None => {
                if q.watcher.as_ref().is_some_and(|w| w.pid == pid) {
                    q.unwatch();
                }
                0
            }
            Some(_) if q.watcher.is_some() => EBUSY,
            Some(note) => {
                q.watcher = Some(Watcher { pid, by: m.serial, note });
                0
            }
        }
    });
    r.unwrap_or_else(|e| e)
}

pub fn getsetattr(task: &mut Task, table: &Table, fd: u64, new: u64, old: u64) -> i64 {
    let flags = if new == 0 {
        None
    } else {
        let Some(b) = task.read(new, ATTR) else { return EFAULT };
        let f = word(&b, 0) as u64;
        if f & !files::O_NONBLOCK != 0 {
            return EINVAL;
        }
        Some(f)
    };
    let desc = match table.desc(fd) {
        Some(d) => d,
        None => return EBADF,
    };
    let mut d = desc.borrow_mut();
    let Desc::Event(Event { kind: Kind::Queue(m), nonblock }) = &mut *d else { return EBADF };
    let q = m.queue.borrow();
    let mut out = [0u8; ATTR as usize];
    let was = if *nonblock { files::O_NONBLOCK } else { 0 };
    for (i, v) in [was, q.maxmsg, q.msgsize, q.msgs.len() as u64].iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
    }
    drop(q);
    if let Some(f) = flags {
        *nonblock = f & files::O_NONBLOCK != 0;
    }
    if old != 0 && !task.write(old, &out) {
        return EFAULT;
    }
    0
}
