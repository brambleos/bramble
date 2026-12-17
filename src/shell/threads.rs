use alloc::string::String;
use alloc::vec::Vec;

use crate::sync::SpinLock;

const COMM: usize = 15;

static THREADS: SpinLock<Vec<(u32, u32, String)>> = SpinLock::new(Vec::new());

fn cut(name: &str) -> String {
    let mut end = name.len().min(COMM);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    String::from(&name[..end])
}

pub(super) fn add(tid: u32, tgid: u32, name: &str) {
    THREADS.lock().push((tid, tgid, cut(name)));
}

pub(super) fn forget(tid: u32) {
    THREADS.lock().retain(|t| t.0 != tid);
}

pub(super) fn rename(tid: u32, name: &str) -> bool {
    let mut t = THREADS.lock();
    let Some(e) = t.iter_mut().find(|e| e.0 == tid) else { return false };
    e.2 = cut(name);
    true
}

pub(super) fn of(tgid: u32) -> Vec<u32> {
    let mut out = alloc::vec![tgid];
    out.extend(THREADS.lock().iter().filter(|t| t.1 == tgid).map(|t| t.0));
    out
}

/// How many threads these programs have together.
pub(super) fn count(programs: &[u32]) -> usize {
    programs.len() + THREADS.lock().iter().filter(|t| programs.contains(&t.1)).count()
}

pub(super) fn name(tid: u32) -> Option<String> {
    THREADS.lock().iter().find(|t| t.0 == tid).map(|t| t.2.clone())
}

pub(super) fn group_of(tid: u32) -> Option<u32> {
    THREADS.lock().iter().find(|t| t.0 == tid).map(|t| t.1)
}
