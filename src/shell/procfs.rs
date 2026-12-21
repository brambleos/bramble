use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt::Write;

use crate::process::{self, Kind, Process};
use crate::sync::SpinLock;
use crate::syscall::{EINVAL, EPERM, ESRCH};
use crate::{accounts, cpu, heap, net, smp, timer, vfs};

pub struct Open {
    pub path: String,
    pub data: Vec<u8>,
    pub offset: usize,
    pub dir: Option<Vec<(String, bool)>>,
}

pub struct Signal {
    pub from: String,
    pub pid: u32,
    pub force: bool,
}

static SIGNALS: SpinLock<Vec<Signal>> = SpinLock::new(Vec::new());

const FILES: [&str; 9] = ["cpuinfo", "kmsg", "loadavg", "meminfo", "mounts", "stat", "swaps", "uptime", "version"];
const PER: [&str; 7] = ["cmdline", "comm", "exe", "maps", "schedstat", "stat", "status"];
const NET: [&str; 3] = ["dev", "if_inet", "if_inet6"];
const THERMAL: &str = "/sys/class/thermal/thermal_zone0/temp";
const BRAMBLE: [&str; 8] = ["desktop", "gpu3d", "kmsg", "network", "report", "sessions", "speed", "sysinfo"];

pub fn is_proc(path: &str) -> bool {
    (path == "/proc" || path.starts_with("/proc/")) && path != "/proc/self" && !path.starts_with("/proc/self/")
}

pub fn open(path: &str) -> Option<Open> {
    let rest = path.strip_prefix("/proc")?.trim_matches('/');
    let parts: Vec<&str> = if rest.is_empty() { Vec::new() } else { rest.split('/').collect() };
    let dir = |v: Vec<(String, bool)>| Open { path: path.to_string(), data: Vec::new(), offset: 0, dir: Some(v) };
    let file = |s: String| Open { path: path.to_string(), data: s.into_bytes(), offset: 0, dir: None };
    let names = |v: &[&str]| v.iter().map(|f| (f.to_string(), false)).collect::<Vec<_>>();
    Some(match parts.as_slice() {
        [] => {
            let mut v = names(&FILES);
            v.push((String::from("net"), true));
            v.push((String::from("bramble"), true));
            v.extend(process::list().iter().map(|p| (p.pid.to_string(), true)));
            dir(v)
        }
        ["net"] => dir(names(&NET)),
        ["net", "dev"] => file(net_dev()),
        ["net", "if_inet"] => file(if_inet()),
        ["net", "if_inet6"] => file(if_inet6()),
        ["bramble"] => dir(names(&BRAMBLE)),
        ["bramble", "desktop"] => file(desktop()),
        ["bramble", "gpu3d"] => file(super::unavail::v3d_text()),
        ["bramble", "network"] => file(crate::netfs::proc_network()),
        ["bramble", "sysinfo"] => file(super::unavail::sysinfo_text()),
        ["bramble", "report"] => file(super::unavail::report_text()),
        ["bramble", "sessions"] => file(super::service::sessions()),
        ["bramble", "speed"] => file(super::speed::proc_text()),
        ["bramble", "kmsg"] => file(kernel_records()),
        [name] if FILES.contains(name) => file(top(name)),
        [pid, rest @ ..] => {
            let pid: u32 = pid.parse().ok()?;
            let p = process::list().into_iter().find(|p| p.pid == pid)?;
            match rest {
                [] => dir(names(&PER)),
                [f] if PER.contains(f) => file(per(&p, f)),
                ["auxv"] => Open { path: path.to_string(), data: super::group::auxv(pid)?, offset: 0, dir: None },
                // A debugger looks at its program through one of the threads. They share
                // everything these files show, so each answers for the process.
                ["task"] => dir(super::threads::of(pid).into_iter().map(|t| (t.to_string(), true)).collect()),
                ["task", tid, of @ ..] => {
                    let tid: u32 = tid.parse().ok()?;
                    if tid != pid && super::threads::group_of(tid) != Some(pid) {
                        return None;
                    }
                    match of {
                        [] => dir(names(&PER)),
                        [f] if PER.contains(f) => file(per(&p, f)),
                        _ => return None,
                    }
                }
                _ => return None,
            }
        }
    })
}

