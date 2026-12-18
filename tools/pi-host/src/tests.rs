//! A model of the threads and the words they lock with, driven through
//! `pi::Table`, with the table's own invariants checked after every step.
//!
//! The model plays the kernel's caller: the word in the memory, the
//! compare-and-swap a take is, the waiters bit a waiter leaves, the grant the
//! waking thread writes when its wait ends. Its bookkeeping is the plain
//! picture a program has - who waits on which lock, whom the word names - and
//! nothing of the table's plumbing, so the invariants it checks come from
//! outside the table.

use super::futex::{Key, Sleeper};
use alloc::sync::Arc;
use super::pi::{self, Given, Locked, OWNER_DIED, TID, Table, WAITERS};
use std::sync::{Mutex, MutexGuard, OnceLock};

const THREADS: usize = 8; // thread numbers are 1..=THREADS; 0 is nobody
const LOCKS: usize = 6;

fn key(i: usize) -> Key {
    Key::shared(0x10000 + 0x1000 * i as u64)
}

/// The table is a global of the machine: the scenarios take turns on it and
/// leave it empty.
fn turns() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn base(tid: usize) -> u32 {
    match tid % 4 {
        0 => pi::rank(1, 40 + tid as u64, 0),
        1 => pi::rank(0, 0, 0),
        2 => pi::rank(0, 0, 10),
        _ => 110,
    }
}

struct Model {
    t: Table,
    sleeper: [Arc<Sleeper>; THREADS],
    alive: [bool; THREADS],
    base: [u32; THREADS],
    /// The word of every lock as the memory has it.
    word: [u32; LOCKS],
    /// The lock each thread sleeps on waiting for the lock itself.
    waits: [Option<usize>; THREADS],
    /// The lock each thread was granted and has not taken up yet.
    granted: [Option<usize>; THREADS],
}

impl Model {
    fn new() -> Self {
        let mut base = [0u32; THREADS];
        for (i, b) in base.iter_mut().enumerate() {
            *b = base_of(i + 1);
        }
        Model {
            t: Table::new(),
            sleeper: core::array::from_fn(|_| Sleeper::new()),
            alive: [true; THREADS],
            base,
            word: [0; LOCKS],
            waits: [None; THREADS],
            granted: [None; THREADS],
        }
    }

    /// `FUTEX_LOCK_PI` or `FUTEX_TRYLOCK_PI` by a thread: the error, or 0 when
    /// the word was taken, or 1 when the thread sleeps on the lock.
    fn lock(&mut self, tid: usize, l: usize, try_lock: bool) -> i64 {
        assert!(
            self.alive[tid] && self.waits[tid].is_none() && self.granted[tid].is_none(),
            "thread {tid} cannot lock"
        );
        let w = self.word[l];
        if w & TID == tid as u32 + 1 {
            return pi::EDEADLK;
        }
        let live = |b: u32| (b as usize) < THREADS && self.alive[b as usize];
        let r = self.t.lock(
            key(l),
            w,
            tid as u32 + 1,
            self.base[tid],
            0x1000 * (tid as u64 + 1),
            &self.sleeper[tid],
            try_lock,
            live,
        );
        match r {
            Locked::Err(e) => e,
            Locked::Wait => {
                self.waits[tid] = Some(l);
                // The waiter marks the word, as futex(2) has it.
                self.word[l] = w | WAITERS;
                1
            }
            Locked::Take => {
                assert_eq!(self.word[l] & TID, 0, "take of a word that names somebody");
                self.word[l] = (self.word[l] & OWNER_DIED) | tid as u32 + 1;
                0
            }
        }
    }

    /// `FUTEX_UNLOCK_PI` by a thread: 0, or the negative error.
    fn unlock(&mut self, tid: usize, l: usize) -> i64 {
        assert!(self.alive[tid]);
        let w = self.word[l];
        if w & TID != tid as u32 + 1 {
            return -1; // EPERM
        }
        match self.t.unlock(key(l), tid as u32 + 1, self.base[tid]) {
            Given::Held => -1,
            Given::Empty => {
                if self.t.held(key(l)).is_none() {
                    // Nothing was waiting: the give-back is the word alone.
                    self.word[l] = 0;
                } else {
                    self.word[l] = 0;
                }
                0
            }
            Given::Next { sleeper } => {
                // The word keeps the giver's number and the waiters bit
                // until the granted thread writes its own.
                self.word[l] = tid as u32 + 1 | WAITERS;
                let s = self.sleeper.iter().position(|s| Arc::ptr_eq(s, &sleeper)).expect("the hand-over names a waiter");
                self.waits[s] = None;
                self.granted[s] = Some(l);
                0
            }
        }
    }

