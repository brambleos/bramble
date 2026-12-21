//! A program's memory areas, in address order. A browser has thousands of them and maps and
//! unmaps hundreds of times a second, each time with its other threads waiting for the address
//! space, so nothing here that happens once a call goes through the whole list: the sum of what
//! was promised is kept up to date, and a search for room starts where the last one ended.

use alloc::vec::Vec;
use core::ops::Deref;

pub trait Area: Clone {
    fn va(&self) -> u64;
    fn end(&self) -> u64;
    /// Whether its length counts towards what the program was promised.
    fn charged(&self) -> bool;
    fn joins(&self, next: &Self) -> bool;
    fn grow(&mut self, by: u64);
    /// Cuts it in two at `at`, keeping the front and giving the back.
    fn cut(&mut self, at: u64) -> Self;
}

/// Nothing of `len` bytes or more fits at any address from `lo` up to `to`.
#[derive(Clone, Copy)]
struct Full {
    len: u64,
    lo: u64,
    to: u64,
}

const FULLS: usize = 8;
const NOTHING: Full = Full { len: u64::MAX, lo: u64::MAX, to: 0 };

pub struct Areas<A> {
    list: Vec<A>,
    charged: u64,
    full: [Full; FULLS],
    turn: usize,
}

/// There was no memory for another entry.
#[derive(Debug)]
pub struct NoRoom;

impl<A> Deref for Areas<A> {
    type Target = [A];
    fn deref(&self) -> &[A] {
        &self.list
    }
}

fn charge<A: Area>(a: &A) -> u64 {
    if a.charged() { a.end() - a.va() } else { 0 }
}

impl<A: Area> Areas<A> {
    /// From a list that is in order already.
    pub fn new(list: Vec<A>) -> Self {
        let charged = list.iter().map(charge).sum();
        Self { list, charged, full: [NOTHING; FULLS], turn: 0 }
    }

    pub fn try_clone(&self) -> Result<Self, NoRoom> {
        let mut list = Vec::new();
        list.try_reserve(self.list.len()).map_err(|_| NoRoom)?;
        list.extend(self.list.iter().cloned());
        Ok(Self { list, ..*self })
    }

    pub fn charged(&self) -> u64 {
        self.charged
    }

    pub fn try_reserve(&mut self, more: usize) -> Result<(), NoRoom> {
        self.list.try_reserve(more).map_err(|_| NoRoom)
    }

    /// The first area that ends after `at`.
    pub fn after(&self, at: u64) -> usize {
        self.list.partition_point(|a| a.end() <= at)
    }

    pub fn find(&self, va: u64) -> Option<usize> {
        let i = self.list.partition_point(|a| a.va() <= va);
        (i > 0 && va < self.list[i - 1].end()).then(|| i - 1)
    }

    /// Joins area `i` with the one after it if they are one.
    fn join(&mut self, i: usize) -> bool {
        let joins = i + 1 < self.list.len() && self.list[i].joins(&self.list[i + 1]);
        if joins {
            let next = self.list.remove(i + 1);
            self.list[i].grow(next.end() - next.va());
        }
        joins
    }

    /// Adds an area to a range that is free.
    pub fn insert(&mut self, area: A) -> Result<(), NoRoom> {
        let i = self.list.partition_point(|a| a.va() < area.va());
        self.charged += charge(&area);
        let len = area.end() - area.va();
        if i > 0 && self.list[i - 1].joins(&area) {
            self.list[i - 1].grow(len);
            self.join(i - 1);
            return Ok(());
        }
        if self.try_reserve(1).is_err() {
            self.charged -= charge(&area);
            return Err(NoRoom);
        }
        self.list.insert(i, area);
        self.join(i);
        Ok(())
    }

    pub fn split(&mut self, at: u64) -> Result<(), NoRoom> {
        let Some(i) = self.find(at).filter(|&i| self.list[i].va() != at) else { return Ok(()) };
        self.try_reserve(1)?;
        let back = self.list[i].cut(at);
        self.list.insert(i + 1, back);
        Ok(())
    }

    /// Takes every area out of a range.
    pub fn carve(&mut self, base: u64, end: u64) {
        let _ = self.split(base);
        let _ = self.split(end);
        let i = self.after(base);
        let k = i + self.list[i..].partition_point(|a| a.va() < end);
        if i == k {
            return;
        }
        self.charged -= self.list[i..k].iter().map(charge).sum::<u64>();
        self.list.drain(i..k);
        let gap = if i > 0 { self.list[i - 1].end() } else { 0 };
        for f in &mut self.full {
            f.to = f.to.min(gap);
        }
    }

    /// Changes every area that lies wholly in a range, which the caller has split at both ends.
    pub fn change(&mut self, at: u64, end: u64, mut f: impl FnMut(&mut A)) {
        let mut i = self.after(at);
        while i < self.list.len() && self.list[i].va() < end {
            let a = &mut self.list[i];
            if a.va() >= at && a.end() <= end {
                self.charged -= charge(a);
                f(a);
                self.charged += charge(a);
            }
            if i == 0 || !self.join(i - 1) {
                i += 1;
            }
        }
        if i > 0 {
            self.join(i - 1);
        }
    }

    /// The lowest address from `lo` with `len` free bytes below `hi`.
    pub fn fit(&mut self, lo: u64, hi: u64, len: u64) -> Option<u64> {
        let mut base = self.full.iter().filter(|f| f.len <= len && f.lo <= lo).map(|f| f.to).fold(lo, u64::max);
        let i = self.after(base);
        let mut seen = 0;
        for a in &self.list[i..] {
            if base >= hi || base.checked_add(len)? <= a.va() {
                break;
            }
            base = base.max(a.end());
            seen += 1;
        }
        if seen > 1 {
            let new = Full { len, lo, to: base };
            match self.full.iter_mut().find(|f| f.len == len && f.lo == lo) {
                Some(f) => *f = new,
                None => {
                    self.full[self.turn] = new;
                    self.turn = (self.turn + 1) % FULLS;
                }
            }
        }
        base.checked_add(len).filter(|&end| end <= hi).map(|_| base)
    }
}

#[cfg(test)]
#[path = "../../tools/areas-host/src/tests.rs"]
mod tests;
