use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};

const MOST: usize = 4;

#[derive(Clone, Copy)]
struct Work(*const (dyn Fn(usize) + Sync));

unsafe impl Send for Work {}

struct Job {
    serial: u64,
    work: Option<Work>,
    n: usize,
    busy: usize,
}

struct Pool {
    job: Mutex<Job>,
    start: Condvar,
    finish: Condvar,
    next: AtomicUsize,
    done: AtomicUsize,
    workers: AtomicUsize,
}

static POOL: OnceLock<Pool> = OnceLock::new();

pub fn start(apps: usize) {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, MOST);
    let cores = if apps > 0 { cores.min(apps) } else { cores };
    let pool = POOL.get_or_init(|| Pool { job: Mutex::new(Job { serial: 0, work: None, n: 0, busy: 0 }), start: Condvar::new(), finish: Condvar::new(), next: AtomicUsize::new(0), done: AtomicUsize::new(0), workers: AtomicUsize::new(0) });
    let mut started = 0;
    for _ in 1..cores {
        if std::thread::Builder::new().name("compose".into()).spawn(|| worker(pool_ref())).is_ok() {
            started += 1;
        }
    }
    pool.workers.store(started, Ordering::Release);
    crate::println!("windowserver: compositing on {} thread(s)", started + 1);
}

fn pool_ref() -> &'static Pool {
    POOL.get().expect("pool")
}

pub fn online() -> usize {
    POOL.get().map_or(1, |p| p.workers.load(Ordering::Acquire) + 1)
}

fn claim(p: &Pool, work: Work, n: usize) {
    loop {
        let i = p.next.fetch_add(1, Ordering::AcqRel);
        if i >= n {
            return;
        }
        unsafe { (*work.0)(i) };
        p.done.fetch_add(1, Ordering::AcqRel);
    }
}

fn worker(p: &'static Pool) {
    let mut seen = 0u64;
    loop {
        let (work, n) = {
            let mut j = p.job.lock().unwrap_or_else(|e| e.into_inner());
            while j.serial == seen || j.work.is_none() {
                j = p.start.wait(j).unwrap_or_else(|e| e.into_inner());
            }
            seen = j.serial;
            let Some(work) = j.work else { continue };
            j.busy += 1;
            (work, j.n)
        };
        claim(p, work, n);
        let mut j = p.job.lock().unwrap_or_else(|e| e.into_inner());
        j.busy -= 1;
        p.finish.notify_all();
    }
}

pub fn parallel(n: usize, f: &(dyn Fn(usize) + Sync)) {
    let Some(p) = POOL.get().filter(|p| p.workers.load(Ordering::Acquire) > 0 && n > 1) else {
        for i in 0..n {
            f(i);
        }
        return;
    };
    let work = Work(unsafe { core::mem::transmute::<*const (dyn Fn(usize) + Sync + '_), *const (dyn Fn(usize) + Sync + 'static)>(f as *const _) });
    {
        let mut j = p.job.lock().unwrap_or_else(|e| e.into_inner());
        p.next.store(0, Ordering::Release);
        p.done.store(0, Ordering::Release);
        j.serial += 1;
        j.work = Some(work);
        j.n = n;
        p.start.notify_all();
    }
    claim(p, work, n);
    let mut j = p.job.lock().unwrap_or_else(|e| e.into_inner());
    while p.done.load(Ordering::Acquire) < n || j.busy > 0 {
        j = p.finish.wait(j).unwrap_or_else(|e| e.into_inner());
    }
    j.work = None;
}
