//! System V message queues: msgget, msgsnd, msgrcv and msgctl, as their manual
//! pages describe them. A program that waits here is woken by its own queue and
//! by nothing else: each queue has one key for a message that came and one for
//! room that was made.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use super::files::{self, BLOCK, Stirs, Table};
use super::shm::{EIDRM, E2BIG, IPC_CREAT, IPC_EXCL, IPC_INFO, IPC_PRIVATE, IPC_RMID, IPC_SET, IPC_STAT, PERM, allows, may_change, owner_of, perm_bytes};
use crate::sync::SpinLock;
use crate::syscall::{EACCES, EAGAIN, EEXIST, EFAULT, EINVAL, ENOENT, ENOMEM, ENOSPC, ENOSYS, EPERM};
use crate::task::Task;
use crate::{clock, process};

const MSGMAX: u64 = 8192;
const MSGMNB: u64 = 16384;
const MSGMNI: usize = 512;
const IPC_NOWAIT: u64 = 0o4000;
const MSG_NOERROR: u64 = 0o10000;
const MSG_EXCEPT: u64 = 0o20000;
const MSG_COPY: u64 = 0o40000;
const MSG_STAT: u64 = 11;
const MSG_INFO: u64 = 12;
const MSG_STAT_ANY: u64 = 13;
const ENOMSG: i64 = -42;
const MSQID_DS: usize = 120;
const MSGINFO: usize = 32;
const TYPE: u64 = 8;

struct Message {
    kind: i64,
    data: Vec<u8>,
}

struct Queue {
    id: i32,
    key: i32,
    mode: u32,
    owner: [u32; 4],
    messages: VecDeque<Message>,
    bytes: u64,
    most: u64,
    /// The last to send and the last to receive, and when each did.
    pids: [u32; 2],
    times: [u64; 3],
}

impl Queue {
    fn may(&self, table: &Table, want: u32) -> bool {
        let maker = table.uid() == self.owner[2];
        allows(self.mode, if maker { (self.owner[2], self.owner[3]) } else { (self.owner[0], self.owner[1]) }, table, want)
    }

    /// Which message `msgtyp` and the flags ask for.
    fn pick(&self, kind: i64, flags: u64) -> Option<usize> {
        match kind {
            0 => (!self.messages.is_empty()).then_some(0),
            1.. if flags & MSG_EXCEPT != 0 => self.messages.iter().position(|m| m.kind != kind),
            1.. => self.messages.iter().position(|m| m.kind == kind),
            _ => {
                let most = kind.unsigned_abs();
                let low = self.messages.iter().map(|m| m.kind).filter(|k| k.unsigned_abs() <= most).min()?;
                self.messages.iter().position(|m| m.kind == low)
            }
        }
    }

    fn stat(&self) -> [u8; MSQID_DS] {
        let mut b = [0u8; MSQID_DS];
        b[..PERM].copy_from_slice(&perm_bytes(self.key, self.owner, self.mode, 0));
        let words = [self.times[0], self.times[1], self.times[2], self.bytes, self.messages.len() as u64, self.most, self.pids[0] as u64 | (self.pids[1] as u64) << 32];
        for (k, v) in words.iter().enumerate() {
            b[PERM + k * 8..PERM + 8 + k * 8].copy_from_slice(&v.to_le_bytes());
        }
        b
    }
}

struct Queues {
    all: Vec<Queue>,
    next: i32,
}

static QUEUES: SpinLock<Queues> = SpinLock::new(Queues { all: Vec::new(), next: 1 });

impl Queues {
    fn find(&mut self, id: u64) -> Option<&mut Queue> {
        self.all.iter_mut().find(|q| q.id == id as i32)
    }
}

/// What a thread waits on: a message in this queue, or room for one. No address
/// looks like these, which is what the other keys are.
fn key(id: i32, room: bool) -> usize {
    1 << 62 | (id as usize) << 1 | room as usize
}

fn wait(table: &mut Table, mut stirs: Option<Stirs>, on: usize) -> i64 {
    Stirs::add_key(&mut stirs, on);
    table.stirs = stirs;
    table.retry_until = Some(u64::MAX);
    BLOCK
}

pub fn msgget(table: &Table, key: u64, flags: u64) -> i64 {
    let key = key as i32;
    let mut queues = QUEUES.lock();
    if key as u64 != IPC_PRIVATE {
        if let Some(q) = queues.all.iter().find(|q| q.key == key) {
            if flags & IPC_CREAT != 0 && flags & IPC_EXCL != 0 {
                return EEXIST;
            }
            return if q.may(table, ((flags >> 6 | flags >> 3 | flags) & 6) as u32) { q.id as i64 } else { EACCES };
        }
        if flags & IPC_CREAT == 0 {
            return ENOENT;
        }
    }
    if queues.all.len() >= MSGMNI {
        return ENOSPC;
    }
    if queues.all.try_reserve(1).is_err() {
        return ENOMEM;
    }
    let id = queues.next;
    queues.next = if id >= i32::MAX - 1 { 1 } else { id + 1 };
    queues.all.push(Queue { id, key, mode: (flags & 0o777) as u32, owner: owner_of(table), messages: VecDeque::new(), bytes: 0, most: MSGMNB, pids: [0; 2], times: [0, 0, clock::now()] });
    id as i64
}

