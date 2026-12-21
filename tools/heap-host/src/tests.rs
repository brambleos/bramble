use super::*;
use std::time::Instant;

const MIB: usize = 1 << 20;

/// Memory for a heap, in ranges the way a machine's map gives them, and never freed.
fn heap(ranges: &[(usize, usize)]) -> Allocator {
    let a = Allocator::new();
    for &(skew, len) in ranges {
        let at = unsafe { std::alloc::alloc(Layout::from_size_align(skew + len, 4 * MIB).unwrap()) } as usize;
        assert_ne!(at, 0);
        a.join(at + skew, at + skew + len);
    }
    a
}

impl Allocator {
    /// `add`, on this heap.
    fn join(&self, start: usize, end: usize) {
        self.0.lock().join(start, end);
    }

    fn get(&self, size: usize, align: usize) -> usize {
        let l = Layout::from_size_align(size, align).unwrap();
        let p = unsafe { self.alloc(l) } as usize;
        assert!(p.is_multiple_of(align), "{size} bytes aligned to {align} came at {p:x}");
        p
    }

    fn put(&self, p: usize, size: usize, align: usize) {
        unsafe { self.dealloc(p as *mut u8, Layout::from_size_align(size, align).unwrap()) };
    }

    /// Every list against the table, and every byte accounted for.
    fn check(&self) -> usize {
        let h = self.0.lock();
        let mut free = 0;
        for r in &h.regions[..h.count] {
            free += r.end - r.fresh;
            let (mut p, mut heads) = (r.start, [0usize; ORDERS]);
            while p < r.fresh {
                let s = r.state(p) as usize;
                if s == 0 {
                    p += FRAME;
                    continue;
                }
                let len = FRAME << (s - 1);
                assert!(p.is_multiple_of(len) && p + len <= r.fresh);
                for inner in (p + FRAME..p + len).step_by(FRAME) {
                    assert_eq!(r.state(inner), 0, "a free block inside a free block");
                }
                let half = p ^ len;
                assert!(s == ORDERS || half < r.start || half + len > r.end || r.state(half) as usize != s, "two free halves side by side");
                heads[s - 1] += 1;
                free += len;
                p += len;
            }
            for order in 0..ORDERS {
                let (mut n, mut prev, mut cur) = (0, null_mut(), r.free[order]);
                while !cur.is_null() {
                    assert_eq!(r.state(cur as usize) as usize, order + 1);
                    assert_eq!(unsafe { (*cur).prev }, prev);
                    (prev, cur) = (cur, unsafe { (*cur).next });
                    n += 1;
                }
                assert_eq!(n, heads[order]);
                assert_eq!(r.some & (1 << order) != 0, n > 0);
            }
        }
        for (class, &head) in h.slabs.iter().enumerate() {
            let (mut cur, mut prev) = (head, null_mut());
            while !cur.is_null() {
                let s = unsafe { &*cur };
                assert_eq!((s.magic, s.class as usize, s.prev), (SLAB_MAGIC, class, prev));
                assert!((s.used as usize) < room(class) && s.used <= s.fresh);
                (prev, cur) = (cur, s.next);
            }
        }
        free + h.frames.len * FRAME
    }

    fn slabs_kept(&self) -> usize {
        self.0.lock().slabs.iter().filter(|s| !s.is_null()).count() * SLAB
    }

    fn used(&self) -> usize {
        self.0.lock().used
    }

