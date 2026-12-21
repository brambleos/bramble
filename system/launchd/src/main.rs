mod enabled;
mod job;
mod order;
mod seats;
mod syslog;

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, PipeWriter, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use job::{Capture, Domain, Job, KeepAlive, Spec};
use launchd::plist::{self, Value};
use launchd::{CONTROL, SYSLOG, clock, kmsg, sys};
use syslog::SystemLog;

const DAEMONS: [&str; 3] = ["/System/Library/LaunchDaemons", "/Library/LaunchDaemons", "/usr/Library/LaunchDaemons"];
const AGENTS: [&str; 2] = ["/System/Library/LaunchAgents", "/Library/LaunchAgents"];
const OVERRIDES: &str = "Library/Preferences/com.bramble.launchd";
const SESSIONS: &str = "/proc/bramble/sessions";
const KMSG: &str = "/proc/kmsg";
const REQUEST_MAX: usize = 64 << 10;
const CONN_LIMIT: Duration = Duration::from_secs(10);
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(40);
const LONGEST_WAIT: Duration = Duration::from_secs(30);
const FAILURE_WINDOW: Duration = Duration::from_secs(60);
const CALENDAR_CHECK: Duration = Duration::from_secs(5);
const LINE_MAX: usize = 2048;
const DEFAULT_PATH: &str = "/bin:/usr/bin";
const OLD_SSH: &str = "/root/.dropbear/start-at-boot";
const SSH_PORT: &str = "/root/.dropbear/port";
const SSH_LABEL: &str = "com.bramble.sshd";
const KMSG_POLL: Duration = Duration::from_secs(2);

static PENDING: AtomicU64 = AtomicU64::new(0);
static WAKE_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(sig: i32) {
    PENDING.fetch_or(1 << sig, Ordering::SeqCst);
    let fd = WAKE_FD.load(Ordering::SeqCst);
    if fd >= 0 {
        let b = 0u8;
        unsafe { sys::write(fd, &b as *const u8 as *const _, 1) };
    }
}

struct Conn {
    stream: UnixStream,
    uid: u32,
    input: Vec<u8>,
    output: Vec<u8>,
    sent: usize,
    answered: bool,
    since: Instant,
}

struct Known {
    domain: Domain,
    label: String,
    /// The file it was read from: a job whose file is gone is not known any more.
    path: String,
}

struct Launchd {
    pid: i32,
    jobs: Vec<Job>,
    captures: Vec<Capture>,
    log: SystemLog,
    control: UnixListener,
    syslog: Option<UnixDatagram>,
    conns: Vec<Conn>,
    wake: std::io::PipeReader,
    _wake_writer: PipeWriter,
    sessions: BTreeSet<u32>,
    desktops: BTreeSet<u32>,
    known: Vec<Known>,
    shutdown: Option<Instant>,
    offset: i64,
    origin: Instant,
    zone: bramble_tz::Cache,
    kernel: Option<kmsg::Follow>,
    kernel_at: Instant,
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().skip(1).any(|a| a == "-h" || a == "--help") {
        println!("launchd is started by the system at boot; use launchctl to talk to it");
        return;
    }
    if unsafe { sys::getuid() } != 0 {
        eprintln!("launchd: only the system starts launchd; use launchctl to talk to it");
        std::process::exit(1);
    }
    if UnixStream::connect(CONTROL).is_ok() {
        eprintln!("launchd: already running");
        std::process::exit(1);
    }
    unsafe {
        sys::umask(0o022);
        sys::setsid();
    }
    let mut d = match Launchd::new() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("launchd: {e}");
            std::process::exit(1);
        }
    };
    d.boot();
    d.run();
    d.finish();
}

fn bit(sig: i32) -> u64 {
    1 << sig
}

fn read_text(path: &str) -> Option<String> {
    fs::read_to_string(path).ok()
}

impl Launchd {
    fn new() -> Result<Launchd, String> {
        for dir in ["/var", "/var/run", "/var/log", "/Library", "/Library/LaunchDaemons", "/Library/LaunchAgents"] {
            if fs::metadata(dir).is_err() {
                fs::create_dir(dir).map_err(|e| format!("cannot create {dir}: {e}"))?;
                let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
            }
        }
        let (reader, writer) = std::io::pipe().map_err(|e| format!("cannot make a pipe: {e}"))?;
        sys::nonblocking(reader.as_raw_fd());
        sys::nonblocking(writer.as_raw_fd());
        WAKE_FD.store(writer.as_raw_fd(), Ordering::SeqCst);
        for sig in [sys::SIGCHLD, sys::SIGTERM, sys::SIGUSR1, sys::SIGHUP] {
            unsafe { sys::signal(sig, on_signal as *const () as usize) };
        }
        unsafe { sys::signal(sys::SIGINT, 1) };
        let _ = fs::remove_file(CONTROL);
        let control = UnixListener::bind(CONTROL).map_err(|e| format!("cannot listen on {CONTROL}: {e}"))?;
        control.set_nonblocking(true).map_err(|e| format!("cannot set up {CONTROL}: {e}"))?;
        let _ = fs::set_permissions(CONTROL, fs::Permissions::from_mode(0o666));
        let mut log = SystemLog::open();
        let pid = unsafe { sys::getpid() };
        let _ = fs::remove_file(SYSLOG);
        let syslog = match UnixDatagram::bind(SYSLOG) {
            Ok(s) => {
                let _ = s.set_nonblocking(true);
                let _ = fs::set_permissions(SYSLOG, fs::Permissions::from_mode(0o666));
                Some(s)
            }
            Err(e) => {
                log.line("launchd", pid, &format!("cannot receive syslog messages on {SYSLOG}: {e}"));
                None
            }
        };
        let origin = Instant::now();
        Ok(Launchd {
            pid,
            jobs: Vec::new(),
            captures: Vec::new(),
            log,
            control,
            syslog,
            conns: Vec::new(),
            wake: reader,
            _wake_writer: writer,
            sessions: BTreeSet::new(),
            desktops: BTreeSet::new(),
            known: Vec::new(),
            shutdown: None,
            offset: clock::now(),
            origin,
            zone: bramble_tz::Cache::new(),
            kernel: None,
            kernel_at: Instant::now(),
        })
    }