pub fn msgsnd(task: &Task, table: &mut Table, id: u64, at: u64, len: u64, flags: u64) -> i64 {
    let again = table.retry_until.take().is_some();
    if len > MSGMAX || id as i32 <= 0 {
        return EINVAL;
    }
    let Some(raw) = task.read(at, TYPE) else { return EFAULT };
    let kind = i64::from_le_bytes(raw[..8].try_into().unwrap());
    if kind < 1 {
        return EINVAL;
    }
    let Some(data) = (if len == 0 { Some(Vec::new()) } else { task.read(at.wrapping_add(TYPE), len) }) else { return EFAULT };
    let stirs = Some(Stirs::start());
    let mut queues = QUEUES.lock();
    let Some(q) = queues.find(id) else { return if again { EIDRM } else { EINVAL } };
    if !q.may(table, 2) {
        return EACCES;
    }
    if q.bytes + len > q.most || q.messages.len() as u64 >= q.most {
        return if flags & IPC_NOWAIT != 0 { EAGAIN } else { wait(table, stirs, key(q.id, true)) };
    }
    if q.messages.try_reserve(1).is_err() {
        return ENOMEM;
    }
    q.messages.push_back(Message { kind, data });
    q.bytes += len;
    q.pids[0] = process::current();
    q.times[0] = clock::now();
    let on = key(q.id, false);
    drop(queues);
    files::stir(on);
    0
}

pub fn msgrcv(task: &mut Task, table: &mut Table, id: u64, at: u64, len: u64, kind: i64, flags: u64) -> i64 {
    let again = table.retry_until.take().is_some();
    if flags & MSG_COPY != 0 {
        return if flags & IPC_NOWAIT == 0 || flags & MSG_EXCEPT != 0 { EINVAL } else { ENOSYS };
    }
    if len > i64::MAX as u64 || id as i32 <= 0 {
        return EINVAL;
    }
    let stirs = Some(Stirs::start());
    let mut queues = QUEUES.lock();
    let Some(q) = queues.find(id) else { return if again { EIDRM } else { EINVAL } };
    if !q.may(table, 4) {
        return EACCES;
    }
    let Some(i) = q.pick(kind, flags) else {
        return if flags & IPC_NOWAIT != 0 { ENOMSG } else { wait(table, stirs, key(q.id, false)) };
    };
    if q.messages[i].data.len() as u64 > len && flags & MSG_NOERROR == 0 {
        return E2BIG;
    }
    let Some(m) = q.messages.remove(i) else { return EINVAL };
    q.bytes -= m.data.len() as u64;
    q.pids[1] = process::current();
    q.times[1] = clock::now();
    let on = key(q.id, true);
    drop(queues);
    files::stir(on);
    let n = m.data.len().min(len as usize);
    if task.write(at, &m.kind.to_le_bytes()) && (n == 0 || task.write(at.wrapping_add(TYPE), &m.data[..n])) { n as i64 } else { EFAULT }
}

pub fn msgctl(task: &mut Task, table: &Table, id: u64, cmd: u64, buf: u64) -> i64 {
    let cmd = cmd & 0xff;
    let mut queues = QUEUES.lock();
    if matches!(cmd, IPC_INFO | MSG_INFO) {
        let (count, bytes) = queues.all.iter().fold((0, 0), |(n, b), q| (n + q.messages.len(), b + q.bytes));
        let used = cmd == MSG_INFO;
        let words = [if used { queues.all.len() as i32 } else { 0 }, if used { count as i32 } else { 0 }, MSGMAX as i32, MSGMNB as i32, MSGMNI as i32, 0, if used { bytes as i32 } else { 0 }];
        let last = queues.all.len().saturating_sub(1) as i64;
        drop(queues);
        let mut b = [0u8; MSGINFO];
        for (k, v) in words.iter().enumerate() {
            b[k * 4..k * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        return if task.write(buf, &b) { last } else { EFAULT };
    }
    let found = if matches!(cmd, MSG_STAT | MSG_STAT_ANY) { queues.all.get(id as usize).map(|_| id as usize) } else { queues.all.iter().position(|q| q.id == id as i32) };
    let Some(i) = found else { return EINVAL };
    let q = &mut queues.all[i];
    let keys = [key(q.id, false), key(q.id, true)];
    match cmd {
        IPC_RMID => {
            if !may_change(q.owner, table) {
                return EPERM;
            }
            let gone = queues.all.remove(i);
            drop(queues);
            drop(gone);
            keys.into_iter().for_each(files::stir);
            0
        }
        IPC_SET => {
            if !may_change(q.owner, table) {
                return EPERM;
            }
            let Some(raw) = task.read(buf, MSQID_DS as u64) else { return EFAULT };
            let word = |at: usize| u32::from_le_bytes(raw[at..at + 4].try_into().unwrap());
            let most = u64::from_le_bytes(raw[88..96].try_into().unwrap());
            if most > MSGMNB && table.uid() != 0 {
                return EPERM;
            }
            (q.owner[0], q.owner[1], q.mode, q.most) = (word(4), word(8), word(20) & 0o777, most);
            q.times[2] = clock::now();
            drop(queues);
            keys.into_iter().for_each(files::stir);
            0
        }
        IPC_STAT | MSG_STAT | MSG_STAT_ANY => {
            if cmd != MSG_STAT_ANY && !q.may(table, 4) {
                return EACCES;
            }
            let (b, id) = (q.stat(), q.id as i64);
            drop(queues);
            match task.write(buf, &b) {
                false => EFAULT,
                true if cmd == IPC_STAT => 0,
                true => id,
            }
        }
        _ => EINVAL,
    }
}