    /// The granted thread wakes from its wait and takes the grant up.
    fn wake(&mut self, tid: usize) -> bool {
        if self.granted[tid].is_none() {
            return false;
        }
        let l = self.granted[tid].unwrap();
        let Some((_, word)) = self.t.take_up(tid as u32 + 1) else {
            return false;
        };
        self.granted[tid] = None;
        self.word[l] = word;
        true
    }

    /// A waiting thread gives up its wait: its time is up, or the wake was
    /// not a grant.
    fn cancel(&mut self, tid: usize) {
        assert!(self.waits[tid].is_some());
        self.t.cancel(tid as u32 + 1);
        self.waits[tid] = None;
    }

    /// A thread ends: what it was granted is taken up first, then the table
    /// hears it is gone and says which threads it handed locks to.
    fn end(&mut self, tid: usize) {
        if self.granted[tid].is_some() {
            assert!(self.wake(tid));
        }
        let woken = self.t.thread_gone(tid as u32 + 1);
        for (k, w) in woken {
            let w = self
                .sleeper
                .iter()
                .position(|s| Arc::ptr_eq(s, &w))
                .expect("the hand-over names a waiter");
            let l = self.waits[w]
                .take()
                .expect("a thread granted a lock must have waited on it");
            assert_eq!(k, key(l), "the hand-over names the lock it gave");
            self.granted[w] = Some(l);
        }
        self.alive[tid] = false;
    }

    fn note(&mut self, tid: usize, b: u32) {
        self.base[tid] = b;
        self.t.note(tid as u32 + 1, b);
    }

    /// What the model says a thread's floor is: one above the best carried
    /// rank among the waiters of the locks the table holds for it; zero when
    /// none.
    fn floor(&self, tid: usize) -> u32 {
        let mut best = 0;
        for l in 0..LOCKS {
            if self.t.held(key(l)) != Some(tid as u32 + 1) {
                continue;
            }
            if let Some(&(_, rank)) = self.t.waiters(key(l)).first() {
                best = best.max(rank);
            }
        }
        pi::bump(best)
    }

    /// What a thread carries: its own standing or its floor, the better.
    fn carried(&self, tid: usize) -> u32 {
        self.base[tid].max(self.t.floor(tid as u32 + 1))
    }

    /// The invariants after a step.
    fn check(&self, step: &str) {
        let mut lent = 0;
        for tid in 0..THREADS {
            let fl = self.t.floor(tid as u32 + 1);
            assert_eq!(fl, self.floor(tid), "floor of thread {tid} after {step}");
            if fl > 0 {
                lent += 1;
            }
        }
        assert_eq!(self.t.lent_count(), lent, "lent count after {step}");
        // Every waiter is ranked by what it carries and the list is in order.
        for l in 0..LOCKS {
            let ws = self.t.waiters(key(l));
            let mut prev = u32::MAX;
            for &(tid, rank) in ws.iter() {
                let tid = tid as usize - 1;
                assert_eq!(
                    rank,
                    self.carried(tid),
                    "rank of waiter {tid} on lock {l} after {step}"
                );
                assert!(
                    rank <= prev,
                    "waiter order of lock {l} after {step}: {ws:?}"
                );
                prev = rank;
                assert_eq!(
                    self.waits[tid],
                    Some(l),
                    "waiter {tid} of lock {l} after {step}"
                );
            }
            // Every lock the table keeps has a waiter or a grant standing.
            if let Some(owner) = self.t.held(key(l)) {
                let owner = owner as usize - 1;
                let g = self.granted[owner] == Some(l);
                assert!(
                    !ws.is_empty() || g,
                    "lock {l} held by {owner} with nobody waiting and no grant after {step}"
                );
                assert!(owner < THREADS);
                assert!(
                    self.alive[owner],
                    "lock {l} held for a dead thread {owner} after {step}"
                );
            }
            // Whoever waits on the lock has it listed there: exactly one place.
            for tid in 0..THREADS {
                if self.granted[tid] == Some(l) {
                    assert!(
                        self.t.held(key(l)) == Some(tid as u32 + 1),
                        "grant of lock {l} to {tid} not held by the table after {step}"
                    );
                }
            }
            let _ = lent;
        }
        // Nothing is left in a table nobody waits on or holds a grant in.
        if (0..THREADS).all(|t| self.waits[t].is_none() && self.granted[t].is_none()) {
            assert_eq!(
                self.t.lock_count(),
                0,
                "locks left in the table after {step}"
            );
            assert!(self.t.empty(), "entries left in the table after {step}");
        }
    }
}

