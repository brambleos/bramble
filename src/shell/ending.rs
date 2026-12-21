use alloc::vec::Vec;

use crate::process::{self, Kind, Process};

const SIGCONT: u32 = 18;

pub fn survivors() -> Vec<Process> {
    process::list().into_iter().filter(|p| p.pid > 1 && !p.zombie && matches!(p.kind, Kind::App | Kind::Window)).collect()
}

pub fn signal_all(sig: u32) -> Vec<Process> {
    let all = survivors();
    let mut posted = false;
    for p in &all {
        if p.kind == Kind::Window {
            super::procfs::signal("shutdown", 0, 0, p.pid as i64, sig as i64);
            continue;
        }
        posted |= process::post(p.pid, sig, 1, 0);
        if p.stopped {
            posted |= process::post(p.pid, SIGCONT, 1, 0);
        }
    }
    if posted {
        super::files::wake();
    }
    all
}