    fn carry_old_ssh(&mut self) {
        let Some(text) = read_text(OLD_SSH) else { return };
        let port = text.trim().parse::<u16>().ok().filter(|&p| p > 0).unwrap_or(22);
        if fs::write(SSH_PORT, format!("{port}\n")).is_err() {
            self.note(&format!("cannot carry over the SSH setting: cannot write {SSH_PORT}"));
            return;
        }
        let _ = fs::set_permissions(SSH_PORT, fs::Permissions::from_mode(0o600));
        match self.set_override(Domain::System, SSH_LABEL, false) {
            Ok(()) => {
                let _ = fs::remove_file(OLD_SSH);
                self.note(&format!("SSH starts at boot on port {port}, as set before"));
            }
            Err(e) => self.note(&format!("cannot carry over the SSH setting: {e}")),
        }
    }

    fn note(&mut self, text: &str) {
        let pid = self.pid;
        self.log.line("launchd", pid, text);
    }

    fn note_job(&mut self, label: &str, pid: Option<i32>, text: &str) {
        let who = match pid {
            Some(p) => format!("({label}[{p}])"),
            None => format!("({label})"),
        };
        self.note(&format!("{who} {text}"));
    }

    fn boot(&mut self) {
        if read_text(kmsg::PATH).is_some() {
            self.kernel = Some(kmsg::Follow::default());
            self.follow_kernel();
        } else if let Some(k) = read_text(KMSG) {
            for line in k.lines().take_while(|l| !l.contains("login:")).filter(|l| !l.trim().is_empty()) {
                self.log.line("kernel", 0, line);
            }
        }
        self.note("launchd started");
        self.carry_old_ssh();
        self.load_dirs(Domain::System, &DAEMONS.iter().map(|d| d.to_string()).collect::<Vec<_>>());
        self.refresh_sessions();
        self.log.flush();
    }

    fn follow_kernel(&mut self) {
        self.kernel_at = Instant::now() + KMSG_POLL;
        let Some(follow) = self.kernel.as_mut() else { return };
        let Some(text) = read_text(kmsg::PATH) else { return };
        let entries = follow.step(&text);
        if entries.is_empty() {
            return;
        }
        let now = kmsg::now_us(&text);
        let wall = clock::now();
        for e in entries {
            let ago = now.map_or(0, |n| n.saturating_sub(e.at_us) / 1_000_000) as i64;
            self.log.set_time(wall - ago);
            self.log.line("kernel", 0, &e.text);
        }
        self.log.set_time(wall);
    }

    fn run(&mut self) {
        loop {
            self.log.set_time(clock::now());
            if Instant::now() >= self.kernel_at {
                self.follow_kernel();
            }
            let sigs = PENDING.swap(0, Ordering::SeqCst);
            if sigs & bit(sys::SIGTERM) != 0 && self.shutdown.is_none() {
                self.begin_shutdown();
            }
            if sigs & bit(sys::SIGUSR1) != 0 {
                self.refresh_sessions();
            }
            if sigs & bit(sys::SIGHUP) != 0 && self.shutdown.is_none() {
                self.note("rescanning the launch daemon folders");
                self.load_dirs(Domain::System, &DAEMONS.iter().map(|d| d.to_string()).collect::<Vec<_>>());
            }
            self.reap();
            self.read_captures(false);
            self.timers();
            if let Some(deadline) = self.shutdown {
                let running = self.jobs.iter().filter(|j| j.pid.is_some()).count();
                if running == 0 {
                    break;
                }
                if Instant::now() >= deadline {
                    for j in self.jobs.iter().filter(|j| j.pid.is_some()) {
                        let pid = j.pid.unwrap();
                        unsafe {
                            sys::kill(-pid, sys::SIGKILL);
                            sys::kill(pid, sys::SIGKILL);
                        }
                    }
                    std::thread::sleep(Duration::from_millis(100));
                    self.reap();
                    break;
                }
                self.shutdown_wave();
            }
            self.log.flush();
            self.wait();
        }
    }

    fn finish(&mut self) {
        self.follow_kernel();
        self.log.set_time(clock::now());
        let left = self.jobs.iter().filter(|j| j.pid.is_some()).count();
        self.read_captures(true);
        if left > 0 {
            self.note(&format!("{left} job(s) did not stop in time and were killed"));
        }
        self.note("all jobs stopped; launchd exiting");
        self.log.flush();
        let _ = fs::remove_file(CONTROL);
        let _ = fs::remove_file(SYSLOG);
    }

    fn begin_shutdown(&mut self) {
        let running = self.jobs.iter().filter(|j| j.pid.is_some()).count();
        self.note(&format!("shutting down; stopping {running} running job(s), each after the jobs that depend on it"));
        let deadline = Instant::now() + SHUTDOWN_LIMIT;
        self.shutdown = Some(deadline);
        for j in &mut self.jobs {
            j.respawn_at = None;
        }
        self.shutdown_wave();
    }

    fn wait(&mut self) {
        let now = Instant::now();
        let mut until = now + LONGEST_WAIT;
        let wall = clock::now();
        for j in &self.jobs {
            for t in [j.respawn_at, j.kill_at, j.next_interval].into_iter().flatten() {
                until = until.min(t);
            }
            if let Some(c) = j.next_calendar {
                until = until.min(now + Duration::from_secs((c - wall).clamp(0, CALENDAR_CHECK.as_secs() as i64) as u64));
            }
        }
        if let Some(s) = self.shutdown {
            until = until.min(s).min(now + Duration::from_millis(100));
        }
        if self.kernel.is_some() {
            until = until.min(self.kernel_at);
        }
        if self.jobs.iter().any(|j| j.window && j.pid.is_some()) {
            until = until.min(now + seats::WINDOW_POLL);
        }
        for c in &self.conns {
            until = until.min(c.since + CONN_LIMIT);
        }
        let timeout = until.saturating_duration_since(now);
        let mut fds = vec![sys::PollFd { fd: self.wake.as_raw_fd(), events: sys::POLLIN, revents: 0 }, sys::PollFd { fd: self.control.as_raw_fd(), events: sys::POLLIN, revents: 0 }];
        if let Some(s) = &self.syslog {
            fds.push(sys::PollFd { fd: s.as_raw_fd(), events: sys::POLLIN, revents: 0 });
        }
        for c in &self.captures {
            fds.push(sys::PollFd { fd: c.reader.as_raw_fd(), events: sys::POLLIN, revents: 0 });
        }
        for c in &self.conns {
            let events = if c.answered { sys::POLLOUT } else { sys::POLLIN };
            fds.push(sys::PollFd { fd: c.stream.as_raw_fd(), events, revents: 0 });
        }
        let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        let ms = if timeout > Duration::ZERO && ms == 0 { 1 } else { ms };
        let n = unsafe { sys::poll(fds.as_mut_ptr(), fds.len() as u64, ms) };
        self.log.set_time(clock::now());
        let mut buf = [0u8; 64];
        while matches!((&self.wake).read(&mut buf), Ok(n) if n > 0) {}
        if n > 0 {
            self.accept();
            self.read_syslog();
        }
        self.serve();
    }

