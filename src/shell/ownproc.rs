use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write;

use super::files::{Desc, Table};
use super::procfs::Open;
use crate::syscall::{self, EACCES, ENOENT, ENOTDIR};
use crate::task::Task;

const O_ACCMODE: u64 = 3;
const O_CREAT: u64 = 0o100;
const O_DIRECTORY: u64 = 0o40000;
const O_CLOEXEC: u64 = 0o2000000;
const PAGE_KB: u64 = 4;

fn install(table: &mut Table, o: Open, flags: u64) -> i64 {
    table.install(Desc::Proc(o), flags & O_CLOEXEC != 0).map_or(syscall::EMFILE, |fd| fd as i64)
}

fn status(task: &Task, pid: u32) -> String {
    let [size, rss, shared, text, _, data, _] = task.statm();
    let mut s = String::new();
    for line in super::procfs::status_of(pid).lines().filter(|l| !l.starts_with("VmRSS:") && !l.starts_with("Threads:")) {
        s.push_str(line);
        s.push('\n');
    }
    let _ = write!(
        s,
        "VmPeak:\t{} kB\nVmSize:\t{} kB\nVmLck:\t0 kB\nVmPin:\t0 kB\nVmHWM:\t{} kB\nVmRSS:\t{} kB\nRssAnon:\t{} kB\nRssFile:\t0 kB\nRssShmem:\t{} kB\n\
         VmData:\t{} kB\nVmStk:\t{} kB\nVmExe:\t{} kB\nVmLib:\t0 kB\nVmPTE:\t0 kB\nVmSwap:\t0 kB\nThreads:\t{}\nCpus_allowed_list:\t0-{}\n",
        size * PAGE_KB,
        size * PAGE_KB,
        rss * PAGE_KB,
        rss * PAGE_KB,
        rss.saturating_sub(shared) * PAGE_KB,
        shared * PAGE_KB,
        data * PAGE_KB,
        task.stack_size() / 1024,
        text * PAGE_KB,
        task.threads(),
        crate::smp::online().max(1) - 1
    );
    s
}

fn rollup(task: &Task) -> String {
    let [_, rss, shared, ..] = task.statm();
    let anon = rss.saturating_sub(shared) * PAGE_KB;
    format!(
        "00400000-ffffffffff600000 ---p 00000000 00:00 0                          [rollup]\nRss:\t{} kB\nPss:\t{} kB\nPss_Anon:\t{anon} kB\nPss_File:\t0 kB\nPss_Shmem:\t{} kB\n\
         Shared_Clean:\t0 kB\nShared_Dirty:\t{} kB\nPrivate_Clean:\t0 kB\nPrivate_Dirty:\t{anon} kB\nReferenced:\t{} kB\nAnonymous:\t{anon} kB\nSwap:\t0 kB\nSwapPss:\t0 kB\nLocked:\t0 kB\n",
        rss * PAGE_KB,
        rss * PAGE_KB,
        shared * PAGE_KB,
        shared * PAGE_KB,
        rss * PAGE_KB
    )
}

/// The limits as proc_pid_limits(5) lays them out, in the order of their
/// numbers. The size of core files is not kept with the files and has no line.
fn limits(task: &Task, table: &Table) -> String {
    const NAMES: [(&str, &str); 16] = [
        ("cpu time", "seconds"), ("file size", "bytes"), ("data size", "bytes"), ("stack size", "bytes"), ("", ""), ("resident set", "bytes"),
        ("processes", "processes"), ("open files", "files"), ("locked memory", "bytes"), ("address space", "bytes"), ("file locks", "locks"),
        ("pending signals", "signals"), ("msgqueue size", "bytes"), ("nice priority", ""), ("realtime priority", ""), ("realtime timeout", "us"),
    ];
    let text = |v: u64| if v == u64::MAX { String::from("unlimited") } else { v.to_string() };
    let mut s = format!("{:<25} {:<20} {:<20} {:<10}\n", "Limit", "Soft Limit", "Hard Limit", "Units");
    for (i, (name, unit)) in NAMES.iter().enumerate().filter(|(_, n)| !n.0.is_empty()) {
        let [soft, hard] = match i {
            3 => [task.stack_size(); 2],
            7 => table.nofile,
            _ => table.limits[i],
        };
        let _ = writeln!(s, "{:<25} {:<20} {:<20} {:<10}", format!("Max {name}"), text(soft), text(hard), unit);
    }
    s
}

