//! Process file descriptors: `pidfd_open` and `pidfd_send_signal`.
//!
//! A pidfd stands for one process, not for the number one process has at the
//! moment. Process numbers come from a counter that wraps, so a bare pid can
//! come round to a later process; every descriptor therefore remembers the birth
//! stamp of the process it was opened for (`src/process.rs`) and refuses both
//! `pidfd_send_signal` and the readable report once that entry is gone, even if
//! the number itself has been handed out again.
//!
//! Cost. Nothing is added to a frame or to a pass of the main loop. Opening one
//! takes a descriptor slot and one entry in the small list below. The paths that
//! end a process read one atomic: with no pidfd open anywhere that is a single
//! relaxed load and a return. Polling one reads one atomic.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use super::event;
use super::files::{self, Desc, Table};
use crate::process::{self, Kind};
use crate::syscall::{EBADF, EINVAL, EMFILE, ENOMEM, EPERM, ESRCH};

/// The highest signal number the kernel knows, and the answer over it.
const NSIG: u64 = 64;

/// One open descriptor. `poll` answers from `wake`, which is raised once when
/// the process this handle names ends, by `ended` below.
pub struct Handle {
    pub pid: u32,
    pub born: u64,
    wake: Arc<event::Counter>,
}

pub type PidFd = Arc<Handle>;

/// The same handles, reachable by the process that ended. An entry leaves with
/// the last holder, so the list is never longer than the open descriptors of the
/// whole machine.
static GATES: crate::sync::SpinLock<Vec<Arc<Handle>>> = crate::sync::SpinLock::new(Vec::new());
/// Set when that list has anything in it, so the exit path of every other
/// process never has to take the lock.
static WATCHING: AtomicBool = AtomicBool::new(false);

/// `pidfd_open(pid, flags)`. Only flags 0 is understood. `PIDFD_THREAD` would
/// name one thread rather than the process, and the signalling flags are newer
/// than the call's own meaning here, so both are refused rather than taken and
/// ignored.
pub fn open(table: &mut Table, pid: i64, flags: u64) -> i64 {
    if flags != 0 {
        return EINVAL;
    }
    // A process number is an `int` in the calling convention, so the low four
    // bytes are what was asked for: a caller that passed -1 in a register whose
    // upper half it did not clear means -1, not four billion.
    let pid = pid as i32 as i64;
    if pid <= 0 {
        return EINVAL;
    }
    let Some((_, _, born, _)) = process::peek(pid as u32) else { return ESRCH };
    let handle = Arc::new(Handle { pid: pid as u32, born, wake: event::Counter::watch() });
    let mut list = GATES.lock();
    if list.try_reserve(1).is_err() {
        return ENOMEM;
    }
    prune(&mut list);
    list.push(handle.clone());
    WATCHING.store(true, Ordering::Release);
    drop(list);
    // A process that has finished is readable the moment its descriptor opens, and
    // the look above and the push above are not one act: the process can end in
    // between, and its ending found no handle in the list to ring. So it is asked
    // again once the handle is where an ending can reach it, and anything that says
    // it is done - gone, a zombie, or born again under a stamp that is not this one
    // - is rung here. Without this the descriptor sits unreadable for ever and a
    // poll of it waits out its timeout, which is the one answer a pidfd may not
    // give: the process is over, the caller is told.
    if process::peek(pid as u32).is_none_or(|(_, _, now, zombie)| zombie || now != born) {
        handle.wake.ring();
    }
    table.install(Desc::Pidfd(handle), false).map_or(EMFILE, |fd| fd as i64)
}