pub fn text(path: &str, data: Vec<u8>) -> Open {
    Open { path: path.to_string(), data, offset: 0, dir: None }
}

pub fn sys(path: &str) -> Option<Open> {
    if path == THERMAL {
        return super::unavail::temperature().map(|t| text(path, alloc::format!("{t}\n").into_bytes()));
    }
    let rest = path.strip_prefix("/sys/devices/system/cpu/")?;
    matches!(rest, "online" | "possible" | "present").then(|| text(path, alloc::format!("0-{}\n", smp::online().max(1) - 1).into_bytes()))
}

pub fn sys_missing(path: &str) -> bool {
    (path == "/sys" || path.starts_with("/sys/")) && sys(path).is_none()
}

pub fn read(o: &mut Open, max: usize) -> Vec<u8> {
    let out = read_at(o, o.offset, max).to_vec();
    o.offset += out.len();
    out
}

/// What stands from `at` on, at most `max` bytes. A program may move past the end with lseek(2):
/// there is nothing there.
pub fn read_at(o: &Open, at: usize, max: usize) -> &[u8] {
    let rest = o.data.get(at..).unwrap_or(&[]);
    &rest[..max.min(rest.len())]
}

pub fn signal(from: &str, uid: u32, ruid: u32, pid: i64, sig: i64) -> i64 {
    if pid <= 0 || pid > u32::MAX as i64 {
        return EPERM;
    }
    let Some(p) = process::list().into_iter().find(|p| p.pid == pid as u32) else { return ESRCH };
    if p.kind != Kind::Window {
        return EPERM;
    }
    // The one rule for signalling rights, shared with kill(2), pkill and killall:
    // the kernel is never signalled, a user without root reaches only their own.
    if let Err(e) = process::may_signal(uid, ruid, &p) {
        return e as i64;
    }
    let force = match sig {
        0 => return 0,
        9 => true,
        1 | 2 | 15 => false,
        _ => return EINVAL,
    };
    if !p.zombie {
        SIGNALS.lock().push(Signal { from: from.to_string(), pid: p.pid, force });
    }
    0
}

pub fn take_signals() -> Vec<Signal> {
    core::mem::take(&mut *SIGNALS.lock())
}

fn desktop() -> String {
    use crate::prefs;
    let p = prefs::get();
    let now = crate::clock::now();
    alloc::format!(
        "dark={}\nstyle={}\nwallpaper={}\naccent={:06x}\ntz_minutes={}\ntz_name={}\ntz_abbr={}\nclock_24h={}\nlayout={}\nscale={}\n",
        u8::from(prefs::wants_dark(&p, now)),
        p.style.id(),
        prefs::wallpaper_text(&p),
        bramble_draw::theme::accent() & 0xFF_FFFF,
        crate::tz::offset(now) / 60,
        crate::tz::name(),
        crate::tz::abbr(now),
        u8::from(p.clock_24h),
        super::unavail::layout(),
        p.scale
    )
}

fn hz(ticks: u64) -> u64 {
    timer::ticks_to_us(ticks) / 10_000
}

fn two(v: u64) -> String {
    alloc::format!("{}.{:02}", v / 100, v % 100)
}

fn esc(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            ' ' => out.push_str("\\040"),
            '\t' => out.push_str("\\011"),
            '\n' => out.push_str("\\012"),
            '\\' => out.push_str("\\134"),
            ',' => out.push_str("\\054"),
            c => out.push(c),
        }
    }
    out
}

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Kernel => "Kernel",
        Kind::Shell => "Shell",
        Kind::App => "Program",
        Kind::Window => "App",
    }
}

fn state_name(c: char) -> &'static str {
    match c {
        'R' => "R (running)",
        'T' => "T (stopped)",
        'Z' => "Z (zombie)",
        _ => "S (sleeping)",
    }
}

