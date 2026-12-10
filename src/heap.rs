use core::alloc::{GlobalAlloc, Layout};
use core::ptr::{self, null_mut};

use crate::sync::SpinLock;

const UNIT: usize = 16;

struct Hole {
    size: usize,
    next: *mut Hole,
}

struct Heap {
    head: *mut Hole,
    start: usize,
    end: usize,
    used: usize,
    size: usize,
}

unsafe impl Send for Heap {}

pub struct Allocator(SpinLock<Heap>);

#[global_allocator]
static HEAP: Allocator = Allocator(SpinLock::new(Heap { head: null_mut(), start: 0, end: 0, used: 0, size: 0 }));

pub fn init(start: u64, end: u64) {
    let start = (start as usize).next_multiple_of(UNIT);
    let end = end as usize & !(UNIT - 1);
    if end <= start + UNIT {
        return;
    }
    let mut heap = HEAP.0.lock();
    let hole = start as *mut Hole;
    unsafe { hole.write(Hole { size: end - start, next: null_mut() }) };
    heap.head = hole;
    heap.start = start;
    heap.end = end;
    heap.size = end - start;
}

pub fn add(start: u64, end: u64) -> usize {
    let start = (start as usize).next_multiple_of(UNIT);
    let end = end as usize & !(UNIT - 1);
    if end <= start + UNIT {
        return 0;
    }
    let mut heap = HEAP.0.lock();
    if heap.size == 0 {
        drop(heap);
        init(start as u64, end as u64);
        return end - start;
    }
    heap.insert(start, end - start);
    heap.start = heap.start.min(start);
    heap.end = heap.end.max(end);
    heap.size += end - start;
    end - start
}

pub fn free_all(addrs: &mut [u64], layout: Layout) {
    addrs.sort_unstable();
    let (size, _) = size_of_request(layout);
    let mut heap = HEAP.0.lock();
    let mut prev = null_mut();
    for &a in addrs.iter() {
        prev = heap.insert_from(prev, a as usize, size);
        heap.used -= size;
    }
}

pub fn usage() -> (usize, usize) {
    let heap = HEAP.0.lock();
    (heap.used, heap.size)
}

fn size_of_request(layout: Layout) -> (usize, usize) {
    (layout.size().max(1).next_multiple_of(UNIT), layout.align().max(UNIT))
}

impl Heap {
    fn alloc(&mut self, layout: Layout) -> *mut u8 {
        let (size, align) = size_of_request(layout);
        let mut prev: *mut Hole = null_mut();
        let mut cur = self.head;
        while !cur.is_null() {
            let (addr, hole_size, next) = unsafe { (cur as usize, (*cur).size, (*cur).next) };
            let mut at = addr.next_multiple_of(align);
            if at != addr && at - addr < UNIT {
                at += align;
            }
            if let Some(end) = at.checked_add(size).filter(|&e| e <= addr + hole_size) {
                let front = at - addr;
                let back = addr + hole_size - end;
                let mut link = next;
                if back > 0 {
                    let tail = end as *mut Hole;
                    unsafe { tail.write(Hole { size: back, next }) };
                    link = tail;
                }
                if front > 0 {
                    unsafe { (*cur).size = front };
                    unsafe { (*cur).next = link };
                } else if prev.is_null() {
                    self.head = link;
                } else {
                    unsafe { (*prev).next = link };
                }
                self.used += size;
                return at as *mut u8;
            }
            prev = cur;
            cur = next;
        }
        null_mut()
    }

    fn free(&mut self, ptr: *mut u8, layout: Layout) {
        let (size, _) = size_of_request(layout);
        self.insert(ptr as usize, size);
        self.used -= size;
    }

    fn insert(&mut self, addr: usize, size: usize) {
        self.insert_from(null_mut(), addr, size);
    }

    fn insert_from(&mut self, from: *mut Hole, addr: usize, size: usize) -> *mut Hole {
        let mut prev = from;
        let mut next = if from.is_null() { self.head } else { unsafe { (*from).next } };
        while !next.is_null() && (next as usize) < addr {
            prev = next;
            next = unsafe { (*next).next };
        }
        let hole = addr as *mut Hole;
        unsafe { hole.write(Hole { size, next }) };
        if !next.is_null() && addr + size == next as usize {
            unsafe {
                (*hole).size += (*next).size;
                (*hole).next = (*next).next;
            }
        }
        if prev.is_null() {
            self.head = hole;
            hole
        } else if prev as usize + unsafe { (*prev).size } == addr {
            unsafe {
                (*prev).size += (*hole).size;
                (*prev).next = (*hole).next;
            }
            prev
        } else {
            unsafe { (*prev).next = hole };
            hole
        }
    }
}

unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.0.lock().alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        self.0.lock().free(ptr, layout)
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let Ok(new_layout) = Layout::from_size_align(new_size, layout.align()) else { return null_mut() };
        if size_of_request(new_layout).0 == size_of_request(layout).0 {
            return ptr;
        }
        let new = unsafe { self.alloc(new_layout) };
        if !new.is_null() {
            unsafe {
                ptr::copy_nonoverlapping(ptr, new, layout.size().min(new_size));
                self.dealloc(ptr, layout);
            }
        }
        new
    }
}