    fn size(&self) -> usize {
        self.0.lock().size
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn stamp(p: usize, size: usize, tag: u64) {
    let b = unsafe { core::slice::from_raw_parts_mut(p as *mut u8, size) };
    for (i, x) in b.iter_mut().enumerate().filter(|(i, _)| *i < 64 || i % 509 == 0 || *i + 64 >= size) {
        *x = (tag as usize + i) as u8;
    }
}

fn holds(p: usize, size: usize, tag: u64) {
    let b = unsafe { core::slice::from_raw_parts(p as *const u8, size) };
    for (i, x) in b.iter().enumerate().filter(|(i, _)| *i < 64 || i % 509 == 0 || *i + 64 >= size) {
        assert_eq!(*x, (tag as usize + i) as u8, "byte {i} of {size} at {p:x} was overwritten");
    }
}

#[test]
fn every_size_has_a_place() {
    let mut worst = 0;
    for size in 1..=40_000usize {
        for align in [1, 8, 16, 64, 256, 1024, 2048, 4096, 65536] {
            let k = kind_of(Layout::from_size_align(size, align).unwrap());
            assert!(k.bytes() >= size, "{size} {align} {k:?}");
            if let Kind::Small(c) = k {
                assert!(natural(c) >= align && first(c).is_multiple_of(align) && first(c) + room(c) * SIZES[c] as usize <= SLAB && room(c) >= 3);
            }
            if size >= 64 && align <= 16 {
                worst = worst.max((k.bytes() - size) * 100 / size);
            }
        }
    }
    assert!(worst <= 51, "{worst} % wasted");
    assert!(size_of::<Slab>() <= SLAB_HEAD);
}

#[test]
fn random_work_leaves_nothing_behind() {
    for seed in 1..=6u64 {
        let a = heap(&[(5 * FRAME, 61 * MIB + 3 * FRAME), (0, 20 * MIB), (FRAME, 300 << 10), (2 * FRAME, 9 * MIB)]);
        let (all, mut rng) = (a.size(), Rng(seed * 0x9E37_79B9_7F4A_7C15));
        assert_eq!(a.check(), all);
        let mut live: Vec<(usize, usize, usize, u64)> = Vec::new();
        for step in 0..60_000u64 {
            if rng.below(100) < if step / 10_000 % 2 == 0 { 60 } else { 42 } || live.is_empty() {
                let size = match rng.below(20) {
                    0..=9 => 1 + rng.below(700),
                    10..=13 => 1 + rng.below(12_000),
                    14..=17 => FRAME,
                    18 => 1 + rng.below(300_000),
                    _ => 1 + rng.below(9 * MIB),
                };
                let align = if size == FRAME { FRAME } else { 1 << [0, 3, 4, 4, 6, 8, 11, 12, 16, 19][rng.below(10)] };
                let p = a.get(size, align);
                if p != 0 {
                    stamp(p, size, step);
                    live.push((p, size, align, step));
                }
            } else {
                let (p, size, align, tag) = live.swap_remove(rng.below(live.len()));
                holds(p, size, tag);
                a.put(p, size, align);
            }
            if step % 5_000 == 0 {
                a.check();
            }
        }
        for (p, size, align, tag) in live.drain(..) {
            holds(p, size, tag);
            a.put(p, size, align);
        }
        assert_eq!(a.used(), 0);
        assert_eq!(a.check() + a.slabs_kept(), all);
        let big = a.get(52 * MIB, FRAME);
        assert_ne!(big, 0, "the memory did not join up again");
        a.put(big, 52 * MIB, FRAME);
    }
    assert_eq!(break_count(), (0, 0));
}

#[test]
fn large_blocks_fit_exactly_and_may_fail() {
    let a = heap(&[(0, 16 * MIB)]);
    let all = a.check();
    for size in [4 * MIB + 1, 5 * MIB, 8 * MIB, 11 * MIB + 5] {
        let p = a.get(size, FRAME);
        assert_ne!(p, 0);
        assert_eq!(a.check(), all - size.next_multiple_of(FRAME));
        a.put(p, size, FRAME);
        assert_eq!(a.check(), all);
    }
    assert_eq!(a.get(17 * MIB, FRAME), 0);
    assert_eq!(a.get(all + 1, 1), 0);
    let p = a.get(all - 4 * MIB, FRAME);
    assert!(p != 0 && a.check() == 4 * MIB);
}

#[test]
fn a_run_that_is_no_power_of_two_is_found() {
    // Free: two pages, then seven that start on an odd page.
    let a = heap(&[(0, 2 * MIB)]);
    let mut held = Vec::new();
    loop {
        match a.get(FRAME, FRAME) {
            0 => break,
            p => held.push(p),
        }
    }
    held.sort();
    let odd = held.iter().position(|p| p / FRAME % 8 == 3).unwrap();
    for k in 0..7 {
        a.put(held[odd + k], FRAME, FRAME);
    }
    let p = a.get(6 * FRAME, 16);
    assert_eq!(p, held[odd]);
    assert_eq!(a.get(2 * FRAME, 16), 0);
    assert_eq!(a.check(), FRAME);
}

#[test]
fn the_first_pages_are_the_lowest() {
    let a = heap(&[(3 * FRAME, 40 * MIB + 7 * FRAME)]);
    let first = a.0.lock().regions[0].start;
    for _ in 0..300 {
        assert!(a.get(FRAME, FRAME) < first + 4 * MIB);
    }
    assert!(a.get(256 << 10, 512 << 10) < first + 4 * MIB);
}

#[test]
fn a_page_given_back_twice_is_refused() {
    let a = heap(&[(0, 8 * MIB)]);
    let p = a.get(3 * FRAME, 16);
    a.put(p, 3 * FRAME, 16);
    let before = a.check();
    a.0.lock().used += 3 * FRAME;
    a.put(p, 3 * FRAME, 16);
    assert_eq!(a.check(), before);
    DOUBLED.store(0, Ordering::Relaxed);
}

#[test]
fn growing_keeps_the_bytes() {
    let a = heap(&[(0, 32 * MIB)]);
    let mut size = 1;
    let mut p = a.get(size, 8);
    stamp(p, 1, 7);
    while size < 6 * MIB {
        let next = size * 5 / 3 + 1;
        p = unsafe { a.realloc(p as *mut u8, Layout::from_size_align(size, 8).unwrap(), next) } as usize;
        assert_ne!(p, 0);
        let b = unsafe { core::slice::from_raw_parts_mut(p as *mut u8, next) };
        assert_eq!(b[0], 7);
        assert_eq!(b[size - 1], if size == 1 { 7 } else { 9 });
        b[next - 1] = 9;
        size = next;
    }
    a.put(p, size, 8);
    assert_eq!(a.used(), 0);
}

/// While the heap is filled the firmware's page tables still protect some of the memory.
#[test]
fn memory_is_not_touched_before_it_is_needed() {
    let len = 64 * MIB;
    let at = unsafe { std::alloc::alloc(Layout::from_size_align(len, 4 * MIB).unwrap()) } as usize;
    unsafe { ptr::write_bytes(at as *mut u8, 0xEE, len) };
    let a = Allocator::new();
    a.0.lock().join(at, at + len);
    let clean = |from: usize| unsafe { core::slice::from_raw_parts((at + from) as *const u8, len - from) }.iter().all(|&b| b == 0xEE);
    assert!(clean(0));
    for _ in 0..50 {
        a.get(FRAME, FRAME);
        a.get(100, 8);
    }
    assert!(clean(4 * MIB));
    a.get(9 * MIB, FRAME);
    assert!(clean(24 * MIB));
    assert_eq!(a.check() + a.used(), a.size() - a.slabs_kept() + 50 * 112);
}

/// Not a limit on the Mac's speed, but on the shape: the cost does not follow how
/// scattered the free memory is.
#[test]
fn scattered_memory_costs_no_more() {
    let a = heap(&[(0, 256 * MIB)]);
    let time = |n: usize, f: &mut dyn FnMut()| {
        let t = Instant::now();
        for _ in 0..n {
            f();
        }
        t.elapsed().as_nanos() as usize / n
    };
    let mut burst = || {
        let p: Vec<usize> = (0..2048).map(|_| a.get(FRAME, FRAME)).collect();
        p.iter().for_each(|&p| a.put(p, FRAME, FRAME));
    };
    let whole = time(20, &mut burst);
    let all: Vec<usize> = std::iter::from_fn(|| Some(a.get(FRAME, FRAME)).filter(|&p| p != 0)).collect();
    all.iter().step_by(2).rev().for_each(|&p| a.put(p, FRAME, FRAME));
    let scattered = time(20, &mut burst);
    let refused = time(20, &mut || assert_eq!(a.get(8 * MIB, FRAME), 0));
    eprintln!("2048 pages and back: {whole} ns whole, {scattered} ns scattered; 8 MiB refused in {refused} ns");
    assert!(scattered < whole * 4 + 1_000_000);
}
