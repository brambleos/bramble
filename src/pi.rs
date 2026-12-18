//! The locks the kernel keeps for a program that asked a mutex to lend its
//! owner the priority of the thread waiting on it: `FUTEX_LOCK_PI`,
//! `FUTEX_TRYLOCK_PI` and `FUTEX_UNLOCK_PI` of futex(2), which is what the
//! `PI` in those names stands for.
//!
//! A lock is in this table only while the kernel knows about it: while threads
//! wait for it, or while a lock the kernel has given to one of them has not
//! been taken up yet. The uncontended take and give stay in the program's own
//! words - musl does the first compare-and-swap itself and calls the kernel
//! only when that fails - so nothing here runs for a mutex nobody is waiting
//! on, and nothing here runs at all for a program that never asks for the
//! protocol.
//!
//! Every entry point is reached from core 0, where the system-call dispatch
//! answers a futex: that is what lets one lock cover the whole table. A wake
//! is left until after that lock is dropped, so the two are always taken in
//! this order and then a futex bucket's, never the other way round.
//!
//! Nothing here touches hardware: the word in the program's memory is passed
//! in and the answer passed back, so the table runs on a host under a model
//! (tools/pi-host) that plays the threads and their words.
use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::futex::{Key, Sleeper};
use crate::sync::SpinLock;

/// The thread number in the word of a priority-inheriting lock.
pub const TID: u32 = 0x3fff_ffff;
/// The word says the thread that took the lock died holding it.
pub const OWNER_DIED: u32 = 0x4000_0000;
/// The word says threads wait for the lock in the kernel.
pub const WAITERS: u32 = 0x8000_0000;

/// How far up a chain of locks a lent priority travels, and how far the walk
/// that looks for a ring reaches. The chain of a real program is two or three
/// deep; past the limit the boost stops, which costs a late wake to a thread
/// behind a wall of locks and nothing to anybody else.
pub const CHAIN_MAX: usize = 32;

/// What `futex(2)` answers for a lock that would make a thread wait for itself.
/// In the kernel's own convention, that is a negative error.
pub const EDEADLK: i64 = -35;
/// What `futex(2)` answers for a word naming a thread that is not there.
pub const ESRCH: i64 = -3;
/// What `FUTEX_TRYLOCK_PI` answers for a lock somebody else holds.
pub const EBUSY: i64 = -16;

/// Where a thread stands, in one number that orders it against every other: a
/// real-time class above any nice value, a higher real-time priority above a
/// lower one, a nice of -20 above a nice of +19, and the idle class below them
/// all. Only the thread's own standing: what it is lent is the table's
/// business and is kept apart.
pub fn rank(policy: u64, priority: u64, nice: i32) -> u32 {
    match policy {
        1 | 2 => 1000 + priority as u32,
        // The idle class is the one below ordinary, by any nice value.
        5 => 20,
        // SCHED_OTHER and the batch class: ordered by their nice value.
        _ => (100 - nice) as u32,
    }
}

/// What a lending thread gives the thread it lends to: its own rank, one point
/// better. A tie would leave the holder behind its own lender in the run queue,
/// and the point of lending is that the lock comes back first.
pub fn bump(rank: u32) -> u32 {
    if rank == 0 { 0 } else { rank + 1 }
}

/// A thread that has been through a priority-inheriting lock. The entry is
/// there while it waits for a lock, owns a lock somebody else waits for, or
/// has a grant to take up, and goes the moment it has none of them.
struct Thread {
    /// Its own standing, as of the last time the kernel saw it.
    base: u32,
    /// What it is lent by the threads waiting behind its locks, zero for none.
    floor: u32,
    /// The locks it holds, as the kernel knows them.
    owns: Vec<Key>,
    /// The lock it waits for, if it waits for one.
    waits: Option<Key>,
    /// A lock the kernel has given it without having told it yet: the address
    /// it waited on, where it writes the word when it takes the grant up, and
    /// whether the owner died holding the lock.
    grant: Option<Grant>,
}

struct Grant {
    key: Key,
    at: u64,
    died: bool,
}

