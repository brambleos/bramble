use alloc::collections::{BinaryHeap, VecDeque};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cmp::Reverse;
use core::sync::atomic::AtomicU64;
use core::sync::atomic::Ordering::Relaxed;

use super::{bit, files, Group, Member, Park, NEVER, PICKS, SIGKILL};
use crate::{futex, pi, println, smp, timer};

const UNPLACED_US: u64 = 1_000;
const CHECK: bool = false;
const SHOWN: u64 = 20;

static TOUCHED: AtomicU64 = AtomicU64::new(0);
static MISSED: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];

pub fn missed() -> [u64; 12] {
    MISSED.each_ref().map(|c| c.load(Relaxed))
}

pub(super) fn touch(m: &mut Member) {
    m.touched = true;
    TOUCHED.fetch_add(1, Relaxed);
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Seen {
    ring: u64,
    events: u64,
    net: u64,
    notify: u64,
    fin: u64,
    done: u64,
    woke: u64,
}

impl Seen {
    fn now() -> Self {
        Seen {
            ring: files::stir_counts().0,
            events: files::events(),
            net: crate::net::events(),
            notify: crate::notify::events(),
            fin: smp::finished(),
            done: crate::block::completions(),
            woke: futex::woke(),
        }
    }
}

#[derive(Default)]
pub(super) struct Queue {
    run: VecDeque<usize>,
    dirty: Vec<usize>,
    built: bool,
    lost: bool,
    n: usize,
    last: Option<usize>,
    touched: u64,
    seen: Seen,
    keys: Vec<(usize, usize, u32)>,
    sleepers: Vec<(usize, usize, u32)>,
    keyless: Vec<(usize, u32)>,
    net: Vec<(usize, u32)>,
    notify: Vec<(usize, u32)>,
    loose: Vec<(usize, u32)>,
    fin: Vec<(usize, u32)>,
    done: Vec<(usize, u32)>,
    shells: Vec<usize>,
    timers: BinaryHeap<Reverse<(u64, usize, u32)>>,
    freed: bool,
    pub(super) posted: usize,
}

impl Queue {
    pub(super) fn reset(&mut self) {
        self.built = false;
    }

    pub(super) fn off_core(&mut self, i: usize) {
        self.posted = self.posted.saturating_sub(1);
        self.freed = true;
        self.mark(i);
    }

    pub(super) fn quiet(&self, n: usize) -> Option<u64> {
        let calm = self.exact() && self.n == n && self.run.is_empty() && self.dirty.is_empty() && self.last.is_none() && !self.freed;
        (calm && TOUCHED.load(Relaxed) == self.touched && Seen::now() == self.seen).then(|| self.due())
    }

    pub(super) fn mark(&mut self, i: usize) {
        if self.dirty.try_reserve(1).is_ok() {
            self.dirty.push(i);
        } else {
            self.built = false;
        }
    }

    pub(super) fn fits(&self, n: usize) -> bool {
        self.n == n
    }

    pub(super) fn due(&self) -> u64 {
        let due = self.timers.peek().map_or(NEVER, |r| r.0.0);
        if self.run.is_empty() { due } else { due.min(timer::deadline_us(UNPLACED_US)) }
    }

    pub(super) fn exact(&self) -> bool {
        self.built && !self.lost && self.shells.is_empty()
    }
}

fn put<T>(v: &mut Vec<T>, x: T, ok: &mut bool) {
    if v.try_reserve(1).is_ok() {
        v.push(x);
    } else {
        *ok = false;
    }
}

fn fire(list: &mut Vec<(usize, u32)>, members: &[Member], dirty: &mut Vec<usize>, ok: &mut bool) {
    for (i, g) in list.drain(..) {
        if live(members, i, g) {
            put(dirty, i, ok);
        }
    }
}

fn fire_keyed(list: &mut Vec<(usize, usize, u32)>, key: Option<usize>, members: &[Member], dirty: &mut Vec<usize>, ok: &mut bool) {
    list.retain(|&(k, i, g)| {
        if key.is_some_and(|key| key != k) {
            return true;
        }
        if live(members, i, g) {
            put(dirty, i, ok);
        }
        false
    });
}

fn live(members: &[Member], i: usize, g: u32) -> bool {
    members.get(i).is_some_and(|m| m.stamp == g)
}

impl Group {
    pub(super) fn pick(&mut self, nested: bool) -> Option<usize> {
        let began = timer::now();
        PICKS[0].fetch_add(1, Relaxed);
        let mut picked = self.pick_queued(nested);
        if CHECK && picked.is_none() && self.q.built && !self.q.lost {
            picked = self.check(nested);
        }
        PICKS[8].fetch_add(timer::now() - began, Relaxed);
        picked
    }

    fn eligible(m: &Member) -> bool {
        m.alive() && m.on_core.is_none() && !(m.stopped && m.pending & bit(SIGKILL) == 0)
    }

    fn pick_queued(&mut self, nested: bool) -> Option<usize> {
        let now = timer::now();
        if self.q.built && !self.q.lost && self.q.n == self.members.len() {
            self.wakes(now);
        }
        if !self.q.built || self.q.lost || self.q.n != self.members.len() {
            self.rebuild();
        }
        if self.q.lost {
            return self.scan(nested);
        }
        let ev = files::events();
        self.settle(now, ev, nested);
        // One load of a counter for the whole machine: a machine where nobody
        // is lent a standing runs the loop below exactly as it was. A machine
        // with lending in it runs the same loop, except that a thread lent a
        // standing goes ahead of the queue: the best-ranked of the lent ones
        // that are ready and can run is picked; if there is none, the queue
        // picks exactly as it would without the protocol.
        let boosted = pi::lending();
        let mut best: Option<(u32, usize)> = None;
        let mut fallback: Option<usize> = None;
        let mut held: Option<(u32, u64)> = None;
        let mut k = 0;
        while k < self.q.run.len() {
            let i = self.q.run[k];
            let Some(m) = self.members.get_mut(i) else {
                self.q.run.remove(k);
                continue;
            };
            if !Self::eligible(m) {
                m.queued = false;
                m.stamp = m.stamp.wrapping_add(1);
                self.q.run.remove(k);
                continue;
            }
            if !self.ready(i, now, ev, nested) {
                self.members[i].queued = false;
                self.q.run.remove(k);
                self.enlist(i);
                continue;
            }
            if boosted {
                let lent = pi::floor(self.members[i].pid);
                if lent > 0 {
                    let rank = Self::rank(&self.members[i]);
                    if Self::placeable(&self.members[i]) {
                        if best.is_none_or(|(top, _)| rank > top) {
                            best = Some((rank, i));
                        }
                    } else {
                        // A thread lent a standing that finds no core: the
                        // runner of a core it may run on, of a lower rank, is
                        // asked to give that core back (below), once per
                        // placement of that runner.
                        let mask = self.members[i].task.as_ref().map_or(0, |t| crate::shell::cores::effective(t.affinity(), smp::usable()));
                        if held.is_none_or(|(top, _)| rank > top) {
                            held = Some((rank, mask));
                        }
                    }
                    k += 1;
                    continue;
                }
            }
            if !Self::placeable(&self.members[i]) {
                k += 1;
                continue;
            }
            if boosted {
                // Not lent: goes only when nothing lent can. The first such in
                // queue order, exactly the pick the loop would make.
                if fallback.is_none() {
                    fallback = Some(i);
                }
                k += 1;
                continue;
            }
            self.members[i].queued = false;
            self.q.run.remove(k);
            self.q.last = Some(i);
            self.next = (i + 1) % self.members.len();
            PICKS[7].fetch_add(1, Relaxed);
            return Some(i);
        }
        if let Some((_, i)) = best.or_else(|| fallback.map(|i| (0, i))) {
            if let Some(at) = self.q.run.iter().position(|&j| j == i) {
                self.q.run.remove(at);
            }
            self.members[i].queued = false;
            self.q.last = Some(i);
            self.next = (i + 1) % self.members.len();
            PICKS[7].fetch_add(1, Relaxed);
            return Some(i);
        }
        if self.q.lost {
            return self.scan(nested);
        }
        if let Some((rank, mask)) = held {
            // The lowest-ranked runner that the lent thread's affinity allows:
            // the core comes back for it now, once per placement of that
            // runner, so a boost cannot hammer the runners on every pick.
            let mut low: Option<(u32, usize)> = None;
            for m in self.members.iter() {
                let Some(core) = m.on_core else { continue };
                if mask & 1 << core == 0 || m.kicked {
                    continue;
                }
                let r = Self::rank(m);
                if r < rank && low.is_none_or(|(top, _)| r < top) {
                    low = Some((r, core));
                }
            }
            if let Some((_, core)) = low
                && let Some(k) = self.members.iter().position(|m| m.on_core == Some(core))
            {
                self.members[k].kicked = true;
                smp::kick(core);
            }
        }
        PICKS[6].fetch_add(1, Relaxed);
        None
    }

    fn rebuild(&mut self) {
        PICKS[1].fetch_add(1, Relaxed);
        let q = &mut self.q;
        q.run.clear();
        q.dirty.clear();
        q.keys.clear();
        q.sleepers.clear();
        q.keyless.clear();
        q.net.clear();
        q.notify.clear();
        q.loose.clear();
        q.fin.clear();
        q.done.clear();
        q.shells.clear();
        q.timers.clear();
        q.freed = false;
        q.last = None;
        q.lost = false;
        q.built = true;
        q.n = self.members.len();
        q.touched = TOUCHED.load(Relaxed);
        q.seen = Seen::now();
        q.posted = self.members.iter().filter(|m| m.on_core.is_some()).count();
        let n = self.members.len();
        if q.dirty.try_reserve(n).is_err() || q.run.try_reserve(n).is_err() {
            q.lost = true;
            return;
        }
        for k in 0..n {
            let i = (self.next + k) % n;
            let m = &mut self.members[i];
            m.queued = false;
            m.touched = false;
            m.stamp = m.stamp.wrapping_add(1);
            self.q.dirty.push(i);
        }
    }

    fn wakes(&mut self, now: u64) {
        let mut ok = true;
        let members = &mut self.members;
        let q = &mut self.q;
        if let Some(i) = q.last.take() {
            put(&mut q.dirty, i, &mut ok);
        }
        let touched = TOUCHED.load(Relaxed);
        if touched != q.touched {
            q.touched = touched;
            for (i, m) in members.iter_mut().enumerate() {
                if core::mem::take(&mut m.touched) {
                    put(&mut q.dirty, i, &mut ok);
                }
            }
        }
        while let Some(&Reverse((at, i, g))) = q.timers.peek() {
            if at > now {
                break;
            }
            q.timers.pop();
            if live(members, i, g) {
                put(&mut q.dirty, i, &mut ok);
            }
        }
        let ring = files::stir_counts().0;
        if ring != q.seen.ring {
            if ring.wrapping_sub(q.seen.ring) > files::STIRS as u64 {
                q.built = false;
                return;
            }
            for n in q.seen.ring..ring {
                match files::stir_at(n) {
                    None => {
                        PICKS[3].fetch_add(1, Relaxed);
                        fire(&mut q.keyless, members, &mut q.dirty, &mut ok);
                        fire_keyed(&mut q.keys, None, members, &mut q.dirty, &mut ok);
                    }
                    Some(0) => fire(&mut q.keyless, members, &mut q.dirty, &mut ok),
                    Some(key) => fire_keyed(&mut q.keys, Some(key), members, &mut q.dirty, &mut ok),
                }
            }
            q.seen.ring = ring;
        }
        let events = files::events();
        if events != q.seen.events {
            q.seen.events = events;
            fire(&mut q.loose, members, &mut q.dirty, &mut ok);
        }
        let net = crate::net::events();
        if net != q.seen.net {
            q.seen.net = net;
            fire(&mut q.net, members, &mut q.dirty, &mut ok);
        }
        let notify = crate::notify::events();
        if notify != q.seen.notify {
            q.seen.notify = notify;
            fire(&mut q.notify, members, &mut q.dirty, &mut ok);
        }
        let fin = smp::finished();
        if fin != q.seen.fin || core::mem::take(&mut q.freed) {
            q.seen.fin = fin;
            fire(&mut q.fin, members, &mut q.dirty, &mut ok);
        }
        let done = crate::block::completions();
        if done != q.seen.done {
            q.seen.done = done;
            fire(&mut q.done, members, &mut q.dirty, &mut ok);
        }
        let woke = futex::woke();
        if woke != q.seen.woke {
            if woke.wrapping_sub(q.seen.woke) > futex::WOKE_RING as u64 {
                fire_keyed(&mut q.sleepers, None, members, &mut q.dirty, &mut ok);
            } else {
                for n in q.seen.woke..woke {
                    let key = futex::woke_at(n);
                    fire_keyed(&mut q.sleepers, key, members, &mut q.dirty, &mut ok);
                }
            }
            q.seen.woke = woke;
        }
        for i in q.shells.drain(..) {
            put(&mut q.dirty, i, &mut ok);
        }
        if !ok {
            q.lost = true;
        }
        self.compact();
    }

    fn compact(&mut self) {
        let limit = 4 * self.members.len() + 64;
        let members = &self.members;
        let q = &mut self.q;
        let keep = |&(i, g): &(usize, u32)| live(members, i, g);
        let keep_keyed = |&(_, i, g): &(usize, usize, u32)| live(members, i, g);
        for list in [&mut q.keyless, &mut q.net, &mut q.notify, &mut q.loose, &mut q.fin, &mut q.done] {
            if list.len() > limit {
                list.retain(keep);
            }
        }
        for list in [&mut q.keys, &mut q.sleepers] {
            if list.len() > limit {
                list.retain(keep_keyed);
            }
        }
        if q.timers.len() > limit {
            let mut v = core::mem::take(&mut q.timers).into_vec();
            v.retain(|r| live(members, r.0.1, r.0.2));
            q.timers = BinaryHeap::from(v);
        }
    }

    fn settle(&mut self, now: u64, ev: u64, nested: bool) {
        let mut dirty = core::mem::take(&mut self.q.dirty);
        let mut ok = true;
        for &i in dirty.iter() {
            PICKS[2].fetch_add(1, Relaxed);
            let Some(m) = self.members.get_mut(i) else { continue };
            if matches!(m.park, Park::Shell(_) | Park::Busy) && !self.q.shells.contains(&i) {
                put(&mut self.q.shells, i, &mut ok);
            }
            if m.queued {
                continue;
            }
            if !Self::eligible(m) {
                m.stamp = m.stamp.wrapping_add(1);
                continue;
            }
            if !self.ready(i, now, ev, nested) {
                self.enlist(i);
            } else if self.q.run.try_reserve(1).is_ok() {
                let m = &mut self.members[i];
                m.stamp = m.stamp.wrapping_add(1);
                m.queued = true;
                self.q.run.push_back(i);
            } else {
                ok = false;
            }
        }
        dirty.clear();
        self.q.dirty = dirty;
        if !ok {
            self.q.lost = true;
        }
    }

    fn enlist(&mut self, i: usize) {
        let mut ok = true;
        let q = &mut self.q;
        let m = &mut self.members[i];
        m.stamp = m.stamp.wrapping_add(1);
        let g = m.stamp;
        let mut at = NEVER;
        match m.park {
            Park::Run if m.wanted != 0 => {
                at = m.wanted;
                put(&mut q.fin, (i, g), &mut ok);
            }
            Park::Retry(_, until) => {
                at = until;
                match m.stirs.as_ref() {
                    Some(s) => {
                        for &k in s.keys() {
                            put(&mut q.keys, (k, i, g), &mut ok);
                        }
                        let wakes = s.wakes();
                        if wakes != files::Wakes::Keyed {
                            put(&mut q.keyless, (i, g), &mut ok);
                        }
                        if wakes >= files::Wakes::Notify {
                            put(&mut q.notify, (i, g), &mut ok);
                        }
                        if wakes == files::Wakes::Any {
                            put(&mut q.net, (i, g), &mut ok);
                        }
                    }
                    None => put(&mut q.loose, (i, g), &mut ok),
                }
            }
            Park::Sleep(until) => at = until,
            Park::Page(until, _) => {
                at = until;
                put(&mut q.done, (i, g), &mut ok);
            }
            Park::Futex(until) => {
                at = until;
                put(&mut q.sleepers, (Arc::as_ptr(m.fast.sleeper()) as usize, i, g), &mut ok);
            }
            Park::Shell(_) | Park::Busy if !q.shells.contains(&i) => put(&mut q.shells, i, &mut ok),
            _ => {}
        }
        if at != NEVER {
            if q.timers.try_reserve(1).is_ok() {
                q.timers.push(Reverse((at, i, g)));
            } else {
                ok = false;
            }
        }
        if !ok {
            q.lost = true;
        }
    }

    fn scan(&mut self, nested: bool) -> Option<usize> {
        let (now, ev) = (timer::now(), files::events());
        self.scan_at(now, ev, nested)
    }

    fn scan_at(&mut self, now: u64, ev: u64, nested: bool) -> Option<usize> {
        let n = self.members.len();
        let began = timer::now();
        // A thread lent a standing is the one to pick when one is ready and
        // can run, the best of them; with none, the scan picks the first it
        // would have picked without the protocol.
        let boosted = pi::lending();
        let mut best: Option<(u32, usize)> = None;
        let mut first: Option<usize> = None;
        for k in 0..n {
            let i = (self.next + k) % n;
            if !Self::eligible(&self.members[i]) {
                continue;
            }
            if !self.ready(i, now, ev, nested) || !Self::placeable(&self.members[i]) {
                continue;
            }
            if boosted && pi::floor(self.members[i].pid) > 0 {
                let rank = Self::rank(&self.members[i]);
                if best.is_none_or(|(top, _)| rank > top) {
                    best = Some((rank, i));
                }
                continue;
            }
            if first.is_none() {
                first = Some(i);
            }
            if !boosted {
                break;
            }
        }
        let picked = best.map(|(_, i)| i).or(first);
        PICKS[9].fetch_add(timer::now() - began, Relaxed);
        if let Some(i) = picked {
            self.next = (i + 1) % n;
        }
        picked
    }

    fn check(&mut self, nested: bool) -> Option<usize> {
        let (now, ev, seen) = (timer::now(), files::events(), Seen::now());
        if self.pick_queued(nested).is_some() {
            MISSED[11].fetch_add(1, Relaxed);
            return self.q.last;
        }
        let found = self.scan_at(now, ev, nested)?;
        let m = &self.members[found];
        let kind = match m.park {
            Park::Run if m.wanted != 0 => 1,
            Park::Run => 2,
            Park::Retry(..) if m.stirs.is_none() => 3,
            Park::Retry(..) => 4,
            Park::Sleep(_) => 5,
            Park::Page(..) => 6,
            Park::Futex(_) => 7,
            Park::Shell(_) => 8,
            _ => 9,
        };
        if Seen::now() != seen {
            MISSED[10].fetch_add(1, Relaxed);
        } else {
            let shown = MISSED[0].fetch_add(1, Relaxed);
            MISSED[kind].fetch_add(1, Relaxed);
            if shown < SHOWN {
                println!("pick check: missed pid {} kind {kind} pending {:#x} queued {} stamp {} touched {}", m.pid, m.pending, m.queued, m.stamp, m.touched);
            }
        }
        if self.members[found].queued {
            self.q.reset();
        } else {
            self.q.last = Some(found);
        }
        Some(found)
    }
}
