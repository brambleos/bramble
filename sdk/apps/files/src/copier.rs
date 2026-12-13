use std::collections::{HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};

use bramble_gui::sys::syscall6;

use crate::timer;
use crate::vfs::Error;

const CHUNK: usize = 1 << 20;
const SLOW_CHUNK: usize = 256 << 10;
const SLOW_FLAG: &str = "/tmp/.files-slow-copy";
const COPY_FILE_RANGE: u64 = 285;
const NO_KERNEL_COPY: [i64; 5] = [-9, -18, -22, -38, -95];

pub const COPYING: &str = "Copying";
pub const MOVING: &str = "Moving";
pub const DELETING: &str = "Deleting";

pub enum Task {
    Dir(String),
    Link { target: String, dst: String },
    File { src: String, dst: String },
    Remove(String),
}

pub enum End {
    Done,
    Stopped(Option<String>),
    Failed(String, Error),
}

pub struct Op {
    pub id: u64,
    pub verb: &'static str,
    pub count: usize,
    pub dest: String,
    pub total: u64,
    pub select: Vec<String>,
    pub started: u64,
    slow: bool,
    done: AtomicU64,
    stop: AtomicBool,
    tasks: Mutex<VecDeque<Task>>,
    end: Mutex<Option<End>>,
}

impl Op {
    pub fn done(&self) -> u64 {
        self.done.load(Ordering::Relaxed)
    }

    pub fn live(&self) -> bool {
        lock(&self.end).is_none()
    }

    fn finish(&self, e: End) {
        *lock(&self.end) = Some(e);
    }
}

pub struct Plan {
    pub verb: &'static str,
    pub count: usize,
    pub dest: String,
    pub total: u64,
    pub tasks: VecDeque<Task>,
    pub select: Vec<String>,
}

impl Plan {
    pub fn new(verb: &'static str, count: usize, dest: &str) -> Plan {
        Plan { verb, count, dest: dest.to_string(), total: 0, tasks: VecDeque::new(), select: Vec::new() }
    }
}

struct Shared {
    ops: Mutex<Vec<Arc<Op>>>,
    wake: Condvar,
    next: AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn shared() -> &'static Shared {
    static S: OnceLock<Shared> = OnceLock::new();
    S.get_or_init(|| {
        std::thread::spawn(worker);
        Shared { ops: Mutex::new(Vec::new()), wake: Condvar::new(), next: AtomicU64::new(1) }
    })
}

pub fn start(p: Plan) -> u64 {
    let s = shared();
    let id = s.next.fetch_add(1, Ordering::Relaxed);
    let op = Op { id, verb: p.verb, count: p.count, dest: p.dest, total: p.total, select: p.select, started: timer::now(), slow: fs::metadata(SLOW_FLAG).is_ok(), done: AtomicU64::new(0), stop: AtomicBool::new(false), tasks: Mutex::new(p.tasks), end: Mutex::new(None) };
    lock(&s.ops).push(Arc::new(op));
    s.wake.notify_all();
    id
}

pub fn stop(id: u64) {
    let s = shared();
    if let Some(op) = lock(&s.ops).iter().find(|o| o.id == id) {
        op.stop.store(true, Ordering::Relaxed);
    }
    s.wake.notify_all();
}

pub fn live() -> Vec<Arc<Op>> {
    lock(&shared().ops).iter().filter(|o| o.live()).cloned().collect()
}

pub fn busy() -> bool {
    !lock(&shared().ops).is_empty()
}

pub fn take_ended() -> Vec<(Arc<Op>, End)> {
    let mut g = lock(&shared().ops);
    let mut out = Vec::new();
    g.retain(|o| match lock(&o.end).take() {
        Some(e) => {
            out.push((o.clone(), e));
            false
        }
        None => true,
    });
    out
}

struct Cur {
    src: File,
    dst: File,
    from: String,
    to: String,
    kernel: bool,
}

