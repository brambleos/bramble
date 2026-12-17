use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use crate::block;

pub const PAGE: u64 = 4096;
pub const MIN_PAGES: u64 = 16;
const MAGIC: &[u8] = b"SWAPSPACE2";
const MAGIC_AT: usize = 4086;
const VERSION_AT: usize = 1024;
const LAST_AT: usize = 1028;
const BAD_AT: usize = 1032;
const UUID_AT: usize = 1036;
const LABEL_AT: usize = 1052;
const LABEL_MAX: usize = 15;
const HELD: u16 = u16::MAX;
/// A slot whose last reference was dropped while a write to it was still in flight.
/// It is neither allocatable nor freeable until that write completes: the
/// completion frees it. Without the state the slot would be handed to a new
/// swap-out and the older write would land on top of the newer data.
const FREE_ON_DONE: u16 = HELD - 1;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    File,
    Partition,
}

pub struct Area {
    pub name: String,
    pub kind: Kind,
    pub dev: Arc<block::Handle>,
    runs: Vec<(u64, u64, u64)>,
    spp: u64,
    pub pages: u64,
    refs: Vec<u16>,
    pub used: u64,
    pub priority: i32,
    hint: u64,
    pub file: Option<usize>,
    pub system: bool,
    pub failed: bool,
    pub draining: bool,
}

pub fn header(pages: u64, label: &str) -> Vec<u8> {
    let mut h = vec![0u8; PAGE as usize];
    h[VERSION_AT..VERSION_AT + 4].copy_from_slice(&1u32.to_le_bytes());
    let last = pages.saturating_sub(1).min(u32::MAX as u64) as u32;
    h[LAST_AT..LAST_AT + 4].copy_from_slice(&last.to_le_bytes());
    crate::syscall::getrandom(&mut h[UUID_AT..UUID_AT + 16]);
    let name = label.as_bytes();
    let n = name.len().min(LABEL_MAX);
    h[LABEL_AT..LABEL_AT + n].copy_from_slice(&name[..n]);
    h[MAGIC_AT..MAGIC_AT + MAGIC.len()].copy_from_slice(MAGIC);
    h
}

pub fn signed(head: &[u8]) -> Option<u64> {
    if head.len() < PAGE as usize || &head[MAGIC_AT..MAGIC_AT + MAGIC.len()] != MAGIC {
        return None;
    }
    let word = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
    if word(VERSION_AT) != 1 || word(BAD_AT) != 0 {
        return None;
    }
    Some(word(LAST_AT) as u64 + 1)
}

impl Area {
    pub fn new(name: String, kind: Kind, dev: block::Handle, extents: &[(u64, u64)]) -> Result<Area, &'static str> {
        let bs = dev.info.block_size as u64;
        if bs == 0 || !PAGE.is_multiple_of(bs) {
            return Err("the device's blocks do not fit 4 KiB pages");
        }
        let spp = PAGE / bs;
        let mut runs: Vec<(u64, u64, u64)> = Vec::new();
        let mut at = 0u64;
        for &(lba, count) in extents {
            let n = count / spp;
            if n == 0 {
                if at == 0 {
                    return Err("the first 4 KiB of the file are not in one piece");
                }
                continue;
            }
            if lba.checked_add(n * spp).is_none_or(|e| e > dev.info.blocks) {
                return Err("the file's blocks lie outside the device");
            }
            match runs.last_mut() {
                Some(r) if r.1 + r.2 * spp == lba => r.2 += n,
                _ => runs.push((at, lba, n)),
            }
            at += n;
        }
        let Some(&(_, first, _)) = runs.first() else { return Err("the area is empty") };
        let mut head = vec![0u8; PAGE as usize];
        dev.read(first, &mut head).map_err(|e| e.text())?;
        let pages = signed(&head).ok_or("no swap signature; run mkswap first")?.min(at);
        if pages < MIN_PAGES {
            return Err("the area is too small");
        }
        let mut refs = Vec::new();
        refs.try_reserve_exact(pages as usize).map_err(|_| "not enough memory")?;
        refs.resize(pages as usize, 0);
        refs[0] = HELD;
        Ok(Area { name, kind, dev: Arc::new(dev), runs, spp, pages, refs, used: 0, priority: -1, hint: 1, file: None, system: false, failed: false, draining: false })
    }

    pub fn place(&self, page: u64) -> Option<(u64, u64)> {
        let i = self.runs.partition_point(|r| r.0 <= page).checked_sub(1)?;
        let (first, lba, n) = self.runs[i];
        (page < first + n).then(|| (lba + (page - first) * self.spp, first + n - page))
    }

    pub fn spp(&self) -> u64 {
        self.spp
    }

    pub fn free(&self) -> u64 {
        self.pages - 1 - self.used
    }

    pub fn usable(&self) -> bool {
        !self.failed && !self.draining && self.free() > 0
    }

    pub fn first_lba(&self) -> u64 {
        self.runs.first().map_or(0, |r| r.1)
    }

    pub fn take(&mut self, want: usize, base: u64, out: &mut Vec<u64>) -> usize {
        let mut got = 0;
        let mut looked = 0;
        let mut p = self.hint;
        while got < want && looked < self.pages && self.free() > 0 {
            if p >= self.pages {
                p = 1;
            }
            if self.refs[p as usize] == 0 {
                self.refs[p as usize] = 1;
                self.used += 1;
                out.push(base | p);
                got += 1;
            }
            p += 1;
            looked += 1;
        }
        self.hint = p;
        got
    }

    pub fn dup(&mut self, page: u64) {
        // A slot at FREE_ON_DONE has no reference left to copy; no page table names it.
        if let Some(r) = self.refs.get_mut(page as usize).filter(|r| (1..FREE_ON_DONE).contains(*r)) {
            *r = r.saturating_add(1).min(FREE_ON_DONE - 1);
        }
    }

    /// Drop one reference. The last one frees the slot, unless `writing`: a write to
    /// the slot is in flight, so the slot waits at FREE_ON_DONE for its completion.
    pub fn put(&mut self, page: u64, writing: bool) {
        if let Some(r) = self.refs.get_mut(page as usize).filter(|r| (1..FREE_ON_DONE).contains(*r)) {
            *r -= 1;
            if *r == 0 {
                if writing {
                    *r = FREE_ON_DONE;
                } else {
                    self.used -= 1;
                }
            }
        }
    }

    /// No reference and no write pending: the slot is free.
    pub fn is_free(&self, page: u64) -> bool {
        self.refs.get(page as usize).is_some_and(|&r| r == 0)
    }

    pub fn is_free_on_done(&self, page: u64) -> bool {
        self.refs.get(page as usize).is_some_and(|&r| r == FREE_ON_DONE)
    }

    /// The write completed: a slot that was waiting for it is free now.
    pub fn settle(&mut self, page: u64) {
        if let Some(r) = self.refs.get_mut(page as usize).filter(|r| **r == FREE_ON_DONE) {
            *r = 0;
            self.used -= 1;
        }
    }

    pub fn count(&self, page: u64) -> u16 {
        self.refs.get(page as usize).copied().filter(|&r| r != HELD && r != FREE_ON_DONE).unwrap_or(0)
    }
}