fn thread_name(pid: u32, tid: u32) -> Option<String> {
    if tid == pid {
        return crate::process::list().into_iter().find(|p| p.pid == pid).map(|p| p.name.chars().take(15).collect());
    }
    (super::threads::group_of(tid) == Some(pid)).then(|| super::threads::name(tid)).flatten()
}

pub(super) fn open(task: &Task, table: &mut Table, path: &str, rest: &str, flags: u64) -> Option<i64> {
    let pid = crate::process::current();
    let writes = flags & (O_ACCMODE | O_CREAT) != 0;
    let file = |data: String| Open { path: path.to_string(), data: data.into_bytes(), offset: 0, dir: None };
    let dir = |names: Vec<String>| Open { path: path.to_string(), data: Vec::new(), offset: 0, dir: Some(names.into_iter().map(|n| (n, false)).collect()) };
    let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
    let o = match parts.as_slice() {
        ["statm"] => {
            let m = task.statm();
            file(format!("{} {} {} {} {} {} {}\n", m[0], m[1], m[2], m[3], m[4], m[5], m[6]))
        }
        ["status"] => file(status(task, pid)),
        ["limits"] => file(limits(task, table)),
        ["cmdline"] => Open { path: path.to_string(), data: task.cmdline(), offset: 0, dir: None },
        ["smaps_rollup"] => file(rollup(task)),
        ["fd"] => {
            if writes {
                return Some(EACCES);
            }
            let fd = install(table, dir(Vec::new()), flags);
            if let Some(d) = (fd >= 0).then(|| table.desc(fd as u64)).flatten()
                && let Desc::Proc(o) = &mut *d.borrow_mut()
            {
                o.dir = Some(table.open_fds().into_iter().map(|n| (n.to_string(), false)).collect());
            }
            return Some(fd);
        }
        ["task"] => dir(super::threads::of(pid).into_iter().map(|t| t.to_string()).collect()),
        ["task", tid] => {
            let tid: u32 = tid.parse().ok()?;
            thread_name(pid, tid)?;
            dir(["comm", "stat", "status"].iter().map(|s| s.to_string()).collect())
        }
        ["task", tid, "comm"] => {
            let tid: u32 = tid.parse().ok()?;
            let name = thread_name(pid, tid)?;
            if writes {
                return Some(install(table, Open { path: path.to_string(), data: Vec::new(), offset: 0, dir: None }, flags));
            }
            file(format!("{name}\n"))
        }
        ["task", tid, "status"] => {
            let tid: u32 = tid.parse().ok()?;
            thread_name(pid, tid)?;
            file(status(task, pid).replacen(&format!("Pid:\t{pid}\n"), &format!("Pid:\t{tid}\n"), 1))
        }
        _ => return None,
    };
    if writes {
        return Some(EACCES);
    }
    if flags & O_DIRECTORY != 0 && o.dir.is_none() {
        return Some(ENOTDIR);
    }
    Some(install(table, o, flags))
}

pub(super) fn write(o: &Open, data: &[u8]) -> Option<i64> {
    let rest = o.path.strip_prefix("/proc/")?;
    let mut parts = rest.split('/');
    let pid: u32 = parts.next()?.parse().ok()?;
    let ["task", tid, "comm"] = [parts.next()?, parts.next()?, parts.next()?] else { return None };
    let tid: u32 = tid.parse().ok()?;
    let name = String::from_utf8_lossy(data);
    let name = name.trim_end_matches('\n');
    if tid == pid {
        crate::process::rename(pid, name);
        return Some(data.len() as i64);
    }
    Some(if super::threads::rename(tid, name) { data.len() as i64 } else { ENOENT })
}
