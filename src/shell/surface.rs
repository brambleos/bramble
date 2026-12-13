use alloc::rc::Rc;
use core::sync::atomic::{AtomicU64, Ordering};

use super::proc::Windows;
use crate::syscall::{EFAULT, EINVAL, ENOMEM};
use crate::task::{OBJECT_MAX, Object, Task};

pub const BUFFERS: u32 = 2;
const SIDE_MAX: u64 = 8192;
const PAGE: u64 = 4096;
const PROT_RW: u64 = 3;
const MAP_SHARED: u64 = 1;

static TAKEN: AtomicU64 = AtomicU64::new(u64::MAX);

pub fn taken(seq: u64) -> bool {
    TAKEN.load(Ordering::Acquire) >= seq
}

pub fn set_taken(seq: u64) {
    TAKEN.store(seq, Ordering::Release);
}

pub struct Shared {
    pub object: Rc<Object>,
    pub w: u32,
    pub h: u32,
    pub stride: u32,
    pub bytes: u64,
}

impl Shared {
    pub fn offset(&self, index: u32, x: u32, y: u32) -> u64 {
        index as u64 * self.bytes + (y as u64 * self.stride as u64 + x as u64) * 4
    }
}

pub fn open(task: &mut Task, host: &mut dyn Windows, proc: u32, window: u32, (w, h, stride): (u64, u64, u64)) -> i64 {
    if w == 0 || h == 0 || w > SIDE_MAX || h > SIDE_MAX || stride < w || stride > SIDE_MAX {
        return EINVAL;
    }
    let bytes = (stride * h * 4).next_multiple_of(PAGE);
    let total = bytes * BUFFERS as u64;
    if total > OBJECT_MAX {
        return EINVAL;
    }
    if total > task.room() {
        return ENOMEM;
    }
    let object = Object::new(total);
    object.pin(true);
    let Ok(at) = task.map_object(0, total, PROT_RW, MAP_SHARED, (object.clone(), 0, true)) else { return ENOMEM };
    if !task.read_with(at, total, |_| {}) {
        let _ = task.munmap(at, total);
        return ENOMEM;
    }
    let s = Shared { object, w: w as u32, h: h as u32, stride: stride as u32, bytes };
    if !host.surface(proc, window, s) {
        let _ = task.munmap(at, total);
        return EINVAL;
    }
    at as i64
}

pub fn swap(task: &Task, host: &mut dyn Windows, proc: u32, window: u32, index: u64, (w, h): (u64, u64), rect: u64) -> i64 {
    if index >= BUFFERS as u64 || w == 0 || h == 0 || w > SIDE_MAX || h > SIDE_MAX {
        return EINVAL;
    }
    let damage = if rect == 0 {
        (0, 0, w, h)
    } else {
        let Some(b) = task.read(rect, 16) else { return EFAULT };
        let v = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as u64;
        let (x, y) = (v(0).min(w), v(4).min(h));
        (x, y, v(8).min(w - x), v(12).min(h - y))
    };
    let damage = (damage.0 as u32, damage.1 as u32, damage.2 as u32, damage.3 as u32);
    match host.swap(proc, window, index as u32, (w as u32, h as u32), damage) {
        Some(next) => next as i64,
        None => EINVAL,
    }
}