fn worker() {
    let s = shared();
    let mut open: HashMap<u64, Cur> = HashMap::new();
    let mut buf: Vec<u8> = Vec::new();
    let mut turn = 0usize;
    loop {
        let ops: Vec<Arc<Op>> = {
            let mut g = lock(&s.ops);
            loop {
                let live: Vec<Arc<Op>> = g.iter().filter(|o| o.live()).cloned().collect();
                if !live.is_empty() {
                    break live;
                }
                g = s.wake.wait(g).unwrap_or_else(|e| e.into_inner());
            }
        };
        turn = turn.wrapping_add(1);
        let op = &ops[turn % ops.len()];
        step(op, &mut open, &mut buf);
    }
}

fn chunk(c: &mut Cur, buf: &mut Vec<u8>, max: usize) -> Result<u64, Error> {
    if c.kernel {
        let n = syscall6(COPY_FILE_RANGE, c.src.as_raw_fd() as u64, 0, c.dst.as_raw_fd() as u64, 0, max as u64, 0);
        if n >= 0 {
            return Ok(n as u64);
        }
        if !NO_KERNEL_COPY.contains(&n) {
            return Err(Error::from(std::io::Error::from_raw_os_error((-n) as i32)));
        }
        c.kernel = false;
    }
    if buf.is_empty() {
        buf.resize(CHUNK, 0);
    }
    let n = c.src.read(&mut buf[..max])?;
    c.dst.write_all(&buf[..n])?;
    Ok(n as u64)
}

fn step(op: &Op, open: &mut HashMap<u64, Cur>, buf: &mut Vec<u8>) {
    if op.stop.load(Ordering::Relaxed) {
        let half = open.remove(&op.id).map(|c| {
            drop(c.dst);
            let _ = fs::remove_file(&c.to);
            c.to
        });
        op.finish(End::Stopped(half));
        return;
    }
    if let Some(c) = open.get_mut(&op.id) {
        match chunk(c, buf, if op.slow { SLOW_CHUNK } else { CHUNK }) {
            Ok(0) => {
                open.remove(&op.id);
            }
            Ok(n) => {
                op.done.fetch_add(n, Ordering::Relaxed);
                if op.slow {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
            Err(e) => {
                let Some(c) = open.remove(&op.id) else { return };
                drop(c.dst);
                let _ = fs::remove_file(&c.to);
                op.finish(End::Failed(c.from, e));
            }
        }
        return;
    }
    let Some(task) = lock(&op.tasks).pop_front() else {
        op.finish(End::Done);
        return;
    };
    let r = match task {
        Task::Dir(dst) => match fs::symlink_metadata(&dst) {
            Ok(_) => Ok(()),
            Err(_) => fs::create_dir(&dst).map_err(|e| (dst, Error::from(e))),
        },
        Task::Link { target, dst } => std::os::unix::fs::symlink(&target, &dst).map_err(|e| (dst, Error::from(e))),
        Task::File { src, dst } => match File::open(&src) {
            Err(e) => Err((src, Error::from(e))),
            Ok(f) => match OpenOptions::new().write(true).create_new(true).open(&dst) {
                Err(e) => Err((dst, Error::from(e))),
                Ok(d) => {
                    open.insert(op.id, Cur { src: f, dst: d, from: src, to: dst, kernel: true });
                    Ok(())
                }
            },
        },
        Task::Remove(p) => {
            let r = match fs::symlink_metadata(&p) {
                Ok(md) if md.is_dir() => fs::remove_dir_all(&p),
                Ok(_) => fs::remove_file(&p),
                Err(_) => Ok(()),
            };
            if r.is_ok() && op.verb == DELETING {
                op.done.fetch_add(1, Ordering::Relaxed);
            }
            r.map_err(|e| (p, Error::from(e)))
        }
    };
    if let Err((p, e)) = r {
        op.finish(End::Failed(p, e));
    }
}