fn kernel_records() -> String {
    let (first, text) = crate::console::kernel_lines();
    let mut s = String::with_capacity(text.len() + text.len() / 8);
    let us = crate::console::kernel_uptime_us();
    let _ = writeln!(s, "now\t{}.{:06}", us / 1_000_000, us % 1_000_000);
    for (i, line) in String::from_utf8_lossy(&text).lines().enumerate() {
        let _ = writeln!(s, "{}\t{line}", first + i as u64);
    }
    s
}

fn top(name: &str) -> String {
    let mut s = String::new();
    let up = process::since_boot();
    let busy = process::busy_cores();
    match name {
        "kmsg" => s.push_str(&String::from_utf8_lossy(&crate::console::log_text())),
        "uptime" => {
            let idle: u64 = busy.iter().map(|&b| hz(up.saturating_sub(b))).sum();
            let _ = writeln!(s, "{} {}", two(hz(up)), two(idle));
        }
        "loadavg" => {
            let l = process::load();
            let list = process::list();
            let running = list.iter().filter(|p| p.kind != Kind::Kernel && p.state() == 'R').count();
            let last = list.iter().map(|p| p.pid).max().unwrap_or(0);
            let _ = writeln!(s, "{} {} {} {running}/{} {last}", two(l[0]), two(l[1]), two(l[2]), list.len());
        }
        "meminfo" => {
            let (_, total) = process::machine();
            let (heap_used, heap_size) = heap::usage();
            let (_, pool) = crate::dma::usage();
            let files = vfs::with(|fs| fs.usage().0).unwrap_or(0) as u64 + crate::task::cache_bytes();
            let kernel = crate::mmu::kernel_size();
            let used = (total.saturating_sub(heap_size as u64) + heap_used as u64).saturating_sub(files).min(total);
            let free = total.saturating_sub(used + files);
            let (swap_total, swap_free) = crate::swap::totals();
            for (k, v) in [
                ("MemTotal", total),
                ("MemFree", free),
                ("MemAvailable", free + files),
                ("Buffers", 0),
                ("Cached", files),
                ("SwapCached", crate::task::swap_cached()),
                ("Active", used),
                ("Inactive", files),
                ("SwapTotal", swap_total),
                ("SwapFree", swap_free),
                ("Dirty", 0),
                ("Shmem", 0),
                ("KernelImage", kernel),
                ("KernelHeap", heap_size as u64),
                ("DmaPool", pool as u64),
            ] {
                let _ = writeln!(s, "{:<16}{:>9} kB", alloc::format!("{k}:"), v / 1024);
            }
        }
        "stat" => {
            let list = process::list();
            let system: u64 = list.iter().filter(|p| p.kind == Kind::Kernel).map(|p| p.cpu).sum();
            let all: u64 = busy.iter().sum();
            let idle = (up * busy.len() as u64).saturating_sub(all);
            let _ = writeln!(s, "cpu  {} 0 {} {} 0 0 0 0 0 0", hz(all.saturating_sub(system)), hz(system), hz(idle));
            for (i, &b) in busy.iter().enumerate() {
                let sys = if i == 0 { system.min(b) } else { 0 };
                let _ = writeln!(s, "cpu{i} {} 0 {} {} 0 0 0 0 0 0", hz(b - sys), hz(sys), hz(up.saturating_sub(b)));
            }
            let running = list.iter().filter(|p| p.kind != Kind::Kernel && p.state() == 'R').count();
            let _ = writeln!(s, "processes {}", list.iter().map(|p| p.pid).max().unwrap_or(0));
            let _ = writeln!(s, "procs_running {running}\nprocs_blocked 0");
        }
        "cpuinfo" => {
            for i in 0..smp::online() {
                let _ = writeln!(s, "processor\t: {i}\nmodel name\t: {}\n", cpu::model());
            }
            let _ = writeln!(s, "Model\t\t: {}", process::machine().0);
        }
        "swaps" => s.push_str(&crate::swap::proc_swaps()),
        "mounts" => {
            for v in vfs::with(|fs| fs.volumes()).unwrap_or_default() {
                let source = if v.device.is_empty() { "none" } else { &v.device };
                let mode = if v.read_only { "ro" } else { "rw" };
                let _ = writeln!(s, "{} {} {} {mode},label={} 0 0", esc(source), esc(&v.path), esc(&v.kind.to_lowercase()), esc(&v.name));
            }
        }
        _ => {
            let _ = writeln!(s, "Bramble version {} (aarch64)", env!("CARGO_PKG_VERSION"));
        }
    }
    s
}