fn base_of(tid: usize) -> u32 {
    match tid % 4 {
        0 => pi::rank(1, 40 + tid as u64, 0),
        1 => pi::rank(0, 0, 0),
        2 => pi::rank(0, 0, 10),
        _ => 110,
    }
}

#[test]
fn the_rank_orders_the_classes() {
    assert_eq!(pi::rank(1, 10, 0), 1010);
    assert_eq!(pi::rank(2, 99, -20), 1099);
    assert_eq!(pi::rank(0, 0, 0), 100);
    assert_eq!(pi::rank(0, 0, 19), 81);
    assert_eq!(pi::rank(0, 0, -20), 120);
    assert_eq!(pi::rank(5, 0, 0), 20);
    assert_eq!(pi::bump(0), 0);
    assert_eq!(pi::bump(1051), 1052);
}

#[test]
fn one_waiter_lends_its_standing_and_giving_up_takes_it_back() {
    let _turn = turns();
    let mut m = Model::new();
    assert_eq!(m.lock(1, 0, false), 0); // thread 1 takes the lock alone
    assert_eq!(m.t.floor(2), 0);
    assert_eq!(m.lock(2, 0, false), 1); // thread 2 at rt 42 waits
    assert_eq!(m.word[0], 2 | WAITERS);
    assert_eq!(m.t.floor(2), pi::bump(m.base[2]));
    m.check("after contend");
    assert_eq!(m.unlock(1, 0), 0);
    // The word keeps naming the giver with the waiters bit until the new
    // holder writes its own.
    assert_eq!(m.word[0], 2 | WAITERS);
    assert_eq!(m.t.floor(2), 0);
    assert!(m.wake(2));
    assert_eq!(m.word[0], 3);
    m.check("after give");
    assert_eq!(m.unlock(2, 0), 0);
    assert_eq!(m.word[0], 0);
    m.check("after second give");
    assert!(m.t.empty(), "nothing left once nobody waits");
}

#[test]
fn chain_propagates_and_unwinds() {
    let _turn = turns();
    let mut m = Model::new();
    let h = 0; // a real-time waiter
    let mm = 1; // the middle, nice 0
    let l = 3; // the low holder
    let a = 2;
    let b = 4;
    m.note(mm, 100);
    m.note(l, 90);
    assert_eq!(m.lock(l, b, false), 0); // L holds B
    assert_eq!(m.lock(mm, a, false), 0); // M holds A
    assert_eq!(m.lock(mm, b, false), 1); // M waits on B held by L
    assert_eq!(m.lock(h, a, false), 1); // H waits on A held by M
    let hm = m.base[h];
    assert_eq!(m.t.floor(mm as u32 + 1), pi::bump(hm));
    assert_eq!(m.t.floor(l as u32 + 1), pi::bump(pi::bump(hm)));
    m.check("chain up");
    // H gives up: M loses what H lent it, and L drops to M's own standing.
    m.cancel(h);
    assert_eq!(m.t.floor(mm as u32 + 1), 0);
    assert_eq!(m.t.floor(l as u32 + 1), pi::bump(m.base[mm]));
    m.check("chain down");
}

