//! A few threads that draw tiles.
//!
//! They sleep on a condition variable between frames, so a window that does not change costs
//! nothing. The caller draws too, and small jobs never wake anybody.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

type Job = &'static (dyn Fn(usize) + Sync);

struct State {
    job: Option<Job>,
    count: usize,
    round: u64,
    busy: usize,
}

struct Shared {
    state: Mutex<State>,
    start: Condvar,
    done: Condvar,
    next: AtomicUsize,
}

pub struct Pool {
    shared: Arc<Shared>,
    threads: usize,
}

impl Pool {
    /// One thread fewer than the processor has cores that run programs, three at most: core 0
    /// runs Bramble's kernel, and the caller is one of the drawing threads.
    pub fn new() -> Pool {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        Pool::with_threads(cores.saturating_sub(2).min(3))
    }

    pub fn with_threads(threads: usize) -> Pool {
        let shared = Arc::new(Shared {
            state: Mutex::new(State { job: None, count: 0, round: 0, busy: 0 }),
            start: Condvar::new(),
            done: Condvar::new(),
            next: AtomicUsize::new(0),
        });
        let mut made = 0;
        for _ in 0..threads {
            let s = shared.clone();
            let t = std::thread::Builder::new().name("draw".into()).stack_size(256 << 10).spawn(move || work(&s));
            made += usize::from(t.is_ok());
        }
        Pool { shared, threads: made }
    }

    /// Calls `f` with every number below `count`, and returns when all calls ended.
    pub fn run(&self, count: usize, spread: bool, f: &(dyn Fn(usize) + Sync)) {
        if self.threads == 0 || count < 2 || !spread {
            (0..count).for_each(f);
            return;
        }
        // SAFETY: every thread that took the job gives it back before this returns, so the
        // borrow never outlives the call.
        let job: Job = unsafe { core::mem::transmute::<&(dyn Fn(usize) + Sync), Job>(f) };
        {
            let mut s = self.shared.state.lock().unwrap();
            self.shared.next.store(0, Ordering::Relaxed);
            (s.job, s.count, s.busy) = (Some(job), count, 0);
            s.round += 1;
        }
        for _ in 0..self.threads.min(count - 1) {
            self.shared.start.notify_one();
        }
        // The guard takes the job back even if `f` panics in this thread.
        let _end = End(&self.shared);
        take(&self.shared, count, job);
    }
}

impl Default for Pool {
    fn default() -> Self {
        Pool::new()
    }
}

struct End<'a>(&'a Shared);

impl Drop for End<'_> {
    fn drop(&mut self) {
        self.0.next.store(usize::MAX / 2, Ordering::Relaxed);
        let mut s = self.0.state.lock().unwrap();
        s.job = None;
        while s.busy > 0 {
            s = self.0.done.wait(s).unwrap();
        }
    }
}

fn take(shared: &Shared, count: usize, job: Job) {
    loop {
        let i = shared.next.fetch_add(1, Ordering::Relaxed);
        if i >= count {
            return;
        }
        job(i);
    }
}

fn work(shared: &Shared) {
    let mut seen = 0;
    loop {
        let (job, count) = {
            let mut s = shared.state.lock().unwrap();
            loop {
                if s.round != seen
                    && let Some(job) = s.job
                {
                    seen = s.round;
                    s.busy += 1;
                    break (job, s.count);
                }
                s = shared.start.wait(s).unwrap();
            }
        };
        take(shared, count, job);
        let mut s = shared.state.lock().unwrap();
        s.busy -= 1;
        if s.busy == 0 {
            shared.done.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_number_is_drawn_once() {
        let pool = Pool::with_threads(3);
        for round in 0..2000 {
            let count = round % 37;
            let hits: Vec<AtomicUsize> = (0..count).map(|_| AtomicUsize::new(0)).collect();
            pool.run(count, true, &|i| {
                hits[i].fetch_add(1, Ordering::Relaxed);
            });
            assert!(hits.iter().all(|h| h.load(Ordering::Relaxed) == 1));
        }
    }
}