/// One thread waiting for one lock, best first. `rank` is what the thread
/// carries into the wait, the better of its own standing and its floor.
struct Waiter {
    tid: u32,
    rank: u32,
    /// The address the thread waits on, where it writes the word when its
    /// wait ends in a grant.
    at: u64,
    /// The wait the thread sleeps in: the one a hand-over wakes, and the one
    /// only that, so a stranger's `FUTEX_WAKE` cannot pass for a grant.
    sleeper: Arc<Sleeper>,
}

/// A lock the kernel holds: threads wait for it, or it has been given to one of
/// them and not taken up yet.
struct Lock {
    owner: u32,
    waiters: Vec<Waiter>,
}

/// What `FUTEX_LOCK_PI` and `FUTEX_TRYLOCK_PI` have the caller do with a lock
/// whose word is `word`.
#[derive(Debug, PartialEq, Eq)]
pub enum Locked {
    /// The word names no owner and the kernel holds nobody on this lock: take
    /// it by compare-and-swap of the owner bits from zero to the caller's
    /// number, keeping the mark of a dead owner. Nothing is recorded.
    Take,
    /// The caller is on the waiters list: the word must carry the waiters bit
    /// while it waits, and the caller sleeps until its wait ends.
    Wait,
    /// The answer, a negative error.
    Err(i64),
}

/// What `FUTEX_UNLOCK_PI` is to do with the word.
pub enum Given {
    /// Nothing was waiting: the word goes to nil, at the caller's address.
    Empty,
    /// The caller is not the owner the kernel holds: `EPERM`.
    Held,
    /// The lock went to the best waiter, which is to be woken and writes the
    /// word when it takes the grant up. The caller writes nil at its own
    /// address; an arriving `FUTEX_LOCK_PI` queues behind the grant, because
    /// the kernel's owner is the granted thread and the word is not trusted
    /// while the kernel keeps the lock.
    Next { sleeper: Arc<Sleeper> },
}

/// The kernel's table. One instance behind `TABLE` runs the machine; the host
/// model builds its own.
pub struct Table {
    threads: BTreeMap<u32, Thread>,
    locks: BTreeMap<Key, Lock>,
}

impl Table {
    pub const fn new() -> Self {
        Table {
            threads: BTreeMap::new(),
            locks: BTreeMap::new(),
        }
    }

    fn thread(&mut self, tid: u32, base: u32) -> &mut Thread {
        let t = self.threads.entry(tid).or_insert_with(|| Thread {
            base,
            floor: 0,
            owns: Vec::new(),
            waits: None,
            grant: None,
        });
        t.base = base;
        t
    }

    /// The thread's entry, made when it is missing and left as it stands when
    /// it is not: the standing of a thread is only changed by `note`, which
    /// hears it from the scheduler, never by a neighbour guessing it.
    fn ensure(&mut self, tid: u32, base: u32) -> &mut Thread {
        self.threads.entry(tid).or_insert_with(|| Thread {
            base,
            floor: 0,
            owns: Vec::new(),
            waits: None,
            grant: None,
        })
    }

    /// Writes a thread's lent floor.
    fn set_floor(&mut self, tid: u32, floor: u32) {
        if let Some(t) = self.threads.get_mut(&tid) {
            t.floor = floor;
        }
    }

    /// What the threads waiting behind `tid` lend it: the best carried rank
    /// among the waiters of the locks it holds, one point above; zero for none.
    fn lent(&self, tid: u32) -> u32 {
        let Some(t) = self.threads.get(&tid) else {
            return 0;
        };
        let mut best = 0;
        for key in t.owns.iter() {
            if let Some(lock) = self.locks.get(key) {
                if let Some(w) = lock.waiters.first() {
                    best = best.max(w.rank);
                }
            }
        }
        bump(best)
    }

    /// What a thread carries: its own standing, or what it is lent if better.
    fn carried(&self, tid: u32) -> u32 {
        match self.threads.get(&tid) {
            Some(t) => t.base.max(t.floor),
            None => 0,
        }
    }