fn net_dev() -> String {
    let mut s = String::from("Inter-|   Receive                                                |  Transmit\n face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n");
    for i in net::interfaces() {
        let t = &i.stats;
        let _ = writeln!(s, "{:>6}: {} {} 0 {} 0 0 0 0 {} {} 0 0 0 0 0 0", i.name, t.rx_bytes, t.rx_packets, t.dropped, t.tx_bytes, t.tx_packets);
    }
    s
}

fn if_inet() -> String {
    let mut s = String::new();
    for i in net::interfaces() {
        if let Some((ip, n)) = i.addr {
            let _ = writeln!(s, "{} {}.{}.{}.{}/{n}", i.name, ip[0], ip[1], ip[2], ip[3]);
        }
    }
    s
}

fn if_inet6() -> String {
    let mut s = String::new();
    for i in net::interfaces() {
        for a in &i.addrs6 {
            let hex: String = a.ip.iter().map(|b| alloc::format!("{b:02x}")).collect();
            let scope = match net::ipv6::scope_name(&a.ip) {
                "link" => 0x20,
                "site" => 0x40,
                "host" => 0x10,
                _ => 0,
            };
            let flags = match a.state {
                net::ipv6::State::Tentative => 0x40,
                net::ipv6::State::Deprecated => 0x20,
                net::ipv6::State::Duplicate => 0x48,
                net::ipv6::State::Preferred => 0,
            } | if a.auto { 0 } else { 0x80 };
            let _ = writeln!(s, "{hex} {:02x} {:02x} {scope:02x} {flags:02x} {:>8}", i.index, a.prefix, i.name);
        }
    }
    s
}

pub fn status_of(pid: u32) -> String {
    process::list().into_iter().find(|p| p.pid == pid).map_or_else(String::new, |p| per(&p, "status"))
}

fn per(p: &Process, f: &str) -> String {
    let mut s = String::new();
    let (utime, stime) = if p.kind == Kind::Kernel { (0, hz(p.cpu)) } else { (hz(p.cpu), 0) };
    match f {
        "cmdline" => {
            // The argument vector as the kernel keeps it, NUL between the arguments and a
            // NUL after the last one, so `cat` prints the vector verbatim. A process that
            // never ran a program (the kernel) has an empty file.
            if !p.args.is_empty() {
                s.push_str(&String::from_utf8_lossy(&p.args));
                s.push('\0');
            }
        }
        "comm" => {
            let _ = writeln!(s, "{}", p.name.chars().take(15).collect::<String>());
        }
        "schedstat" => {
            let _ = writeln!(s, "{} 0 0", timer::ticks_to_us(p.cpu) * 1000);
        }
        "exe" | "maps" => {}
        "stat" => {
            let start = hz(p.started.saturating_sub(process::boot()));
            let core = p.core.unwrap_or(0);
            let _ = writeln!(
                s,
                "{} ({}) {} {} {} {} 0 -1 0 0 0 0 0 {utime} {stime} 0 0 20 0 1 0 {start} {} {} 0 0 0 0 0 0 0 0 0 0 0 0 0 17 {core} 0 0 0 0 0",
                p.pid,
                p.name,
                p.state(),
                p.ppid,
                p.pgid,
                p.sid,
                p.mem,
                p.mem / 4096
            );
        }
        _ => {
            let user = accounts::name_for(p.uid);
            let _ = write!(
                s,
                "Name:\t{}\nState:\t{}\nTgid:\t{}\nPid:\t{}\nPPid:\t{}\nUid:\t{u}\t{u}\t{u}\t{u}\nVmRSS:\t{} kB\nThreads:\t1\nKind:\t{}\nUser:\t{user}\n",
                p.name,
                state_name(p.state()),
                p.pid,
                p.pid,
                p.ppid,
                p.mem / 1024,
                kind_name(p.kind),
                u = p.uid
            );
            s.push_str(&super::seccomp::status(p.pid));
        }
    }
    s
}