#[test]
fn a_lent_waiter_moves_forward_in_the_order() {
    let _turn = turns();
    let mut m = Model::new();
    // H waits for A held by M; M waits for B held by L; N (rt 10) also waits
    // for B.
    let h = 0;
    let mm = 1;
    let n = 2;
    let l = 3;
    let a = 2;
    let b = 4;
    m.note(mm, 90);
    m.note(n, pi::rank(1, 10, 0));
    m.note(h, pi::rank(1, 50, 0));
    assert_eq!(m.lock(l, b, false), 0);
    assert_eq!(m.lock(mm, a, false), 0);
    assert_eq!(m.lock(n, b, false), 1); // N waits on B
    assert_eq!(m.lock(mm, b, false), 1); // M waits on B behind N
    assert_eq!(
        m.t.waiters(key(b)).iter().map(|w| w.0).collect::<Vec<_>>(),
        vec![n as u32 + 1, mm as u32 + 1]
    );
    assert_eq!(m.lock(h, a, false), 1); // H waits on A, lending M
    assert_eq!(m.t.floor(mm as u32 + 1), pi::bump(m.base[h]));
    assert_eq!(
        m.t.waiters(key(b)).iter().map(|w| w.0).collect::<Vec<_>>(),
        vec![mm as u32 + 1, n as u32 + 1]
    );
    m.check("moved forward");
    // L gives B: M is the best waiter, so M gets it, not N.
    assert_eq!(m.unlock(l, b), 0);
    assert!(m.granted[mm].is_some());
    assert!(m.granted[n].is_none());
    assert!(m.wake(mm));
    m.check("after give to M");
    // H times out: nothing is lent from it any more, and M carries its own
    // standing again.
    m.cancel(h);
    assert_eq!(m.t.floor(mm as u32 + 1), pi::bump(m.base[n]));
    assert_eq!(m.t.floor(l as u32 + 1), 0);
    m.check("after H times out");
}

#[test]
fn trylock_answers_busy_deadlock_and_unknown_owner() {
    let _turn = turns();
    let mut m = Model::new();
    assert_eq!(m.lock(1, 0, false), 0);
    assert_eq!(m.lock(2, 0, true), pi::EBUSY);
    assert!(m.waits[2].is_none());
    assert_eq!(m.lock(1, 0, true), pi::EDEADLK);
    // A word naming a thread that does not exist.
    m.word[1] = 0x3fffffff;
    assert_eq!(m.lock(2, 1, false), pi::ESRCH);
    assert_eq!(m.lock(2, 1, true), pi::ESRCH);
    // A word with nobody in it and the mark of a dead owner is free to take;
    // the mark is kept for the taker to report EOWNERDEAD.
    m.word[2] = OWNER_DIED;
    let live = |b: u32| (b as usize) < THREADS && m.alive[b as usize];
    assert_eq!(
        m.t.lock(key(2), m.word[2], 3, m.base[3], 0, &m.sleeper[3], false, live),
        Locked::Take
    );
    m.word[3] = OWNER_DIED | WAITERS;
    assert_eq!(
        m.t.lock(key(3), m.word[3], 3, m.base[3], 0, &m.sleeper[3], false, live),
        Locked::Take
    );
    // A word naming a thread that was alive and is now gone is ESRCH: not a
    // lock to take, left for a program to make its own in the word.
    m.alive[5] = false;
    m.word[4] = OWNER_DIED | 5;
    assert_eq!(m.lock(3, 4, false), pi::ESRCH);
    m.word[4] = 5;
    assert_eq!(m.lock(3, 4, false), pi::ESRCH);
    m.alive[5] = true;
}

#[test]
fn a_dead_owner_hands_over_marked() {
    let _turn = turns();
    let mut m = Model::new();
    assert_eq!(m.lock(1, 0, false), 0);
    assert_eq!(m.lock(2, 0, false), 1);
    m.end(1);
    assert!(m.granted[2].is_some());
    assert!(m.wake(2));
    assert_eq!(m.word[0], 3 | OWNER_DIED);
    m.check("after hand over");
    assert_eq!(m.unlock(2, 0), 0);
    assert_eq!(m.word[0], 0);
    assert!(m.t.empty());
}

#[test]
fn a_granted_thread_that_ends_hands_its_grant_on() {
    let _turn = turns();
    let mut m = Model::new();
    m.note(2, 1200); // the best waiter
    m.note(3, 1100);
    assert_eq!(m.lock(1, 0, false), 0);
    assert_eq!(m.lock(2, 0, false), 1);
    assert_eq!(m.lock(3, 0, false), 1);
    assert_eq!(m.unlock(1, 0), 0);
    // Thread 2 was granted the lock but ends before taking it up: the lock
    // goes on to the next waiter, marked with the death.
    assert!(m.granted[2].is_some());
    m.end(2);
    assert!(m.granted[3].is_some());
    assert!(m.wake(3));
    assert_eq!(m.word[0], 4 | OWNER_DIED);
    m.check("after grant chain");
    assert_eq!(m.unlock(3, 0), 0);
    assert!(m.t.empty());
}

