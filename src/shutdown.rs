use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::process::{self, Kind, Process};
use crate::{block, println, shell, timer, vfs};

const LAUNCHD_US: u64 = 45_000_000;
const GRACE_US: u64 = 5_000_000;
const KILL_US: u64 = 1_000_000;
const SIGTERM: u32 = 15;
const SIGKILL: u32 = 9;

static DONE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Launchd,
    Term,
    Kill,
    Sync,
    Done,
}

pub struct Shutdown {
    pub reboot: bool,
    phase: Phase,
    until: u64,
    total: usize,
    left: usize,
    launchd: Option<u32>,
    status: String,
}

fn launchd_pid() -> Option<u32> {
    process::list().into_iter().find(|p| p.name == "launchd" && p.kind == Kind::App && p.ppid == 1 && p.uid == 0).map(|p| p.pid)
}

fn jobs_of(launchd: u32) -> usize {
    process::list().iter().filter(|p| p.sid == launchd && p.pid != launchd && !p.zombie).count()
}

fn names(list: &[Process]) -> String {
    let mut seen: Vec<&str> = Vec::new();
    for p in list {
        if !seen.contains(&p.name.as_str()) {
            seen.push(&p.name);
        }
    }
    let shown: Vec<&str> = seen.iter().take(3).copied().collect();
    let more = seen.len().saturating_sub(3);
    if more > 0 { format!("{} and {more} more", shown.join(", ")) } else { shown.join(", ") }
}

fn detail(list: &[Process]) -> String {
    list.iter().map(|p| format!("{} ({})", p.name, p.pid)).collect::<Vec<_>>().join(", ")
}

fn finish_disks() -> (usize, usize) {
    let volumes = vfs::with(|fs| fs.volumes()).unwrap_or_default();
    let mut gone = 0;
    for v in volumes.iter().filter(|v| !v.system) {
        if vfs::with(|fs| fs.unmount(v.id, true)).is_some_and(|r| r.is_ok()) {
            gone += 1;
        }
    }
    crate::save_log();
    vfs::sync_all();
    let mut flushed = 0;
    for b in block::list() {
        if block::open(b.id).is_some_and(|h| h.flush().is_ok()) {
            flushed += 1;
        }
    }
    (gone, flushed)
}

impl Shutdown {
    pub fn new(reboot: bool) -> Self {
        let mut s = Shutdown { reboot, phase: Phase::Done, until: 0, total: 0, left: 0, launchd: None, status: String::new() };
        if DONE.load(Ordering::Acquire) {
            return s;
        }
        println!("shutdown: {}", if reboot { "restarting" } else { "powering off" });
        s.launchd = launchd_pid();
        if shell::stop_launchd() {
            s.phase = Phase::Launchd;
            s.until = timer::deadline_us(LAUNCHD_US);
            s.total = s.launchd.map_or(0, jobs_of);
            s.left = s.total;
            s.status = String::from("Stopping services");
            println!("shutdown: asked launchd to stop its {} job(s)", s.total);
        } else {
            s.term();
        }
        s
    }

    pub fn done(&self) -> bool {
        self.phase == Phase::Done
    }

    pub fn status(&self) -> &str {
        &self.status
    }

    pub fn progress(&self) -> f32 {
        let part = |left: usize, total: usize| if total == 0 { 1.0 } else { 1.0 - left.min(total) as f32 / total as f32 };
        match self.phase {
            Phase::Launchd => 0.05 + 0.35 * part(self.left, self.total),
            Phase::Term => 0.4 + 0.4 * part(self.left, self.total),
            Phase::Kill => 0.85,
            Phase::Sync => 0.92,
            Phase::Done => 1.0,
        }
    }

    pub fn step(&mut self, now: u64) {
        match self.phase {
            Phase::Launchd => {
                if !shell::launchd_running() {
                    println!("shutdown: launchd stopped its jobs");
                    self.term();
                } else if now >= self.until {
                    println!("shutdown: launchd did not stop within {} s", LAUNCHD_US / 1_000_000);
                    self.term();
                } else {
                    self.left = self.launchd.map_or(0, jobs_of);
                    self.status = if self.left > 0 { format!("Stopping services ({} left)", self.left) } else { String::from("Stopping services") };
                }
            }
            Phase::Term => {
                let left = shell::survivors();
                self.left = left.len();
                if left.is_empty() {
                    println!("shutdown: every process has ended");
                    self.sync();
                } else if now >= self.until {
                    println!("shutdown: sent SIGKILL to {} process(es) still running after {} s: {}", left.len(), GRACE_US / 1_000_000, detail(&left));
                    shell::signal_all(SIGKILL);
                    self.phase = Phase::Kill;
                    self.until = timer::deadline_us(KILL_US);
                    self.status = format!("Stopping {}", names(&left));
                } else {
                    self.status = format!("Waiting for {} to quit", names(&left));
                }
            }
            Phase::Kill => {
                let left = shell::survivors();
                if left.is_empty() || now >= self.until {
                    if !left.is_empty() {
                        println!("shutdown: {} process(es) are still there after SIGKILL: {}", left.len(), detail(&left));
                    }
                    self.sync();
                }
            }
            Phase::Sync => {
                let (gone, flushed) = finish_disks();
                println!("shutdown: unmounted {gone} volume(s), saved every file system and flushed {flushed} disk(s)");
                self.phase = Phase::Done;
                self.status = String::from(if self.reboot { "Restarting" } else { "Turning off" });
                DONE.store(true, Ordering::Release);
            }
            Phase::Done => {}
        }
    }

    fn term(&mut self) {
        let all = shell::signal_all(SIGTERM);
        if all.is_empty() {
            println!("shutdown: no other processes are running");
            self.sync();
            return;
        }
        println!("shutdown: sent SIGTERM to {} process(es): {}", all.len(), detail(&all));
        self.phase = Phase::Term;
        self.total = all.len();
        self.left = all.len();
        self.until = timer::deadline_us(GRACE_US);
        self.status = format!("Asking {} to quit", names(&all));
    }

    fn sync(&mut self) {
        self.phase = Phase::Sync;
        self.status = String::from("Saving files to disk");
    }
}
