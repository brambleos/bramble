use alloc::collections::BTreeMap;
use alloc::rc::{Rc, Weak};
use alloc::vec::Vec;

use super::{Object, PAGE};
use crate::sync::SpinLock;
use crate::{swap, timer};

const FLOOR: u64 = 16 << 20;
const SHARE: u64 = 4;
const MOST: usize = 4096;
const TRIM_US: u64 = 100_000;

pub(super) struct Kept {
    pub(super) object: Rc<Object>,
    used: u64,
}

pub(super) struct Files {
    pub(super) map: BTreeMap<usize, Weak<Object>>,
    pub(super) kept: BTreeMap<usize, Kept>,
    tick: u64,
    next_trim: u64,
}

unsafe impl Send for Files {}

pub(super) static FILES: SpinLock<Files> = SpinLock::new(Files { map: BTreeMap::new(), kept: BTreeMap::new(), tick: 0, next_trim: 0 });

impl Files {
    pub(super) fn touch(&mut self, id: usize, keep: Option<&Rc<Object>>) {
        self.tick += 1;
        let used = self.tick;
        match self.kept.get_mut(&id) {
            Some(k) => k.used = used,
            None => {
                if let Some(o) = keep {
                    self.kept.insert(id, Kept { object: o.clone(), used });
                }
            }
        }
    }
}

fn idle(o: &Rc<Object>) -> bool {
    Rc::strong_count(o) == 1
        && o.pages.try_lock().is_some_and(|mut st| {
            if st.dirtied == 0 {
                st.room = 0;
                st.window = 0;
            }
            st.dirtied == 0
        })
}

fn resident_of(o: &Object) -> u64 {
    o.pages.try_lock().map_or(0, |st| st.resident)
}

pub(super) fn discard(o: Rc<Object>) {
    o.retire();
    let id = if Rc::strong_count(&o) == 1 { o.file.take() } else { None };
    drop(o);
    if let Some(id) = id {
        crate::vfs::release(id);
    }
}

fn allowed(held: u64) -> u64 {
    let room = swap::free_memory() + held;
    let (_, _, high) = swap::marks();
    (room / SHARE).max(FLOOR).min(room.saturating_sub(high))
}

pub fn cache_fits(len: u64) -> bool {
    len <= swap::free_memory() / SHARE
}

pub fn cache_bytes() -> u64 {
    FILES.lock().kept.values().filter(|k| Rc::strong_count(&k.object) == 1).map(|k| resident_of(&k.object)).sum::<u64>() * PAGE
}

pub fn forget_files(pick: impl Fn(usize) -> bool) {
    let ids: Vec<usize> = FILES.lock().kept.keys().copied().collect();
    let ids: Vec<usize> = ids.into_iter().filter(|&id| pick(id)).collect();
    let gone: Vec<Rc<Object>> = {
        let mut files = FILES.lock();
        ids.iter().filter_map(|id| files.kept.remove(id)).map(|k| k.object).collect()
    };
    for o in gone {
        discard(o);
    }
}

pub fn trim_files() {
    let now = timer::now();
    let victims: Vec<Rc<Object>> = {
        let mut files = FILES.lock();
        if now < files.next_trim {
            return;
        }
        files.next_trim = now + timer::us_to_ticks(TRIM_US);
        let mut held = 0;
        let mut order: Vec<(u64, usize, u64)> = Vec::new();
        if order.try_reserve(files.kept.len()).is_err() {
            return;
        }
        for (&id, k) in &files.kept {
            if Rc::strong_count(&k.object) != 1 {
                continue;
            }
            let Some((resident, dirtied)) = k.object.pages.try_lock().map(|st| (st.resident, st.dirtied)) else { continue };
            let bytes = resident * PAGE;
            held += bytes;
            if dirtied == 0 {
                order.push((k.used, id, bytes));
            }
        }
        let limit = allowed(held);
        let mut extra = files.kept.len().saturating_sub(MOST);
        if held <= limit && extra == 0 {
            return;
        }
        order.sort_unstable();
        let mut out = Vec::new();
        if out.try_reserve(order.len()).is_err() {
            return;
        }
        for (_, id, bytes) in order {
            if held <= limit && extra == 0 {
                break;
            }
            if let Some(k) = files.kept.remove(&id) {
                held -= bytes;
                extra = extra.saturating_sub(1);
                out.push(k.object);
            }
        }
        out
    };
    for o in victims {
        discard(o);
    }
}

pub(super) fn shrink(want: usize) -> usize {
    let mut freed = 0;
    while freed < want {
        let victim = {
            let mut files = FILES.lock();
            let id = files.kept.iter().filter(|(_, k)| idle(&k.object) && resident_of(&k.object) > 0).min_by_key(|(_, k)| k.used).map(|(&id, _)| id);
            id.and_then(|id| files.kept.remove(&id))
        };
        let Some(k) = victim else { break };
        freed += resident_of(&k.object) as usize;
        discard(k.object);
    }
    freed
}

pub fn relieve() -> bool {
    if crate::smp::core_id() != 0 {
        return false;
    }
    let Some(files) = FILES.try_lock() else { return false };
    let mut freed = false;
    for k in files.kept.values().filter(|k| idle(&k.object) && resident_of(&k.object) > 0) {
        freed |= k.object.empty();
    }
    freed
}