    fn load_dirs(&mut self, domain: Domain, dirs: &[String]) {
        self.known.retain(|k| k.domain != domain || fs::metadata(&k.path).is_ok());
        let mut found: Vec<(String, Spec)> = Vec::new();
        for dir in dirs {
            let Ok(entries) = fs::read_dir(dir) else { continue };
            let mut paths: Vec<String> = entries.flatten().map(|e| e.path().to_string_lossy().into_owned()).filter(|p| p.ends_with(".plist")).collect();
            paths.sort();
            for path in paths {
                let spec = match self.read_spec(&path, domain) {
                    Ok(s) => s,
                    Err(e) => {
                        self.note(&format!("{path}: {e}"));
                        continue;
                    }
                };
                if self.find(domain, &spec.label).is_some() || found.iter().any(|(_, s)| s.label == spec.label) {
                    if self.jobs.iter().any(|j| j.domain == domain && j.spec.label == spec.label && j.path != path) || found.iter().any(|(p, s)| s.label == spec.label && p != &path) {
                        self.note(&format!("{path}: {} is already loaded from another file", spec.label));
                    }
                    continue;
                }
                if self.disabled(domain, &spec) {
                    if !self.known.iter().any(|k| k.domain == domain && k.label == spec.label) {
                        self.known.push(Known { domain, label: spec.label.clone(), path: path.clone() });
                    }
                    continue;
                }
                found.push((path, spec));
            }
        }
        for (path, spec) in order::start_order(found) {
            self.add(spec, domain, &path, false);
        }
    }

    fn read_spec(&self, path: &str, domain: Domain) -> Result<Spec, String> {
        let meta = fs::metadata(path).map_err(|e| e.to_string())?;
        if let Domain::User(uid) = domain
            && meta.uid() != uid
            && meta.uid() != 0
        {
            return Err(format!("owned by user {}, not by user {uid}", meta.uid()));
        }
        if meta.mode() & 0o022 != 0 {
            return Err(String::from("other users may change it; it must not be group or world writable"));
        }
        let bytes = fs::read(path).map_err(|e| e.to_string())?;
        let value = plist::parse(&bytes)?;
        let spec = Spec::from_plist(&value)?;
        if domain == Domain::System && sys::window_app(&spec.program) {
            return Err(format!("{} is an app with windows; put the job in a LaunchAgents folder so it opens on a user's desktop", spec.program));
        }
        Ok(spec)
    }

    fn overrides(&self, domain: Domain) -> Vec<(String, bool)> {
        let Some((path, ..)) = override_path(domain) else { return Vec::new() };
        let Ok(bytes) = fs::read(&path) else { return Vec::new() };
        match plist::parse(&bytes) {
            Ok(Value::Dict(items)) => items.into_iter().filter_map(|(k, v)| v.as_bool().map(|b| (k, b))).collect(),
            _ => Vec::new(),
        }
    }