    /// Recomputes what one thread is lent, then goes up the lock it waits for
    /// while the answer keeps changing: the thread above sees the carried rank
    /// of the waiter below, which the step below has just brought up to date.
    /// A step reads only the direct waiters of the locks of one thread.
    fn refresh(&mut self, tid: u32) {
        let mut seen = alloc::vec![tid];
        let mut at = tid;
        for _ in 0..CHAIN_MAX {
            let floor = self.lent(at);
            let Some(before) = self.threads.get(&at).map(|t| t.floor) else {
                return;
            };
            if floor == before {
                return;
            }
            self.set_floor(at, floor);
            let Some(key) = self.threads.get(&at).and_then(|t| t.waits) else {
                return;
            };
            let carried = self.carried(at);
            // The thread moved in the order of the lock it waits for: for the
            // hand-over to come, and for what that lock's owner is lent.
            if let Some(lock) = self.locks.get_mut(&key) {
                if let Some(pos) = lock.waiters.iter().position(|w| w.tid == at) {
                    let mut w = lock.waiters.remove(pos);
                    w.rank = carried;
                    let pos = lock.waiters.partition_point(|o| o.rank > w.rank);
                    lock.waiters.insert(pos, w);
                }
            }
            let Some(owner) = self.locks.get(&key).map(|l| l.owner) else {
                return;
            };
            if seen.contains(&owner) {
                return;
            }
            seen.push(owner);
            at = owner;
        }
    }

    /// Whether waiting for `key` would mean waiting for `tid` itself, one link
    /// or thirty away, which is what `EDEADLK` answers. A walk that runs past
    /// the limit answers as a ring: a chain that long ends no better, and core
    /// 0 does not walk further for it.
    fn rings(&self, owner: u32, tid: u32) -> bool {
        let mut at = owner;
        for _ in 0..CHAIN_MAX {
            if at == tid {
                return true;
            }
            let Some(t) = self.threads.get(&at) else {
                return false;
            };
            let Some(key) = t.waits else { return false };
            let Some(lock) = self.locks.get(&key) else {
                return false;
            };
            at = lock.owner;
        }
        true
    }

    /// Gives the lock to its best waiter. The waiter writes the word when it
    /// takes the grant up; until then the lock stays with this `owner`, so a
    /// `FUTEX_LOCK_PI` arriving in between queues behind the grant.
    fn hand_over(&mut self, key: Key, died: bool) -> Option<Arc<Sleeper>> {
        let w = self.locks.get(&key)?.waiters.first()?;
        let (tid, at, sleeper) = (w.tid, w.at, w.sleeper.clone());
        {
            let lock = self.locks.get_mut(&key).unwrap();
            lock.waiters.remove(0);
            lock.owner = tid;
        }
        let t = self.threads.get_mut(&tid)?;
        t.waits = None;
        t.grant = Some(Grant { key, at, died });
        if !t.owns.contains(&key) {
            t.owns.push(key);
        }
        self.refresh(tid);
        Some(sleeper)
    }

    /// Drops a lock that has nobody waiting and no grant to take up.
    fn scrap(&mut self, key: Key) {
        let Some(lock) = self.locks.get(&key) else {
            return;
        };
        if !lock.waiters.is_empty() {
            return;
        }
        if self
            .threads
            .get(&lock.owner)
            .is_some_and(|t| t.grant.as_ref().is_some_and(|g| g.key == key))
        {
            return;
        }
        let owner = lock.owner;
        self.locks.remove(&key);
        if let Some(t) = self.threads.get_mut(&owner) {
            t.owns.retain(|k| *k != key);
        }
        self.gc(owner);
    }

    /// Drops a thread's entry when it neither waits, nor holds a lock the
    /// kernel keeps for a waiter or a grant, nor has a grant to take up.
    fn gc(&mut self, tid: u32) {
        let drop = match self.threads.get(&tid) {
            Some(t) => {
                t.waits.is_none()
                    && t.grant.is_none()
                    && t.owns.iter().all(|k| !self.locks.contains_key(k))
            }
            None => false,
        };
        if drop {
            self.threads.remove(&tid);
        }
    }

    /// Takes a thread off the waiters of the one lock it waits for, drops the
    /// lock if that leaves nobody waiting for it, and brings the floors up to
    /// date.
    fn unwait(&mut self, key: Key, tid: u32) {
        let mut owner = 0;
        if let Some(lock) = self.locks.get_mut(&key) {
            lock.waiters.retain(|w| w.tid != tid);
            owner = lock.owner;
        }
        if let Some(t) = self.threads.get_mut(&tid) {
            if t.waits == Some(key) {
                t.waits = None;
            }
        }
        self.scrap(key);
        self.refresh(owner);
        self.gc(tid);
    }

