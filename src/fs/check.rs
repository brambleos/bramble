use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

pub(super) const MAX_CLUSTERS: u32 = 1 << 26;
pub(super) const STEP: u32 = 4096;

pub(super) fn clock_us() -> u64 {
    crate::timer::ticks_to_us(crate::timer::now())
}

pub(super) struct Marks {
    bits: Vec<u64>,
}

impl Marks {
    pub(super) fn new(n: u32) -> Self {
        Marks { bits: vec![0; n as usize / 64 + 1] }
    }

    pub(super) fn get(&self, c: u32) -> bool {
        self.bits.get(c as usize / 64).is_some_and(|w| w >> (c % 64) & 1 != 0)
    }

    pub(super) fn set(&mut self, c: u32) -> bool {
        match self.bits.get_mut(c as usize / 64) {
            Some(w) => {
                let old = *w >> (c % 64) & 1 != 0;
                *w |= 1 << (c % 64);
                old
            }
            None => true,
        }
    }

    pub(super) fn clear(&mut self, c: u32) {
        if let Some(w) = self.bits.get_mut(c as usize / 64) {
            *w &= !(1 << (c % 64));
        }
    }

    pub(super) fn reset(&mut self) {
        self.bits.fill(0);
    }
}

pub(super) struct Scan {
    pub(super) seen: Marks,
    pub(super) fresh: Marks,
    pub(super) done: BTreeSet<u32>,
    pub(super) stack: Vec<(u32, u32, String)>,
    pub(super) cur: Option<(u32, u32, u64, String)>,
    pub(super) deferred: Vec<u32>,
    pub(super) marked: u64,
    pub(super) restarts: u32,
}

impl Scan {
    pub(super) fn new(n: u32) -> Self {
        Scan {
            seen: Marks::new(n),
            fresh: Marks::new(n),
            done: BTreeSet::new(),
            stack: Vec::new(),
            cur: None,
            deferred: Vec::new(),
            marked: 0,
            restarts: 0,
        }
    }

    pub(super) fn reset(&mut self) {
        self.seen.reset();
        self.fresh.reset();
        self.done.clear();
        self.stack.clear();
        self.cur = None;
        self.deferred.clear();
        self.marked = 0;
        self.restarts += 1;
    }

    pub(super) fn walked(&self, key: u32, off: u64) -> bool {
        self.done.contains(&key) || self.cur.as_ref().is_some_and(|c| c.0 == key && off < c.2)
    }

    pub(super) fn mark(&mut self, c: u32) -> bool {
        self.marked += 1;
        !self.seen.set(c)
    }

    pub(super) fn hold(&mut self, list: &[u32], walked: bool, name: &str) -> Result<(), String> {
        if !walked {
            for &c in list {
                if !self.mark(c) {
                    return Err(format!("cross-linked clusters ({name})"));
                }
            }
        }
        self.deferred.extend_from_slice(list);
        Ok(())
    }
}

pub(super) fn join(path: &str, name: &str) -> String {
    let mut p = String::from(path);
    p.push('/');
    p.push_str(name);
    p
}
