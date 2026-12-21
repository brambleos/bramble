use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use super::{DIRTY, PAGE, PENDING_MOST, SWAPPED, frame_of, free_frame, live_page, raw_frame};
use crate::sync::{SpinGuard, SpinLock};

const QUICK_MOST: usize = 64 << 10;
const QUICK_FRAMES: usize = QUICK_MOST / PAGE as usize + 1;

static TOUCHED: SpinLock<Vec<usize>> = SpinLock::new(Vec::new());
static ANY_TOUCHED: AtomicBool = AtomicBool::new(false);

pub fn touched_any() -> bool {
    ANY_TOUCHED.load(Ordering::Acquire)
}

pub fn take_touched() -> Vec<usize> {
    if !ANY_TOUCHED.swap(false, Ordering::AcqRel) {
        return Vec::new();
    }
    core::mem::take(&mut *TOUCHED.lock())
}

pub struct Pages {
    state: SpinLock<State>,
}

pub(super) struct State {
    pub(super) slots: Vec<u64>,
    pub(super) size: u64,
    pub(super) sums: Vec<u64>,
    pub(super) dirtied: u64,
    pub(super) scan: u64,
    pub(super) resident: u64,
    pub(super) pending: u64,
    pub(super) stamp: u64,
    pub(super) retired: bool,
    pub(super) mirror: bool,
    pub(super) writeback: bool,
    pub(super) room: u64,
    pub(super) touched: u64,
    pub(super) id: usize,
    pub(super) window: u64,
    pub(super) grown: bool,
    /// Some of what it grew by was skipped, not written.
    pub(super) gap: bool,
}

impl Pages {
    pub(super) fn new(size: u64, slots: Vec<u64>) -> Arc<Pages> {
        let state = State { slots, size, sums: Vec::new(), dirtied: 0, scan: 0, resident: 0, pending: 0, stamp: 0, retired: false, mirror: false, writeback: false, room: 0, touched: 0, id: 0, window: 0, grown: false, gap: false };
        Arc::new(Pages { state: SpinLock::new(state) })
    }

    pub(super) fn lock(&self) -> SpinGuard<'_, State> {
        self.state.lock()
    }

    pub(super) fn try_lock(&self) -> Option<SpinGuard<'_, State>> {
        self.state.try_lock()
    }

    pub fn quick_read(&self, offset: u64, len: usize, copy: &mut dyn FnMut(&[u8]) -> bool) -> Option<usize> {
        if len > QUICK_MOST {
            return None;
        }
        let st = self.state.try_lock()?;
        if st.retired || !st.mirror {
            return None;
        }
        if len == 0 || offset >= st.size {
            return Some(0);
        }
        let n = len.min((st.size - offset) as usize);
        let (first, last) = (offset / PAGE, (offset + n as u64 - 1) / PAGE);
        if (first..=last).any(|j| !st.present(j)) {
            return None;
        }
        let mut done = 0;
        while done < n {
            let at = offset + done as u64;
            let (i, off) = ((at / PAGE) as usize, (at % PAGE) as usize);
            let k = (PAGE as usize - off).min(n - done);
            let p = live_page(frame_of(st.slots[i]))?;
            if !copy(&p[off..off + k]) {
                return None;
            }
            done += k;
        }
        Some(n)
    }

    pub fn quick_write(&self, offset: u64, data: &[u8]) -> Option<usize> {
        self.quick_write_why(offset, data).ok()
    }

    pub fn quick_write_why(&self, offset: u64, data: &[u8]) -> Result<usize, usize> {
        if data.is_empty() || data.len() > QUICK_MOST {
            return Err(0);
        }
        let guard = self.state.try_lock().ok_or(9usize)?;
        self.put(guard, offset, data, None)
    }

    pub fn reserve(&self, offset: u64, len: u64) -> Result<u64, usize> {
        let end = offset.checked_add(len).filter(|_| len > 0).ok_or(0usize)?;
        let mut st = self.state.try_lock().ok_or(9usize)?;
        let newly = st.check(offset, end, None)?;
        st.room -= newly;
        Ok(newly)
    }

    pub fn write_reserved(&self, offset: u64, data: &[u8], left: &mut u64, next: bool) -> Result<usize, usize> {
        if data.is_empty() || data.len() > QUICK_MOST {
            return Err(0);
        }
        let guard = self.state.lock();
        self.put(guard, offset, data, Some((left, next)))
    }

    pub fn unreserve(&self, left: u64) {
        if left > 0 {
            let mut st = self.state.lock();
            st.room = st.room.saturating_add(left);
        }
    }

    pub fn top_up(&self, room: u64) {
        let mut st = self.state.lock();
        if st.writeback && !st.retired {
            st.room = st.room.max(room);
        }
    }

    fn put(&self, mut guard: SpinGuard<'_, State>, offset: u64, data: &[u8], left: Option<(&mut u64, bool)>) -> Result<usize, usize> {
        let end = offset.checked_add(data.len() as u64).ok_or(0usize)?;
        let st = &mut *guard;
        let grows = end > st.size;
        let newly = st.check(offset, end, left.as_ref().map(|l| l.1))?;
        let (first, last) = (offset / PAGE, (end - 1) / PAGE);
        let tail = grows && offset > st.size && !st.size.is_multiple_of(PAGE);
        let mut made = [(0usize, 0u64); QUICK_FRAMES];
        let mut count = 0;
        for j in first..=last {
            if st.slot(j) != 0 {
                continue;
            }
            let frame = (count < made.len() && crate::swap::free_memory() > crate::swap::marks().1 && st.grow(j as usize + 1)).then(raw_frame).flatten();
            let Some(f) = frame else {
                for &(i, f) in &made[..count] {
                    st.slots[i] = 0;
                    free_frame(f);
                }
                return Err(8);
            };
            if offset > j * PAGE || end < (j + 1) * PAGE {
                super::page_bytes(f).fill(0);
            }
            st.slots[j as usize] = f;
            made[count] = (j as usize, f);
            count += 1;
        }
        st.resident += count as u64;
        match left {
            Some((r, _)) => {
                let take = newly.min(*r);
                *r -= take;
                st.room = st.room.saturating_sub(newly - take);
            }
            None => st.room -= newly,
        }
        if tail {
            let at = st.size / PAGE * PAGE;
            let to = offset.min(at + PAGE);
            let tail_off = (st.size - at) as usize;
            let tail_to = (to - at) as usize;
            match live_page(frame_of(st.slots[(at / PAGE) as usize])) {
                Some(p) => p[tail_off..tail_to].fill(0),
                None => return Err(8),
            }
        }
        for j in first..=last {
            let s = &mut st.slots[j as usize];
            *s |= DIRTY;
            let at = j * PAGE;
            let (from, to) = (at.max(offset), (at + PAGE).min(end));
            match live_page(frame_of(*s)) {
                Some(p) => p[(from - at) as usize..(to - at) as usize].copy_from_slice(&data[(from - offset) as usize..(to - offset) as usize]),
                None => return Err(8),
            }
        }
        st.pending += newly;
        st.stamp += 1;
        st.forget_sums(if grows { offset.min(st.size) } else { offset }, end);
        if grows {
            st.gap |= offset > st.size;
            st.size = end;
            st.grown = true;
        }
        if st.dirtied == 0 {
            st.dirtied = crate::timer::now().max(1);
        }
        let first_touch = st.touched == 0;
        st.touched = crate::clock::now().max(1);
        let id = st.id;
        drop(guard);
        if first_touch && id != 0 {
            TOUCHED.lock().push(id);
            ANY_TOUCHED.store(true, Ordering::Release);
            crate::vfs::names::forget_attrs(id);
        }
        Ok(data.len())
    }

    /// When it was written, and, if it grew, how long it is now and whether every byte of the
    /// new part was written.
    pub fn take_touch(&self) -> (u64, Option<(u64, bool)>) {
        let mut st = self.state.lock();
        let whole = !core::mem::take(&mut st.gap);
        let grown = core::mem::take(&mut st.grown).then_some((st.size, whole));
        (core::mem::take(&mut st.touched), grown)
    }
}