    /// Tries to get `tid` onto the waiters of a lock whose word is `word`, or
    /// says it can have the word to itself. `at` is the address it waits on;
    /// `try_lock` asks for `FUTEX_TRYLOCK_PI`, which never queues. `lives` says
    /// whether a thread number is still on the machine.
    pub fn lock(
        &mut self,
        key: Key,
        word: u32,
        tid: u32,
        base: u32,
        at: u64,
        sleeper: &Arc<Sleeper>,
        try_lock: bool,
        lives: impl Fn(u32) -> bool,
    ) -> Locked {
        let word_owner = word & TID;
        if let Some(th) = self.threads.get(&tid) {
            if th.owns.contains(&key) || th.grant.as_ref().is_some_and(|g| g.key == key) {
                // The kernel knows this thread holds the lock; the word naming
                // it is answered EDEADLK by the caller before asking here.
                return Locked::Err(EDEADLK);
            }
            if th.waits == Some(key) {
                return if try_lock {
                    Locked::Err(EBUSY)
                } else {
                    Locked::Wait
                };
            }
        }
        let listed = self.locks.contains_key(&key);
        if !listed && word_owner == 0 {
            // Nobody waits and the word names nobody: the caller takes it by
            // compare-and-swap, keeping the mark of a dead owner.
            return Locked::Take;
        }
        // Who the lock names: the kernel's own owner while it keeps the lock,
        // else the word's.
        let boss = if listed {
            self.locks[&key].owner
        } else {
            word_owner
        };
        if boss == tid || self.rings(boss, tid) {
            return Locked::Err(EDEADLK);
        }
        if !lives(boss) {
            return Locked::Err(ESRCH);
        }
        if try_lock {
            return Locked::Err(EBUSY);
        }
        let carried = {
            let th = self.thread(tid, base);
            th.base.max(th.floor)
        };
        self.threads.get_mut(&tid).unwrap().waits = Some(key);
        match self.locks.get_mut(&key) {
            Some(lock) => {
                let pos = lock.waiters.partition_point(|w| w.rank >= carried);
                lock.waiters.insert(
                    pos,
                    Waiter {
                        tid,
                        rank: carried,
                        at,
                        sleeper: sleeper.clone(),
                    },
                );
            }
            None => {
                self.locks.insert(
                    key,
                    Lock {
                        owner: boss,
                        waiters: alloc::vec![Waiter {
                            tid,
                            rank: carried,
                            at,
                            sleeper: sleeper.clone()
                        }],
                    },
                );
            }
        }
        let th = self.ensure(boss, 0);
        if !th.owns.contains(&key) {
            th.owns.push(key);
        }
        self.refresh(boss);
        Locked::Wait
    }

    /// Gives the lock back. `base` is the caller's own standing as the kernel
    /// last heard it. The caller has checked the word names it.
    pub fn unlock(&mut self, key: Key, tid: u32, _base: u32) -> Given {
        let Some(lock) = self.locks.get(&key) else {
            // A lock the kernel was never told of: no thread ever waited on it,
            // or every waiter has gone; the caller holds it alone in the word.
            return Given::Empty;
        };
        if lock.owner != tid {
            return Given::Held;
        }
        if let Some(th) = self.threads.get_mut(&tid) {
            th.owns.retain(|k| *k != key);
        }
        if self.locks[&key].waiters.is_empty() {
            self.locks.remove(&key);
            self.refresh(tid);
            self.gc(tid);
            return Given::Empty;
        }
        match self.hand_over(key, false) {
            Some(sleeper) => {
                self.refresh(tid);
                self.gc(tid);
                Given::Next { sleeper }
            }
            None => Given::Empty,
        }
    }

    /// A waiter leaves without the lock: its time is up, a signal came, or the
    /// wake was not meant for it.
    pub fn cancel(&mut self, tid: u32) {
        let Some(key) = self.threads.get(&tid).and_then(|t| t.waits) else {
            self.gc(tid);
            return;
        };
        self.unwait(key, tid);
    }