    fn set_override(&mut self, domain: Domain, label: &str, disabled: bool) -> Result<(), String> {
        let mut items = self.overrides(domain);
        items.retain(|(k, _)| k != label);
        items.push((label.to_string(), disabled));
        items.sort();
        let value = Value::Dict(items.into_iter().map(|(k, b)| (k, Value::Bool(b))).collect());
        let (path, uid, gid) = override_path(domain).ok_or_else(|| format!("{} has no home folder to keep its settings in", domain.name()))?;
        let dir = path.rsplit_once('/').map_or("/", |(d, _)| d);
        make_dirs(dir, uid, gid).map_err(|e| format!("cannot create {dir}: {e}"))?;
        let tmp = format!("{path}.new");
        fs::write(&tmp, plist::write(&value)).map_err(|e| format!("cannot write {tmp}: {e}"))?;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644));
        let _ = std::os::unix::fs::chown(&tmp, Some(uid), Some(gid));
        fs::rename(&tmp, &path).map_err(|e| format!("cannot replace {path}: {e}"))
    }

    fn disabled(&self, domain: Domain, spec: &Spec) -> bool {
        self.overrides(domain).iter().find(|(k, _)| k == &spec.label).map_or(spec.disabled, |(_, b)| *b)
    }

    fn find(&self, domain: Domain, label: &str) -> Option<usize> {
        self.jobs.iter().position(|j| j.domain == domain && j.spec.label == label && !j.unload)
    }

    fn add(&mut self, spec: Spec, domain: Domain, path: &str, forced: bool) -> usize {
        self.known.retain(|k| !(k.domain == domain && k.label == spec.label));
        let mut job = Job::new(spec, domain, path, forced);
        job.window = domain != Domain::System && sys::window_app(&job.spec.program);
        let now = Instant::now();
        job.next_interval = job.spec.interval.map(|s| now + Duration::from_secs(s));
        job.next_calendar = next_calendar(&job.spec, clock::now(), self.zone.tz());
        let start = job.spec.starts_at_load();
        self.jobs.push(job);
        let i = self.jobs.len() - 1;
        if start {
            self.start(i);
        }
        i
    }

    fn remove_unloaded(&mut self) {
        self.jobs.retain(|j| !(j.unload && j.pid.is_none()));
    }

    fn start(&mut self, i: usize) {
        if self.jobs[i].pid.is_some() || self.shutdown.is_some() || !self.may_start(i) {
            return;
        }
        let now = Instant::now();
        self.jobs[i].respawn_at = None;
        self.jobs[i].started = Some(now);
        self.jobs[i].runs += 1;
        match self.spawn(i) {
            Ok((pid, out, err)) => {
                let label = self.jobs[i].spec.label.clone();
                self.jobs[i].pid = Some(pid);
                for reader in [out, err].into_iter().flatten() {
                    sys::nonblocking(reader.as_raw_fd());
                    self.captures.push(Capture { label: label.clone(), pid, reader, partial: Vec::new() });
                }
            }
            Err(e) => {
                let label = self.jobs[i].spec.label.clone();
                self.note_job(&label, None, &format!("Could not start the service: {e}"));
                self.jobs[i].last_exit = Some(78 << 8);
                self.after_exit(i, 78 << 8);
            }
        }
    }

    fn spawn(&mut self, i: usize) -> Result<(i32, Option<std::io::PipeReader>, Option<std::io::PipeReader>), String> {
        if self.jobs[i].window {
            return self.open_window_app(i).map(|pid| (pid, None, None));
        }
        let job = &self.jobs[i];
        let spec = job.spec.clone();
        let user = match job.domain {
            Domain::User(uid) => sys::user_by_uid(uid).ok_or_else(|| format!("user {uid} has no account"))?,
            Domain::System => match &spec.user {
                Some(name) => sys::user_by_name(name).ok_or_else(|| format!("UserName {name} has no account"))?,
                None => sys::user_by_uid(0).unwrap_or(sys::User { name: String::from("root"), uid: 0, gid: 0, home: String::from("/root"), shell: String::from("/bin/sh") }),
            },
        };
        let gid = match &spec.group {
            Some(g) => group_id(g).ok_or_else(|| format!("GroupName {g} is unknown"))?,
            None => user.gid,
        };
        let mut cmd = Command::new(&spec.program);
        if let Some(first) = spec.args.first() {
            cmd.arg0(first);
        }
        cmd.args(spec.args.iter().skip(1));
        cmd.env_clear();
        let defaults = [("PATH", DEFAULT_PATH), ("HOME", user.home.as_str()), ("USER", user.name.as_str()), ("LOGNAME", user.name.as_str()), ("SHELL", user.shell.as_str()), ("TMPDIR", "/tmp"), ("XPC_SERVICE_NAME", spec.label.as_str())];
        cmd.envs(defaults);
        cmd.envs(spec.env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        cmd.current_dir(spec.dir.as_deref().unwrap_or("/"));
        match &spec.stdin {
            Some(p) => cmd.stdin(File::open(p).map_err(|e| format!("StandardInPath {p}: {e}"))?),
            None => cmd.stdin(Stdio::null()),
        };
        let (uid, label) = (user.uid, spec.label.clone());
        let mut out_reader = None;
        let mut err_reader = None;
        let out_file = spec.stdout.as_deref().and_then(|p| self.open_output(&label, p, uid, gid));
        match &out_file {
            Some(f) => {
                cmd.stdout(f.try_clone().map_err(|e| e.to_string())?);
            }
            None => {
                let (r, w) = std::io::pipe().map_err(|e| e.to_string())?;
                cmd.stdout(w);
                out_reader = Some(r);
            }
        }
        if let Some(f) = out_file.as_ref().filter(|_| spec.stderr.is_some() && spec.stderr == spec.stdout) {
            cmd.stderr(f.try_clone().map_err(|e| e.to_string())?);
        } else {
            match spec.stderr.as_deref().and_then(|p| self.open_output(&label, p, uid, gid)) {
                Some(f) => {
                    cmd.stderr(f);
                }
                None => {
                    let (r, w) = std::io::pipe().map_err(|e| e.to_string())?;
                    cmd.stderr(w);
                    err_reader = Some(r);
                }
            }
        }
        if uid != 0 || gid != 0 {
            cmd.uid(uid).gid(gid);
        }
        cmd.process_group(0);
        if let Some(mask) = spec.umask {
            unsafe {
                cmd.pre_exec(move || {
                    sys::umask(mask);
                    Ok(())
                });
            }
        }
        let child = cmd.spawn().map_err(|e| format!("{}: {e}", spec.program))?;
        Ok((child.id() as i32, out_reader, err_reader))
    }

    fn open_output(&mut self, label: &str, path: &str, uid: u32, gid: u32) -> Option<File> {
        let fresh = fs::metadata(path).is_err();
        match OpenOptions::new().append(true).create(true).mode(0o644).open(path) {
            Ok(f) => {
                if fresh && (uid != 0 || gid != 0) {
                    let _ = std::os::unix::fs::chown(path, Some(uid), Some(gid));
                }
                Some(f)
            }
            Err(e) => {
                self.note_job(label, None, &format!("cannot open {path} ({e}); the output goes to the system log"));
                None
            }
        }
    }

    fn stop(&mut self, i: usize, sig: i32) {
        let Some(pid) = self.jobs[i].pid else { return };
        self.jobs[i].stopping = true;
        unsafe {
            if sys::kill(-pid, sig) != 0 {
                sys::kill(pid, sig);
            }
        }
        let mut limit = Duration::from_secs(self.jobs[i].spec.exit_timeout.max(1));
        if let Some(s) = self.shutdown {
            limit = limit.min(s.saturating_duration_since(Instant::now()));
        }
        if self.jobs[i].kill_at.is_none() {
            self.jobs[i].kill_at = Some(Instant::now() + limit);
        }
    }

    fn reap(&mut self) {
        loop {
            let mut status = 0;
            let pid = unsafe { sys::waitpid(-1, &mut status, sys::WNOHANG) };
            if pid <= 0 {
                break;
            }
            let Some(i) = self.jobs.iter().position(|j| j.pid == Some(pid)) else { continue };
            self.exited(i, pid, status);
        }
        self.poll_windows();
        self.remove_unloaded();
    }

    fn exited(&mut self, i: usize, pid: i32, status: i32) {
        self.read_captures(false);
        let label = self.jobs[i].spec.label.clone();
        let signal = status & 0x7f;
        let code = (status >> 8) & 0xff;
        if signal != 0 {
            self.note_job(&label, Some(pid), &format!("Service exited due to {}", sys::signal_name(signal)));
        } else if code != 0 {
            self.note_job(&label, Some(pid), &format!("Service exited with abnormal code: {code}"));
        }
        let job = &mut self.jobs[i];
        job.pid = None;
        job.kill_at = None;
        job.stopping = false;
        job.last_exit = Some(status);
        self.after_exit(i, status);
    }

    fn after_exit(&mut self, i: usize, status: i32) {
        let job = &mut self.jobs[i];
        if job.unload || self.shutdown.is_some() {
            return;
        }
        if job.restart {
            job.restart = false;
            self.start(i);
            return;
        }
        if !job.wants_restart(status) {
            return;
        }
        if status != 0
            && let Some(limit) = job.spec.restart_limit
        {
            let now = Instant::now();
            job.failures.retain(|t| now.duration_since(*t) < FAILURE_WINDOW);
            job.failures.push(now);
            if job.failures.len() as u64 >= limit {
                job.failures.clear();
                let label = job.spec.label.clone();
                self.note_job(&label, None, &format!("Service failed {limit} times within {} seconds; not starting it again.", FAILURE_WINDOW.as_secs()));
                return;
            }
        }
        let throttle = Duration::from_secs(job.spec.throttle.max(1));
        let ran = job.started.map_or(throttle, |s| s.elapsed());
        if ran >= throttle {
            self.start(i);
            return;
        }
        let wait = throttle - ran;
        job.respawn_at = Some(Instant::now() + wait);
        let label = job.spec.label.clone();
        self.note_job(&label, None, &format!("Service only ran for {} seconds. Pushing respawn out by {} seconds.", ran.as_secs(), wait.as_millis().div_ceil(1000)));
    }

    fn timers(&mut self) {
        let now = Instant::now();
        let wall = clock::now();
        let offset = wall - self.origin.elapsed().as_secs() as i64;
        let rezoned = self.zone.refresh();
        if rezoned {
            let name = self.zone.name().to_string();
            self.note(&format!("time zone is now {name}; working out calendar jobs again"));
        }
        let jumped = (offset - self.offset).abs() > 2 || rezoned;
        self.offset = offset;
        for i in 0..self.jobs.len() {
            if self.jobs[i].kill_at.is_some_and(|t| now >= t) {
                self.jobs[i].kill_at = None;
                if let Some(pid) = self.jobs[i].pid {
                    let label = self.jobs[i].spec.label.clone();
                    self.note_job(&label, Some(pid), "did not stop after SIGTERM; sending SIGKILL");
                    unsafe {
                        sys::kill(-pid, sys::SIGKILL);
                        sys::kill(pid, sys::SIGKILL);
                    }
                }
            }
            if self.shutdown.is_some() || self.jobs[i].unload {
                continue;
            }
            if self.jobs[i].respawn_at.is_some_and(|t| now >= t) {
                self.jobs[i].respawn_at = None;
                self.start(i);
            }
            if let (Some(at), Some(every)) = (self.jobs[i].next_interval, self.jobs[i].spec.interval)
                && now >= at
            {
                let step = Duration::from_secs(every);
                let mut next = at + step;
                while next <= now {
                    next += step;
                }
                self.jobs[i].next_interval = Some(next);
                self.start(i);
            }
            if jumped {
                self.jobs[i].next_calendar = next_calendar(&self.jobs[i].spec, wall, self.zone.tz());
            } else if let Some(at) = self.jobs[i].next_calendar
                && wall >= at
            {
                self.jobs[i].next_calendar = next_calendar(&self.jobs[i].spec, wall.max(at), self.zone.tz());
                self.start(i);
            }
        }
    }

    fn read_captures(&mut self, all: bool) {
        let mut k = 0;
        let mut buf = vec![0u8; 64 << 10];
        while k < self.captures.len() {
            let mut closed = false;
            loop {
                match self.captures[k].reader.read(&mut buf) {
                    Ok(0) => {
                        closed = true;
                        break;
                    }
                    Ok(n) => {
                        self.captures[k].partial.extend_from_slice(&buf[..n]);
                        self.flush_capture(k, false);
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => {
                        closed = true;
                        break;
                    }
                }
            }
            if closed || all {
                self.flush_capture(k, true);
                self.captures.remove(k);
            } else {
                k += 1;
            }
        }
    }

    fn flush_capture(&mut self, k: usize, end: bool) {
        let c = &mut self.captures[k];
        let mut lines = Vec::new();
        while let Some(at) = c.partial.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = c.partial.drain(..=at).collect();
            lines.push(line);
        }
        if c.partial.len() > LINE_MAX || (end && !c.partial.is_empty()) {
            lines.push(std::mem::take(&mut c.partial));
        }
        let (label, pid) = (c.label.clone(), c.pid);
        for line in lines {
            let text = String::from_utf8_lossy(&line);
            let text = text.trim_end_matches(['\n', '\r']);
            self.log.line(&label, pid, text);
        }
    }

    fn read_syslog(&mut self) {
        let Some(sock) = &self.syslog else { return };
        let mut buf = vec![0u8; 8192];
        let mut got = Vec::new();
        for _ in 0..256 {
            match sock.recv(&mut buf) {
                Ok(n) => got.push(buf[..n].to_vec()),
                Err(_) => break,
            }
        }
        for m in got {
            let (tag, pid, text) = syslog::parse(&m, self.log.now());
            self.log.line(&tag, pid, &text);
        }
    }

    fn accept(&mut self) {
        loop {
            match self.control.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(true);
                    let uid = sys::peer_uid(stream.as_raw_fd()).unwrap_or(u32::MAX);
                    self.conns.push(Conn { stream, uid, input: Vec::new(), output: Vec::new(), sent: 0, answered: false, since: Instant::now() });
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    }

    fn serve(&mut self) {
        let mut k = 0;
        while k < self.conns.len() {
            let mut drop_it = self.conns[k].since.elapsed() > CONN_LIMIT;
            if !self.conns[k].answered && !drop_it {
                let mut buf = [0u8; 4096];
                loop {
                    match self.conns[k].stream.read(&mut buf) {
                        Ok(0) => {
                            drop_it = true;
                            break;
                        }
                        Ok(n) => self.conns[k].input.extend_from_slice(&buf[..n]),
                        Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                    if self.conns[k].input.len() > REQUEST_MAX + 4 {
                        drop_it = true;
                        break;
                    }
                }
                let input = &self.conns[k].input;
                if input.len() >= 4 {
                    let want = u32::from_le_bytes(input[..4].try_into().unwrap()) as usize;
                    if want > REQUEST_MAX {
                        drop_it = true;
                    } else if input.len() >= 4 + want {
                        let body = String::from_utf8_lossy(&input[4..4 + want]).into_owned();
                        let args: Vec<String> = if body.is_empty() { Vec::new() } else { body.split('\0').map(String::from).collect() };
                        let uid = self.conns[k].uid;
                        let (status, text) = self.handle(uid, &args);
                        let c = &mut self.conns[k];
                        c.output = format!("{status}\n{text}").into_bytes();
                        c.answered = true;
                        drop_it = false;
                    }
                }
            }
            if self.conns[k].answered && !drop_it {
                let c = &mut self.conns[k];
                while c.sent < c.output.len() {
                    match c.stream.write(&c.output[c.sent..]) {
                        Ok(0) => {
                            drop_it = true;
                            break;
                        }
                        Ok(n) => c.sent += n,
                        Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                        Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                        Err(_) => {
                            drop_it = true;
                            break;
                        }
                    }
                }
                if c.sent >= c.output.len() {
                    drop_it = true;
                }
            }
            if drop_it {
                self.conns.remove(k);
            } else {
                k += 1;
            }
        }
    }

    fn handle(&mut self, uid: u32, args: &[String]) -> (i32, String) {
        let Some(cmd) = args.first() else { return (64, usage()) };
        let rest = &args[1..];
        let mine = if uid == 0 { Domain::System } else { Domain::User(uid) };
        match cmd.as_str() {
            "list" => self.list(mine, rest.first().map(String::as_str)),
            "print" => match rest.first().and_then(|t| Domain::parse(t)) {
                Some((domain, None)) => (0, self.print_domain(domain)),
                Some((domain, Some(label))) => match self.find(domain, &label) {
                    Some(i) => (0, self.print_job(i)),
                    None => (113, not_found(&label, domain)),
                },
                None => (64, String::from("Usage: launchctl print <domain-target> | <service-target>\n")),
            },
            "print-disabled" => match rest.first().and_then(|t| Domain::parse(t)) {
                Some((domain, None)) => (0, self.print_disabled(domain)),
                _ => (64, String::from("Usage: launchctl print-disabled <domain-target>\n")),
            },
            "bootstrap" => {
                let Some((domain, None)) = rest.first().and_then(|t| Domain::parse(t)) else {
                    return (64, String::from("Usage: launchctl bootstrap <domain-target> <path> ...\n"));
                };
                if rest.len() < 2 {
                    return (64, String::from("Usage: launchctl bootstrap <domain-target> <path> ...\n"));
                }
                if let Some(e) = refuse(uid, domain) {
                    return e;
                }
                self.bootstrap(domain, &rest[1..], false, false)
            }
            "bootout" => {
                let Some((domain, label)) = rest.first().and_then(|t| Domain::parse(t)) else {
                    return (64, String::from("Usage: launchctl bootout <domain-target> [<path> ...] | <service-target>\n"));
                };
                if let Some(e) = refuse(uid, domain) {
                    return e;
                }
                match label {
                    Some(l) => self.bootout(domain, &[l], false),
                    None if rest.len() > 1 => {
                        let labels: Vec<String> = rest[1..].iter().map(|p| self.label_of(p).unwrap_or_else(|| p.clone())).collect();
                        self.bootout(domain, &labels, false)
                    }
                    None => (64, String::from("Usage: launchctl bootout <domain-target> [<path> ...] | <service-target>\n")),
                }
            }
            "load" | "unload" => {
                let write = rest.iter().any(|a| a == "-w");
                let force = rest.iter().any(|a| a == "-F");
                let mut domain = mine;
                let mut paths = Vec::new();
                let mut it = rest.iter();
                while let Some(a) = it.next() {
                    match a.as_str() {
                        "-w" | "-F" => {}
                        "-D" => {
                            it.next();
                        }
                        "-S" => {
                            it.next();
                        }
                        p if p.starts_with('-') => return (64, format!("launchctl {cmd}: unknown option {p}\n")),
                        p => paths.push(p.to_string()),
                    }
                }
                if paths.is_empty() {
                    return (64, format!("Usage: launchctl {cmd} [-wF] <path> ...\n"));
                }
                if uid == 0 && paths.iter().all(|p| p.contains("/LaunchAgents/")) {
                    domain = Domain::User(0);
                }
                if let Some(e) = refuse(uid, domain) {
                    return e;
                }
                if cmd == "load" {
                    self.bootstrap(domain, &paths, force, write)
                } else {
                    let labels: Vec<String> = paths.iter().map(|p| self.label_of(p).unwrap_or_else(|| p.clone())).collect();
                    self.bootout(domain, &labels, write)
                }
            }
            "enable" | "disable" => {
                let Some((domain, Some(label))) = rest.first().and_then(|t| Domain::parse(t)) else {
                    return (64, format!("Usage: launchctl {cmd} <service-target>\n"));
                };
                if let Some(e) = refuse(uid, domain) {
                    return e;
                }
                match self.set_override(domain, &label, cmd == "disable") {
                    Ok(()) => (0, String::new()),
                    Err(e) => (1, format!("{e}\n")),
                }
            }
            "kickstart" => {
                let kill = rest.iter().any(|a| a == "-k");
                let print = rest.iter().any(|a| a == "-p");
                let Some((domain, Some(label))) = rest.iter().find(|a| !a.starts_with('-')).and_then(|t| Domain::parse(t)) else {
                    return (64, String::from("Usage: launchctl kickstart [-kp] <service-target>\n"));
                };
                if let Some(e) = refuse(uid, domain) {
                    return e;
                }
                let Some(i) = self.find(domain, &label).or_else(|| self.load_enabled(domain, &label)) else { return (113, not_found(&label, domain)) };
                if self.jobs[i].pid.is_some() {
                    if kill {
                        self.jobs[i].restart = true;
                        self.stop(i, sys::SIGTERM);
                        return (0, if print { String::from("service restarting\n") } else { String::new() });
                    }
                    let pid = self.jobs[i].pid.unwrap();
                    return (0, if print { format!("service already running, pid {pid}\n") } else { String::new() });
                }
                if !self.may_start(i) {
                    return (5, format!("Could not kickstart service \"{label}\": it opens windows, so it waits for a desktop login\n"));
                }
                self.start(i);
                match self.jobs.get(i).and_then(|j| j.pid) {
                    Some(pid) => (0, if print { format!("service spawned with pid: {pid}\n") } else { String::new() }),
                    None => (5, format!("Could not kickstart service \"{label}\": the program did not start; see the system log\n")),
                }
            }
            "start" | "stop" => {
                let Some(label) = rest.first() else { return (64, format!("Usage: launchctl {cmd} <label>\n")) };
                let Some(i) = self.find(mine, label) else { return (113, not_found(label, mine)) };
                if let Some(e) = refuse(uid, mine) {
                    return e;
                }
                if cmd == "start" {
                    self.start(i);
                } else {
                    self.stop(i, sys::SIGTERM);
                }
                (0, String::new())
            }
            "kill" => {
                let (Some(sig), Some(target)) = (rest.first(), rest.get(1)) else {
                    return (64, String::from("Usage: launchctl kill <signal-name|signal-number> <service-target>\n"));
                };
                let Some(sig) = sys::signal_number(sig) else { return (64, format!("launchctl kill: unknown signal {sig}\n")) };
                let Some((domain, Some(label))) = Domain::parse(target) else {
                    return (64, String::from("Usage: launchctl kill <signal-name|signal-number> <service-target>\n"));
                };
                if let Some(e) = refuse(uid, domain) {
                    return e;
                }
                let Some(i) = self.find(domain, &label) else { return (113, not_found(&label, domain)) };
                match self.jobs[i].pid {
                    Some(pid) => {
                        unsafe { sys::kill(pid, sig) };
                        (0, String::new())
                    }
                    None => (3, format!("Service \"{label}\" is not running\n")),
                }
            }
            "version" => (0, String::from("Bramble launchd 1.0\n")),
            "help" => (0, usage()),
            _ => (64, format!("Unrecognized subcommand: {cmd}\n{}", usage())),
        }
    }

    fn label_of(&self, path: &str) -> Option<String> {
        let bytes = fs::read(path).ok()?;
        plist::parse(&bytes).ok()?.get("Label")?.as_str().map(String::from)
    }

    fn bootstrap(&mut self, domain: Domain, paths: &[String], force: bool, write: bool) -> (i32, String) {
        let mut out = String::new();
        let mut status = 0;
        for path in paths {
            let spec = match self.read_spec(path, domain) {
                Ok(s) => s,
                Err(e) => {
                    let _ = writeln!(out, "Bootstrap failed: {path}: {e}");
                    status = 5;
                    continue;
                }
            };
            if self.find(domain, &spec.label).is_some() {
                let _ = writeln!(out, "Bootstrap failed: {path}: service {} is already loaded in {}", spec.label, domain.name());
                status = 37;
                continue;
            }
            if write && let Err(e) = self.set_override(domain, &spec.label, false) {
                let _ = writeln!(out, "{e}");
            }
            if !force && self.disabled(domain, &spec) {
                let _ = writeln!(out, "Bootstrap failed: {path}: service {} is disabled; enable it with launchctl enable {}/{}", spec.label, domain.name(), spec.label);
                status = 119;
                continue;
            }
            self.add(spec, domain, path, force);
        }
        (status, out)
    }

    fn bootout(&mut self, domain: Domain, labels: &[String], write: bool) -> (i32, String) {
        let mut out = String::new();
        let mut status = 0;
        for label in labels {
            if write && let Err(e) = self.set_override(domain, label, true) {
                let _ = writeln!(out, "{e}");
            }
            match self.find(domain, label) {
                Some(i) => {
                    self.jobs[i].unload = true;
                    self.jobs[i].respawn_at = None;
                    self.stop(i, sys::SIGTERM);
                }
                None => {
                    let _ = write!(out, "Boot-out failed: {}", not_found(label, domain));
                    status = 113;
                }
            }
        }
        self.remove_unloaded();
        (status, out)
    }

    fn list(&self, domain: Domain, label: Option<&str>) -> (i32, String) {
        let mut out = String::new();
        if let Some(label) = label {
            let Some(i) = self.find(domain, label) else { return (113, not_found(label, domain)) };
            let j = &self.jobs[i];
            let _ = writeln!(out, "{{");
            let _ = writeln!(out, "\t\"LimitLoadToSessionType\" = \"{}\";", if domain == Domain::System { "System" } else { "Aqua" });
            let _ = writeln!(out, "\t\"Label\" = \"{}\";", j.spec.label);
            let _ = writeln!(out, "\t\"OnDemand\" = {};", j.spec.keep_alive == KeepAlive::Never);
            let _ = writeln!(out, "\t\"LastExitStatus\" = {};", j.last_exit.unwrap_or(0));
            if let Some(pid) = j.pid {
                let _ = writeln!(out, "\t\"PID\" = {pid};");
            }
            let _ = writeln!(out, "\t\"Program\" = \"{}\";", j.spec.program);
            let _ = writeln!(out, "\t\"ProgramArguments\" = (");
            for a in &j.spec.args {
                let _ = writeln!(out, "\t\t\"{a}\";");
            }
            let _ = writeln!(out, "\t);");
            let _ = writeln!(out, "}};");
            return (0, out);
        }
        let _ = writeln!(out, "PID\tStatus\tLabel");
        for j in self.jobs.iter().filter(|j| j.domain == domain) {
            let pid = j.pid.map_or(String::from("-"), |p| p.to_string());
            let _ = writeln!(out, "{pid}\t{}\t{}", j.status(), j.spec.label);
        }
        (0, out)
    }

    fn print_domain(&self, domain: Domain) -> String {
        let mut out = String::new();
        let jobs: Vec<&Job> = self.jobs.iter().filter(|j| j.domain == domain).collect();
        let _ = writeln!(out, "{} = {{", domain.name());
        let _ = writeln!(out, "\ttype = {}", if domain == Domain::System { "system" } else { "gui" });
        if let Domain::User(uid) = domain {
            let _ = writeln!(out, "\tlogged in = {}", self.sessions.contains(&uid));
            let _ = writeln!(out, "\ton the desktop = {}", self.desktops.contains(&uid));
        }
        let _ = writeln!(out, "\tactive count = {}", jobs.iter().filter(|j| j.pid.is_some()).count());
        let _ = writeln!(out, "\tservices = {{");
        for j in &jobs {
            let pid = j.pid.map_or(String::from("0"), |p| p.to_string());
            let status = if j.last_exit.is_some() { j.status().to_string() } else { String::from("-") };
            let _ = writeln!(out, "\t\t{pid:>8} {status:>6} \t{}", j.spec.label);
        }
        let _ = writeln!(out, "\t}}");
        let _ = writeln!(out);
        out.push_str(&self.print_disabled(domain).lines().map(|l| format!("\t{l}\n")).collect::<String>());
        let _ = writeln!(out, "}}");
        out
    }

    fn print_disabled(&self, domain: Domain) -> String {
        let mut entries: Vec<(String, bool)> = self.overrides(domain);
        for k in self.known.iter().filter(|k| k.domain == domain && fs::metadata(&k.path).is_ok()) {
            if !entries.iter().any(|(l, _)| l == &k.label) {
                entries.push((k.label.clone(), true));
            }
        }
        entries.sort();
        let mut out = String::from("disabled services = {\n");
        for (label, disabled) in entries {
            let _ = writeln!(out, "\t\"{label}\" => {}", if disabled { "disabled" } else { "enabled" });
        }
        out.push_str("}\n");
        out
    }

    fn print_job(&self, i: usize) -> String {
        let j = &self.jobs[i];
        let s = &j.spec;
        let mut out = String::new();
        let _ = writeln!(out, "{}/{} = {{", j.domain.name(), s.label);
        let _ = writeln!(out, "\tactive count = {}", j.pid.is_some() as u32);
        let _ = writeln!(out, "\tpath = {}", j.path);
        let _ = writeln!(out, "\ttype = {}", if j.domain == Domain::System { "LaunchDaemon" } else { "LaunchAgent" });
        let state = if j.pid.is_some() {
            "running"
        } else if !self.may_start(i) {
            "waiting for a desktop login"
        } else if j.respawn_at.is_some() {
            "waiting (throttled)"
        } else {
            "not running"
        };
        let _ = writeln!(out, "\tstate = {state}");
        if self.needs_desktop(i) {
            let _ = writeln!(out, "\tsession type = Aqua{}", if j.window { " (opens the app on the desktop)" } else { "" });
        }
        if !s.depends.is_empty() {
            let _ = writeln!(out, "\tdepends on = {}", s.depends.join(", "));
        }
        let dependents = self.dependents(i);
        if !dependents.is_empty() {
            let _ = writeln!(out, "\tneeded by = {}", dependents.join(", "));
        }
        let _ = writeln!(out);
        let _ = writeln!(out, "\tprogram = {}", s.program);
        let _ = writeln!(out, "\targuments = {{");
        for a in &s.args {
            let _ = writeln!(out, "\t\t{a}");
        }
        let _ = writeln!(out, "\t}}");
        let _ = writeln!(out);
        let _ = writeln!(out, "\tworking directory = {}", s.dir.as_deref().unwrap_or("/"));
        let _ = writeln!(out, "\tstdout path = {}", s.stdout.as_deref().unwrap_or("(system log)"));
        let _ = writeln!(out, "\tstderr path = {}", s.stderr.as_deref().unwrap_or("(system log)"));
        if !s.env.is_empty() {
            let _ = writeln!(out, "\tenvironment = {{");
            for (k, v) in &s.env {
                let _ = writeln!(out, "\t\t{k} => {v}");
            }
            let _ = writeln!(out, "\t}}");
        }
        let _ = writeln!(out);
        let _ = writeln!(out, "\tdomain = {}", j.domain.name());
        let username = match j.domain {
            Domain::User(uid) => sys::user_by_uid(uid).map_or(uid.to_string(), |u| u.name),
            Domain::System => s.user.clone().unwrap_or_else(|| String::from("root")),
        };
        let _ = writeln!(out, "\tusername = {username}");
        let _ = writeln!(out, "\truns = {}", j.runs);
        if let Some(pid) = j.pid {
            let _ = writeln!(out, "\tpid = {pid}");
        }
        match j.last_exit {
            None => {
                let _ = writeln!(out, "\tlast exit code = (never exited)");
            }
            Some(st) if st & 0x7f != 0 => {
                let _ = writeln!(out, "\tlast terminating signal = {}", sys::signal_name(st & 0x7f));
            }
            Some(st) => {
                let _ = writeln!(out, "\tlast exit code = {}", (st >> 8) & 0xff);
            }
        }
        if let Some(n) = s.interval {
            let _ = writeln!(out, "\trun interval = {n} seconds");
        }
        if !s.calendar.is_empty() {
            let _ = writeln!(out, "\tcalendar = {{");
            for c in &s.calendar {
                let _ = writeln!(out, "\t\t{}", c.describe());
            }
            if let Some(t) = j.next_calendar {
                let _ = writeln!(out, "\t\tnext = {} {}", clock::iso(self.zone.tz().local(t)), self.zone.tz().abbr(t));
            }
            let _ = writeln!(out, "\t}}");
        }
        if let Some(t) = j.respawn_at {
            let _ = writeln!(out, "\tspawn in = {} seconds", t.saturating_duration_since(Instant::now()).as_secs() + 1);
        }
        let _ = writeln!(out, "\tthrottle interval = {} seconds", s.throttle);
        let mut props = Vec::new();
        if s.run_at_load {
            props.push("runatload");
        }
        match s.keep_alive {
            KeepAlive::Always => props.push("keepalive"),
            KeepAlive::When { .. } => props.push("keepalive (conditional)"),
            KeepAlive::Never => {}
        }
        if j.forced {
            props.push("loaded with -F");
        }
        if s.disabled {
            props.push("disabled in the plist");
        }
        if !props.is_empty() {
            let _ = writeln!(out, "\tproperties = {}", props.join(" | "));
        }
        let _ = writeln!(out, "}}");
        out
    }
}

fn next_calendar(spec: &Spec, after: i64, tz: &bramble_tz::Tz) -> Option<i64> {
    spec.calendar.iter().filter_map(|c| c.next_after(after, tz)).min()
}

fn override_path(domain: Domain) -> Option<(String, u32, u32)> {
    let uid = match domain {
        Domain::System => 0,
        Domain::User(uid) => uid,
    };
    let user = sys::user_by_uid(uid)?;
    let home = user.home.trim_end_matches('/');
    (!home.is_empty()).then(|| (format!("{home}/{OVERRIDES}/disabled.plist"), user.uid, user.gid))
}

fn make_dirs(dir: &str, uid: u32, gid: u32) -> std::io::Result<()> {
    if fs::metadata(dir).is_ok() {
        return Ok(());
    }
    if let Some((parent, _)) = dir.rsplit_once('/')
        && !parent.is_empty()
    {
        make_dirs(parent, uid, gid)?;
    }
    fs::create_dir(dir)?;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
    std::os::unix::fs::chown(dir, Some(uid), Some(gid))
}

fn group_id(name: &str) -> Option<u32> {
    if let Ok(n) = name.parse() {
        return Some(n);
    }
    let text = read_text("/etc/group")?;
    text.lines().find_map(|l| {
        let f: Vec<&str> = l.split(':').collect();
        (f.len() >= 3 && f[0] == name).then(|| f[2].parse().ok()).flatten()
    })
}

fn refuse(uid: u32, domain: Domain) -> Option<(i32, String)> {
    let allowed = uid == 0 || domain == Domain::User(uid);
    (!allowed).then(|| (1, format!("Not privileged to change {}: Operation not permitted (run it as root)\n", domain.name())))
}

fn not_found(label: &str, domain: Domain) -> String {
    format!("Could not find service \"{label}\" in domain {}\n", domain.name())
}

fn usage() -> String {
    String::from(
        "Usage: launchctl <subcommand> ...\n\
         \tlist [<label>]\n\
         \tprint <domain-target> | <service-target>\n\
         \tprint-disabled <domain-target>\n\
         \tbootstrap <domain-target> <path> ...\n\
         \tbootout <domain-target> [<path> ...] | <service-target>\n\
         \tload [-wF] <path> ...\n\
         \tunload [-w] <path> ...\n\
         \tenable <service-target>\n\
         \tdisable <service-target>\n\
         \tkickstart [-kp] <service-target>\n\
         \tstart <label>\n\
         \tstop <label>\n\
         \tkill <signal> <service-target>\n\
         \tversion\n\
         Domains are system, gui/<uid> and user/<uid>; a service target is <domain>/<label>.\n",
    )
}