impl State {
    fn check(&self, offset: u64, end: u64, reserved: Option<bool>) -> Result<u64, usize> {
        let grows = end > self.size;
        if self.retired || !self.mirror {
            return Err(1);
        }
        if !self.writeback {
            return Err(2);
        }
        if reserved.is_none() && self.pending >= PENDING_MOST {
            return Err(3);
        }
        if if reserved == Some(true) { offset > self.size } else { grows && end > self.window } {
            return Err(4);
        }
        let (first, last) = (offset / PAGE, (end - 1) / PAGE);
        let fresh = self.size.div_ceil(PAGE);
        let covered = |j: u64| offset <= j * PAGE && end >= (j + 1) * PAGE;
        if (first..=last).any(|j| !self.present(j) && (self.slot(j) != 0 || (j < fresh && !covered(j)))) {
            return Err(5);
        }
        let tail = grows && offset > self.size && !self.size.is_multiple_of(PAGE);
        if tail && !self.present(self.size / PAGE) {
            return Err(5);
        }
        let newly = (first..=last).filter(|&j| self.slot(j) & DIRTY == 0).count() as u64;
        if reserved.is_none() && newly > self.room {
            return Err(6);
        }
        if (self.dirtied == 0 || grows) && self.id == 0 {
            return Err(7);
        }
        Ok(newly)
    }

    pub(super) fn slot(&self, j: u64) -> u64 {
        self.slots.get(j as usize).copied().unwrap_or(0)
    }

    pub(super) fn present(&self, j: u64) -> bool {
        let s = self.slot(j);
        s != 0 && s & SWAPPED == 0
    }

    pub(super) fn grow(&mut self, len: usize) -> bool {
        if self.slots.len() < len {
            if self.slots.try_reserve(len - self.slots.len()).is_err() {
                return false;
            }
            self.slots.resize(len, 0);
        }
        true
    }

    pub(super) fn forget_sums(&mut self, from: u64, to: u64) {
        let end = to.div_ceil(PAGE).min(self.sums.len() as u64);
        for k in from / PAGE..end {
            self.sums[k as usize] = 0;
        }
    }
}