    /// Takes up the grant the thread was woken for, if one is standing, and
    /// answers the address it waited on and the word to write there: the new
    /// holder's number, the dead-owner mark if the owner died, and the waiters
    /// bit if others still wait.
    pub fn take_up(&mut self, tid: u32) -> Option<(u64, u32)> {
        let g = self.threads.get_mut(&tid)?.grant.take()?;
        let more = self
            .locks
            .get(&g.key)
            .is_some_and(|l| !l.waiters.is_empty());
        let word = tid | if g.died { OWNER_DIED } else { 0 } | if more { WAITERS } else { 0 };
        if !more {
            // Nobody is behind the new holder: the lock leaves the table with
            // the grant taken up, and lives in the word alone from here.
            let owner = self.locks.remove(&g.key).map(|l| l.owner).unwrap_or(tid);
            if let Some(t) = self.threads.get_mut(&owner) {
                t.owns.retain(|k| *k != g.key);
            }
            self.gc(owner);
            self.gc(tid);
        } else {
            self.refresh(tid);
        }
        Some((g.at, word))
    }

    /// A thread's own standing changed: it changes what it lends and its place
    /// among the waiters of the lock it waits for, if it waits.
    pub fn note(&mut self, tid: u32, base: u32) {
        let Some(th) = self.threads.get_mut(&tid) else {
            return;
        };
        if th.base == base {
            return;
        }
        th.base = base;
        let carried = th.base.max(th.floor);
        let waits = th.waits;
        if let Some(key) = waits {
            if let Some(lock) = self.locks.get_mut(&key) {
                if let Some(pos) = lock.waiters.iter().position(|w| w.tid == tid) {
                    let mut w = lock.waiters.remove(pos);
                    w.rank = carried;
                    let pos = lock.waiters.partition_point(|o| o.rank > w.rank);
                    lock.waiters.insert(pos, w);
                }
                let owner = lock.owner;
                if owner != 0 {
                    self.refresh(owner);
                }
            }
        }
        self.refresh(tid);
    }

    /// Everything a thread that died leaves behind: the locks it held go to
    /// the best of the threads waiting on them, marked with the death, and its
    /// own place in the list of the lock it waited for goes. Answers each lock
    /// handed over with the wait to wake.
    pub fn thread_gone(&mut self, tid: u32) -> Vec<(Key, Arc<Sleeper>)> {
        let Some(th) = self.threads.remove(&tid) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut keys = th.owns;
        if let Some(g) = th.grant {
            keys.push(g.key);
        }
        if let Some(key) = th.waits {
            if let Some(lock) = self.locks.get_mut(&key) {
                lock.waiters.retain(|w| w.tid != tid);
            }
            if self.locks.get(&key).is_some_and(|l| l.waiters.is_empty()) {
                self.locks.remove(&key);
            } else if let Some(owner) = self.locks.get(&key).map(|l| l.owner) {
                self.refresh(owner);
            }
        }
        for key in keys {
            let Some(owner) = self.locks.get(&key).map(|l| l.owner) else {
                continue;
            };
            if owner != tid {
                continue;
            }
            if self.locks.get(&key).is_some_and(|l| l.waiters.is_empty()) {
                self.locks.remove(&key);
                continue;
            }
            if let Some(w) = self.hand_over(key, true) {
                out.push((key, w));
            }
        }
        out
    }

    /// Whether the kernel holds a lock, and whom for.
    #[cfg(test)]
    pub fn held(&self, key: Key) -> Option<u32> {
        self.locks.get(&key).map(|l| l.owner)
    }

    /// What a thread is lent as the table has it.
    pub fn floor(&self, tid: u32) -> u32 {
        self.threads.get(&tid).map_or(0, |t| t.floor)
    }

    /// How many threads have a floor above zero: what the queue's one load
    /// counts.
    pub fn lent_count(&self) -> u32 {
        self.threads.values().filter(|t| t.floor > 0).count() as u32
    }

    /// The waiters of a lock, best first: for the host model's checks.
    #[cfg(test)]
    pub fn waiters(&self, key: Key) -> Vec<(u32, u32)> {
        self.locks.get(&key).map_or(Vec::new(), |l| {
            l.waiters.iter().map(|w| (w.tid, w.rank)).collect()
        })
    }

    /// Every thread the table holds and whether it waits, holds or has a
    /// grant; for the host model's checks.
    #[cfg(test)]
    pub fn threads_held(&self) -> Vec<u32> {
        self.threads.keys().copied().collect()
    }