/// `pidfd_send_signal(pidfd, sig, info, flags)`. The permission rule is the one
/// `kill(2)` uses, and the descriptor must still stand for a live process.
pub fn send_signal(table: &Table, from: u32, fd: u64, sig: u64, info: u64, flags: u64) -> i64 {
    if flags != 0 || info != 0 {
        // A payload would need SI_QUEUE and a queue this kernel does not keep
        // for pidfd, and an empty `siginfo` carries nothing a plain signal does
        // not, so the call refuses both rather than answering them quietly.
        return EINVAL;
    }
    if sig > NSIG {
        return EINVAL;
    }
    let Some(desc) = table.desc(fd) else { return EBADF };
    // The handle is taken out and the descriptor let go before anything is
    // delivered, so no lock or borrow is held across the post.
    let Ok(guard) = desc.try_borrow() else { return EBADF };
    let Desc::Pidfd(handle) = &*guard else { return EBADF };
    let handle = handle.clone();
    let (uid, ruid) = (table.uid(), table.ruid);
    drop(guard);
    deliver(&handle, sig as u32, uid, ruid, from)
}

/// Deliver to the process one handle names, or say why it cannot be delivered.
fn deliver(handle: &Handle, sig: u32, uid: u32, ruid: u32, from: u32) -> i64 {
    let Some((puid, kind, born, zombie)) = process::peek(handle.pid) else { return ESRCH };
    // The number is there and the process is not: this descriptor belongs to one
    // that ended, so nothing may reach whoever holds the number now.
    if born != handle.born || zombie {
        return ESRCH;
    }
    if sig == 0 {
        return 0;
    }
    if uid != 0 && puid != uid && puid != ruid {
        return EPERM;
    }
    if kind == Kind::Window {
        // A window app is signalled through the desktop, the only place that can
        // close it without leaving its windows behind.
        super::procfs::signal("pidfd", uid, ruid, handle.pid as i64, sig as i64)
    } else if process::post(handle.pid, sig, from, ruid) {
        files::wake();
        0
    } else {
        ESRCH
    }
}

/// A process has ended, or became a zombie, which counts as ended for a
/// descriptor. `born` is the stamp the entry carried, 0 when there was no entry.
pub fn ended(pid: u32, born: u64) {
    if !WATCHING.load(Ordering::Acquire) {
        return;
    }
    let mut rang = 0;
    {
        let mut list = GATES.lock();
        for h in list.iter() {
            if h.pid == pid && (born == 0 || h.born == born) {
                h.wake.ring();
                rang += 1;
            }
        }
        prune(&mut list);
        if list.is_empty() {
            WATCHING.store(false, Ordering::Release);
        }
    }
    if rang > 0 {
        files::wake();
    }
}

/// The process one of this table's descriptors names, for `waitid(P_PIDFD, fd)`.
/// Nothing is delivered and nothing is waited for here; it is the same lookup a
/// signal does, with the same answer when the process has gone.
pub fn pid_of(table: &Table, fd: u64) -> Result<u32, i64> {
    let Some(desc) = table.desc(fd) else { return Err(EBADF) };
    let Ok(guard) = desc.try_borrow() else { return Err(EBADF) };
    let Desc::Pidfd(handle) = &*guard else { return Err(EINVAL) };
    let (pid, born) = (handle.pid, handle.born);
    drop(guard);
    match process::peek(pid) {
        // A process that ended is still a process `waitid` can be waiting for,
        // and it is the one this descriptor names; a number that belongs to a
        // later process is not.
        Some((_, _, now, _)) if now == born => Ok(pid),
        _ => Err(ESRCH),
    }
}

/// What `readlink` of `/proc/self/fd/N` answers for one.
pub fn path(h: &Handle) -> String {
    format!("anon_inode:[pidfd] pid={}", h.pid)
}

/// The key a waiter on this descriptor is filed under.
pub fn key(h: &Handle) -> usize {
    h.wake.key()
}


impl Handle {
    /// Ready once the process has ended, and never writable: `poll`, `select`
    /// and `epoll` all answer from here, so the readiness of a descriptor and
    /// the readiness of the process are the same fact in one place.
    pub fn ready(&self) -> bool {
        self.wake.ready()
    }

    /// The counter the readiness comes from, for the fast side of `poll`.
    pub(super) fn counter(&self) -> Arc<event::Counter> {
        self.wake.clone()
    }
}

/// Forget the handles whose descriptor has been closed.
fn prune(list: &mut Vec<Arc<Handle>>) {
    list.retain(|h| Arc::strong_count(h) > 1);
}