#[test]
fn nothing_is_left_behind_when_nobody_waits() {
    let _turn = turns();
    let mut m = Model::new();
    // Take and give wholly in the word, never touching the table.
    for l in 0..LOCKS {
        assert_eq!(m.lock(1, l, false), 0);
        assert_eq!(m.unlock(1, l), 0);
    }
    assert!(m.t.empty());
    // A waiter that times out leaves nothing.
    for l in 0..LOCKS {
        assert_eq!(m.lock(2, l, false), 0);
        assert_eq!(m.lock(1, l, false), 1);
        m.cancel(1);
        assert_eq!(m.unlock(2, l), 0);
    }
    assert!(m.t.empty());
    m.check("empty");
}

/// xorshift64*, fixed seed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[test]
fn random_steps_keep_the_invariants() {
    let _turn = turns();
    // Eight threads, six locks, eight seeds of 12 500 steps each: 100 000
    // steps in all, the same fixed seed every time.
    for seed in 0..8u64 {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15 ^ seed.wrapping_mul(0x9e37_79b9));
        let mut m = Model::new();
        for step in 0..12_500 {
            let tid = rng.below(THREADS);
            let l = rng.below(LOCKS);
            match rng.below(8) {
                0 | 1 => {
                    // lock, or trylock: only by a thread that holds nothing.
                    let locked = m.word.iter().any(|w| w & TID == tid as u32 + 1)
                        || m.granted[tid].is_some();
                    if m.alive[tid] && m.waits[tid].is_none() && !locked {
                        let _ = m.lock(tid, l, rng.below(4) == 0);
                    }
                }
                2 => {
                    // unlock: only by the thread the word names.
                    if m.alive[tid]
                        && m.waits[tid].is_none()
                        && m.granted[tid].is_none()
                        && m.word[l] & TID == tid as u32 + 1
                    {
                        let held = m.t.held(key(l));
                        let r = m.unlock(tid, l);
                        // A word that names a thread the kernel has already given
                        // the lock away from: EPERM, and nothing changes.
                        assert_eq!(
                            r,
                            if held.is_none_or(|o| o == tid as u32 + 1) {
                                0
                            } else {
                                -1
                            },
                            "unlock of lock {l} by {tid}"
                        );
                    }
                }
                3 => {
                    if m.alive[tid] && m.waits[tid].is_some() {
                        m.cancel(tid);
                    }
                }
                4 => {
                    if m.alive[tid] && m.granted[tid].is_some() {
                        m.wake(tid);
                    }
                }
                5 => {
                    if m.alive[tid] && m.base[tid] != base_of(tid) {
                        m.note(tid, base_of(tid));
                    } else if m.alive[tid] {
                        let b = pi::rank(
                            rng.below(3) as u64,
                            rng.below(50) as u64,
                            rng.below(41) as i32 - 20,
                        );
                        m.note(tid, b);
                    }
                }
                6 => {
                    if m.alive[tid]
                        && m.waits[tid].is_none()
                        && m.granted[tid].is_none()
                        && m.word.iter().all(|w| w & TID != tid as u32 + 1)
                    {
                        m.end(tid);
                    }
                }
                _ => {
                    // A dead slot comes back as a new thread with a fresh word:
                    // whatever locks its old number still names in a word are the
                    // program's business, and not this model's.
                    if !m.alive[tid] {
                        m.alive[tid] = true;
                        m.base[tid] = base_of(tid);
                    }
                }
            }
            m.check(&format!("step {step}"));
        }
        // Wind down: every waiting thread is given up, every grant taken up,
        // every holder gives back. Nothing may be left in the table.
        for tid in 0..THREADS {
            if m.granted[tid].is_some() {
                m.wake(tid);
            }
            if m.waits[tid].is_some() {
                m.cancel(tid);
            }
        }
        for tid in 0..THREADS {
            for l in 0..LOCKS {
                if m.word[l] & TID == tid as u32 + 1 {
                    let _ = m.unlock(tid, l);
                }
            }
        }
        assert!(
            m.t.empty(),
            "the table is not empty after everybody is done"
        );
        m.check("wind down");
    }
}