    /// Nothing left: for the host model's checks.
    #[cfg(test)]
    pub fn empty(&self) -> bool {
        self.threads.is_empty() && self.locks.is_empty()
    }

    /// Drops every trace: for a host model that starts a new scenario.
    #[cfg(test)]
    pub fn clear(&mut self) {
        self.threads.clear();
        self.locks.clear();
    }

    #[cfg(test)]
    pub fn lock_count(&self) -> usize {
        self.locks.len()
    }

    /// The table as text, for a host test's failed check.
    #[cfg(test)]
    pub fn describe(&self) -> alloc::string::String {
        use alloc::format;
        use alloc::string::String;
        let mut out = String::new();
        for (tid, t) in self.threads.iter() {
            out += &format!(
                "t{tid}: base {} floor {} owns {:?} waits {:?} grant {:?}\n",
                t.base,
                t.floor,
                t.owns,
                t.waits,
                t.grant.as_ref().map(|g| (g.key, g.at, g.died))
            );
        }
        for (k, l) in self.locks.iter() {
            out += &format!(
                "l{}: owner {} waiters {:?}\n",
                k.addr,
                l.owner,
                l.waiters
                    .iter()
                    .map(|w| (w.tid, w.rank))
                    .collect::<Vec<_>>()
            );
        }
        out
    }
}

static TABLE: SpinLock<Table> = SpinLock::new(Table::new());

/// How many threads are being lent a standing by somebody waiting behind one
/// of their locks. A machine where this is zero has no thread to pick out of
/// rank order, and the queue reads it once per pick and nothing else: that one
/// load is all a program that never asks for the protocol pays.
static LENT: AtomicU32 = AtomicU32::new(0);

/// Whether any thread is being lent a standing from behind a lock.
pub fn lending() -> bool {
    LENT.load(Ordering::Relaxed) != 0
}

/// What a thread is lent, zero for nothing. Only worth asking when `lending()`
/// says there is something to find.
pub fn floor(tid: u32) -> u32 {
    TABLE.lock().floor(tid)
}

/// Keeps the count the queue reads in step with the table. Called with the
/// table locked, by each entry point that can move a floor.
fn recount(t: &Table) {
    LENT.store(t.lent_count(), Ordering::Relaxed);
}

/// Tries to get `tid` onto the waiters of a lock whose word is `word`, or says
/// the caller can take the word itself. `at` is the address it waits on;
/// `try_lock` asks for `FUTEX_TRYLOCK_PI`, which never queues. `lives` says
/// whether a thread number is still on the machine.
pub fn lock(
    key: Key,
    word: u32,
    tid: u32,
    base: u32,
    at: u64,
    sleeper: &Arc<Sleeper>,
    try_lock: bool,
    lives: impl Fn(u32) -> bool,
) -> Locked {
    let mut t = TABLE.lock();
    let r = t.lock(key, word, tid, base, at, sleeper, try_lock, lives);
    recount(&t);
    r
}

/// Gives the lock back and says who is next. The next holder writes the word
/// when it takes the grant up.
pub fn unlock(key: Key, tid: u32, base: u32) -> Given {
    let mut t = TABLE.lock();
    let r = t.unlock(key, tid, base);
    recount(&t);
    r
}

/// A waiter leaves without the lock.
pub fn cancel(tid: u32) {
    let mut t = TABLE.lock();
    t.cancel(tid);
    recount(&t);
}

/// Takes up a grant, answering the address the thread waited on and the word
/// it writes there.
pub fn take_up(tid: u32) -> Option<(u64, u32)> {
    let mut t = TABLE.lock();
    let r = t.take_up(tid);
    recount(&t);
    r
}

/// A thread's own standing changed.
pub fn note(tid: u32, base: u32) {
    let mut t = TABLE.lock();
    t.note(tid, base);
    recount(&t);
}

/// A thread ended: answers each lock handed over with the wait to wake.
pub fn thread_gone(tid: u32) -> Vec<(Key, Arc<Sleeper>)> {
    let mut t = TABLE.lock();
    let r = t.thread_gone(tid);
    recount(&t);
    r
}

/// Whether the kernel holds a lock, and whom for.
#[cfg(test)]
pub fn held(key: Key) -> u32 {
    TABLE.lock().held(key).unwrap_or(0)
}
