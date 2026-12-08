use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::commands::{self, Ctx, Out};
use super::files;
use super::sock;
use crate::exception::{self, KIND_SYNC_EL0};
use crate::syscall::{self, Call, EBADF, EFAULT, EINVAL, ENOSYS, TIMESPEC};
use crate::task::{self, MapError, Start, Task};
use crate::vfs::{self, Error};
use crate::{app, console, heap, mmu, println, syscall as calls, timer};

const APPS: &str = "/Applications/";
pub(super) const SLICE_US: u64 = 10_000;
pub(super) const AWAY_US: u64 = 4_000;
pub(super) const MOVE_US: u64 = 2_000;
pub(super) const HOME_US: u64 = 200;
const WRITE_MAX: u64 = 64 << 10;
const SIGACTION: u64 = 32;
const SIGSET: u64 = 8;
const STACK_T: u64 = 24;
const ROBUST_LIST: u64 = 24;
const AFFINITY: u64 = 8;
const READ_MAX: u64 = 1 << 20;
const PATH_MAX: usize = 4096;
const GRND_NONBLOCK: u64 = 1;
const GRND_RANDOM: u64 = 2;
const GRND_INSECURE: u64 = 4;
const IOVEC: u64 = 16;
const IOV_MAX: u64 = 64;
const POLLFD: u64 = 8;
const POLLIN: u16 = 1;
const POLLOUT: u16 = 4;
const POLLERR: u16 = 8;
const POLLHUP: u16 = 16;
const FIONREAD: u64 = 0x541b;
const FIONBIO: u64 = 0x5421;
const FIONCLEX: u64 = 0x5450;
const FIOCLEX: u64 = 0x5451;
const POLLNVAL: u16 = 32;
const TIOCGWINSZ: u64 = 0x5413;
const TCGETS: u64 = 0x5401;
const TCSETS: u64 = 0x5402;
const TCSETSW: u64 = 0x5403;
const TCSETSF: u64 = 0x5404;
const F_DUPFD: u64 = 0;
const F_DUPFD_CLOEXEC: u64 = 1030;
const FD_CLOEXEC: u64 = 1;
const O_APPEND: u64 = 0o2000;
const F_GETFD: u64 = 1;
const F_SETFD: u64 = 2;
const F_GETFL: u64 = 3;
const F_SETFL: u64 = 4;
const FUTEX_WAIT: u64 = 0;
const FUTEX_WAKE: u64 = 1;
const SIGINT: i32 = 2;
const PR_SET_PDEATHSIG: u64 = 1;
const PR_GET_PDEATHSIG: u64 = 2;
const PR_SET_DUMPABLE: u64 = 4;
const PR_GET_DUMPABLE: u64 = 3;
const PR_SET_NAME: u64 = 15;
const PR_GET_NAME: u64 = 16;
const PR_SET_NO_NEW_PRIVS: u64 = 38;
const PR_GET_NO_NEW_PRIVS: u64 = 39;
const NAME_LEN: u64 = 16;

const SIGILL: i32 = 4;
const SIGTRAP: i32 = 5;
const SIGBUS: i32 = 7;
const SIGFPE: i32 = 8;
const SIGSEGV: i32 = 11;
const SIGPIPE: i32 = 13;

const ISS_WRITE: u64 = 1 << 6;
const EC_UNKNOWN: u64 = 0x00;
const EC_ILLEGAL_STATE: u64 = 0x0e;
const EC_SYSTEM_REGISTER: u64 = 0x18;
const EC_INSTRUCTION_ABORT: u64 = 0x20;
const EC_PC_ALIGNMENT: u64 = 0x22;
const EC_DATA_ABORT: u64 = 0x24;
const EC_SP_ALIGNMENT: u64 = 0x26;
const EC_FP: u64 = 0x2c;
const EC_SERROR: u64 = 0x2f;
const EC_BRK: u64 = 0x3c;
const DFSC_ALIGNMENT: u64 = 0x21;

pub fn find(word: &str) -> Option<String> {
    if word.contains('/') {
        return Some(word.into());
    }
    if !word.ends_with(".app") {
        return None;
    }
    [format!("{}/{word}", vfs::PACKAGES), format!("{APPS}{word}")].into_iter().find(|p| vfs::with(|fs| fs.resolve(vfs::ROOT, p).is_ok()).unwrap_or(false))
}

static RUNNING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

struct Running;

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.store(false, core::sync::atomic::Ordering::Release);
    }
}

pub fn run(ctx: &mut Ctx, path: &str, args: &[String], out: &mut Out) -> i32 {
    let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or(path);
    if RUNNING.swap(true, core::sync::atomic::Ordering::AcqRel) {
        println!("sh: {name}: an app cannot be started from inside another app yet");
        return 126;
    }
    let _running = Running;
    let file = match commands::read_program(ctx, path) {
        Ok(file) => file,
        Err(e) => {
            println!("sh: {path}: {}", e.text());
            return if matches!(e, Error::NotFound) { 127 } else { 126 };
        }
    };
    let full = if path.starts_with('/') { String::from(path) } else { format!("{}/{path}", ctx.cwd) };
    let full = vfs::with(|fs| fs.resolve(vfs::ROOT, &full).ok().map(|id| fs.path(id))).flatten().unwrap_or(full);
    if let Err(why) = super::pkg::check(&full, &file) {
        println!("{name}: {why}");
        return 126;
    }
    let (uid, gid) = ctx.ids();
    let env = environment(ctx);
    let start = Start { argv: args, env: &env, path, uid, gid };
    let mut random = [0u8; 16];
    calls::getrandom(&mut random);
    let limit = memory_limit(ctx);
    let parsed = app::parse(&file);
    let permissions = parsed.as_ref().map(|a| a.permissions).unwrap_or(0);
    if permissions & app::PERM_WINDOW != 0 && crate::input::desktop_active() {
        drop(parsed);
        super::proc::request(&full, args.get(1..).unwrap_or(&[]), ctx.user);
        println!("{name}: opening in its own window");
        return 0;
    }
    let task = parsed.and_then(|a| Task::load(&a, &file, &start, random, limit));
    drop(file);
    match task {
        Ok(task) => {
            let keep = ctx.keep_interrupt;
            let pid = crate::process::start(ctx.pid, uid, name, crate::process::Kind::App);
            let status = super::group::run(ctx, task, name, out, permissions, pid);
            crate::process::end(pid);
            ctx.keep_interrupt = keep;
            status
        }
        Err(why) => {
            println!("{name}: {why}");
            126
        }
    }
}

pub(super) fn memory_limit(ctx: &Ctx) -> u64 {
    let total = ctx.info.ram_bytes;
    let (heap_used, _) = heap::usage();
    let (_, pool) = crate::dma::usage();
    let used = mmu::kernel_size() + pool as u64 + heap_used as u64;
    let free = total.saturating_sub(used);
    task::LIMIT_CAP.min(free / 2).max(task::MIN_LIMIT)
}

pub(super) fn environment(ctx: &Ctx) -> Vec<String> {
    let mut env: Vec<String> = Vec::new();
    env.push(format!("HOME={}", ctx.user.home));
    env.push(format!("USER={}", ctx.user.name));
    env.push(format!("PWD={}", ctx.cwd));
    env.push(String::from("PATH=/Packages:/Applications"));
    env.push(format!("TERM={}", if console::screen_size().is_some() { "xterm-256color" } else { "dumb" }));
    env.push(String::from("LANG=C.UTF-8"));
    env
}


pub(super) struct Usage {
    pub(super) away: u64,
    pub(super) local: u64,
    pub(super) at: u64,
}

impl Usage {
    pub(super) fn report(&mut self, pid: u32, task: &Task, core: Option<usize>) {
        let now = timer::now();
        crate::process::account(pid, self.away, self.local, now.saturating_sub(self.at), task.memory(), core);
        *self = Usage { away: 0, local: 0, at: now };
    }
}

#[derive(Default, Clone)]
pub(super) struct State {
    pub(super) umask: u16,
    pub(super) sigactions: Vec<(u64, [u8; SIGACTION as usize])>,
    pub(super) sigmask: [u8; SIGSET as usize],
    name: [u8; NAME_LEN as usize],
    no_new_privs: u64,
}

pub(super) fn run_call(ctx: &mut Ctx, task: &mut Task, out: &mut Out, state: &mut State, table: &mut files::Table, call: Call) -> Result<i64, i32> {
    let [a0, a1, a2, a3, a4, a5, ..] = task.regs().x;
    let (uid, gid) = ctx.ids();
    match call {
        Call::Exit | Call::ExitGroup => Err(ctx.end(a0 as u8 as i32)),
        Call::Nanosleep => nanosleep(ctx, task, a0),
        Call::ClockGettime => Ok(clock_gettime(task, a0, a1)),
        Call::SetTidAddress => {
            task.set_tid_address(a0);
            Ok(1)
        }
        Call::GetTid | Call::GetPid => Ok(1),
        Call::GetPpid => Ok(0),
        Call::GetUid | Call::GetEuid => Ok(uid as i64),
        Call::GetGid | Call::GetEgid => Ok(gid as i64),
        Call::Uname => write_out(task, a0, &calls::utsname()),
        Call::Umask => {
            let old = state.umask;
            state.umask = a0 as u16 & 0o777;
            Ok(old as i64)
        }
        Call::Prctl => prctl(task, state, a0, a1),
        Call::Getrandom => getrandom(task, a0, a1, a2),
        Call::SchedYield => Ok(0),
        Call::SchedGetaffinity => {
            if a1 != AFFINITY {
                return Ok(EINVAL);
            }
            write_out(task, a0, &1u64.to_le_bytes())
        }
        Call::Prlimit64 => {
            let limit = if calls::is_stack_limit(a0) { task.stack_size() } else { u64::MAX };
            write_out(task, a2, &calls::rlimit_stack(limit))
        }
        Call::Sysinfo => {
            let (used, total) = heap::usage();
            let total = total as u64;
            write_out(task, a0, &calls::sysinfo(total.saturating_sub(used as u64), total, 2))
        }
        Call::RtSigaction => sigaction(task, state, a0, a1, a2),
        Call::RtSigprocmask => rt_sigprocmask(task, state, a0, a1, a2, a3),
        Call::Sigaltstack => {
            if a1 != 0 && task.read(a1, STACK_T).is_none() {
                return Ok(EFAULT);
            }
            write_out(task, a2, &[0; STACK_T as usize])
        }
        Call::SetRobustList => {
            if a0 != 0 && a1 != 0 && task.read(a0, ROBUST_LIST).is_none() {
                return Ok(EFAULT);
            }
            Ok(0)
        }
        Call::Brk => Ok(task.brk(a0) as i64),
        Call::Mmap => match task.mmap(a0, a1, a2, a3) {
            Ok(at) => Ok(at as i64),
            Err(e) => Ok(code(e)),
        },
        Call::Munmap => Ok(match task.munmap(a0, a1) {
            Ok(()) => 0,
            Err(e) => code(e),
        }),
        Call::Mprotect => Ok(match task.mprotect(a0, a1, a2) {
            Ok(()) => 0,
            Err(e) => code(e),
        }),
        Call::Mremap => Ok(match task.mremap() {
            Ok(at) => at as i64,
            Err(e) => code(e),
        }),
        Call::Madvise => Ok(0),
        Call::Write => Ok(files::write(ctx, task, out, table, a0, a1, a2)),
        Call::Openat => {
            let Some(path) = path_of(task, a1) else { return Ok(EFAULT) };
            Ok(files::open(table, dirfd(a0), &path, a2, a3))
        }
        Call::Pread64 => Ok(files::pread(task, table, a0, a1, a2, a3)),
        Call::Pwrite64 => Ok(files::pwrite(task, table, a0, a1, a2, a3)),
        Call::Lseek => Ok(files::lseek(table, a0, a1 as i32 as i64, a2)),
        Call::Fstat => Ok(files::stat(table, task, a0, a1)),
        Call::Newfstatat => {
            let Some(path) = path_of(task, a1) else { return Ok(EFAULT) };
            Ok(files::stat_path(table, task, dirfd(a0), &path, a3, a2))
        }
        Call::Statx => Ok(files::statx()),
        Call::Getdents64 => Ok(files::getdents(task, table, a0, a1, a2)),
        Call::Mkdirat => {
            let Some(path) = path_of(task, a1) else { return Ok(EFAULT) };
            Ok(files::mkdir(table, dirfd(a0), &path, a2))
        }
        Call::Unlinkat => {
            let Some(path) = path_of(task, a1) else { return Ok(EFAULT) };
            Ok(files::unlink(table, dirfd(a0), &path, a2))
        }
        Call::Renameat => {
            let Some(old) = path_of(task, a1) else { return Ok(EFAULT) };
            let Some(new) = path_of(task, a3) else { return Ok(EFAULT) };
            Ok(files::rename(table, dirfd(a0), &old, dirfd(a2), &new, 0))
        }
        Call::Renameat2 => {
            let Some(old) = path_of(task, a1) else { return Ok(EFAULT) };
            let Some(new) = path_of(task, a3) else { return Ok(EFAULT) };
            Ok(files::rename(table, dirfd(a0), &old, dirfd(a2), &new, task.regs().x[4]))
        }
        Call::Getcwd => Ok(files::getcwd(table, task, a0, a1)),
        Call::Chdir => {
            let Some(path) = path_of(task, a0) else { return Ok(EFAULT) };
            Ok(files::chdir(table, &path))
        }
        Call::Fchdir => Ok(files::fchdir(table, a0)),
        Call::Faccessat => {
            let Some(path) = path_of(task, a1) else { return Ok(EFAULT) };
            Ok(files::access(table, dirfd(a0), &path, a2))
        }
        Call::Fchmod => Ok(files::fchmod(table, a0, a1)),
        Call::Fchmodat => {
            let Some(path) = path_of(task, a1) else { return Ok(EFAULT) };
            Ok(files::chmod(table, dirfd(a0), &path, a2))
        }
        Call::Fchown => Ok(files::fchown(table, a0, a1, a2)),
        Call::Fchownat => {
            let Some(path) = path_of(task, a1) else { return Ok(EFAULT) };
            Ok(files::chown(table, dirfd(a0), &path, a2, a3, task.regs().x[4]))
        }
        Call::Readlinkat => {
            let Some(path) = path_of(task, a1) else { return Ok(EFAULT) };
            Ok(files::readlink(table, task, dirfd(a0), &path, a2, a3))
        }
        Call::Symlinkat => {
            let Some(target) = path_of(task, a0) else { return Ok(EFAULT) };
            let Some(path) = path_of(task, a2) else { return Ok(EFAULT) };
            Ok(files::symlink(table, &target, dirfd(a1), &path))
        }
        Call::Linkat => {
            let Some(old) = path_of(task, a1) else { return Ok(EFAULT) };
            let Some(new) = path_of(task, a3) else { return Ok(EFAULT) };
            Ok(files::link(table, dirfd(a0), &old, dirfd(a2), &new, task.regs().x[4]))
        }
        Call::Ftruncate => Ok(files::truncate(table, a0, a1)),
        Call::Fsync => Ok(files::fsync(table, a0)),
        Call::Read => Ok(files::read(ctx, task, table, a0, a1, a2)),
        Call::Readv => readv(ctx, task, table, a0, a1, a2),
        Call::Writev => writev(ctx, task, out, table, a0, a1, a2),
        Call::Close => Ok(files::close(table, a0)),
        Call::Dup => Ok(table.dup(a0)),
        Call::Dup3 => Ok(table.dup3(a0, a1, a2 & files::O_CLOEXEC != 0)),
        Call::Fcntl => fcntl(table, a0, a1, a2),
        Call::Ppoll => ppoll(ctx, task, table, a0, a1, a2),
        Call::Ioctl => ioctl(ctx, task, table, a0, a1, a2),
        Call::BrambleRun => run_command(ctx, task, table, a0, a1, a2, a3, a4),
        Call::ClockNanosleep => {
            if syscall::clock(a0).is_none() {
                return Ok(EINVAL);
            }
            if a2 != 0 && syscall::duration_us(&task.read(a2, TIMESPEC).unwrap_or_default()).is_none() {
                return Ok(EINVAL);
            }
            nanosleep(ctx, task, a3)
        }
        Call::Futex => {
            let fifth = task.regs().x[4];
            futex(ctx, task, a0, a1, a2, a3, fifth)
        }
        Call::Socket => Ok(sock::socket(table, a0, a1, a2)),
        Call::Socketpair => Ok(sock::socketpair(task, table, a0, a1, a3)),
        Call::Bind => Ok(sock::bind(task, table, a0, a1, a2)),
        Call::Listen => Ok(sock::listen(table, a0, a1)),
        Call::Accept => retrying(table, |t, r| sock::accept(task, t, a0, a1, a2, 0, r)),
        Call::Accept4 => retrying(table, |t, r| sock::accept(task, t, a0, a1, a2, a3, r)),
        Call::Connect => retrying(table, |t, r| sock::connect(task, t, a0, a1, a2, r)),
        Call::Getsockname => Ok(sock::name(task, table, a0, a1, a2, false)),
        Call::Getpeername => Ok(sock::name(task, table, a0, a1, a2, true)),
        Call::Sendto => retrying(table, |t, r| sock::sendto(task, t, a0, a1, a2, a3, a4, a5, r)),
        Call::Recvfrom => retrying(table, |t, r| sock::recvfrom(task, t, a0, a1, a2, a3, a4, a5, r)),
        Call::Sendmsg => retrying(table, |t, r| sock::sendmsg(task, t, a0, a1, a2, r)),
        Call::Recvmsg => retrying(table, |t, r| sock::recvmsg(task, t, a0, a1, a2, r)),
        Call::Setsockopt => Ok(sock::setsockopt(task, table, a0, a1, a2, a3, a4)),
        Call::Getsockopt => Ok(sock::getsockopt(task, table, a0, a1, a2, a3, a4)),
        Call::Shutdown => Ok(sock::shutdown(table, a0, a1)),
        Call::Clone | Call::Execve | Call::Wait4 | Call::Kill | Call::Tkill | Call::Tgkill | Call::Pipe2 | Call::Setpgid | Call::Getpgid | Call::Getsid | Call::Setsid | Call::RtSigreturn => Ok(ENOSYS),
    }
}

fn readv(ctx: &mut Ctx, task: &mut Task, table: &mut files::Table, fd: u64, iov: u64, count: u64) -> Result<i64, i32> {
    if count > IOV_MAX {
        return Ok(EINVAL);
    }
    let Some(raw) = task.read(iov, count * IOVEC) else { return Ok(EFAULT) };
    let mut total = 0u64;
    for chunk in raw.chunks(IOVEC as usize) {
        let base = u64::from_le_bytes(chunk[..8].try_into().unwrap());
        let len = u64::from_le_bytes(chunk[8..].try_into().unwrap());
        if len == 0 {
            continue;
        }
        let n = files::read(ctx, task, table, fd, base, len);
        if n <= 0 {
            return Ok(if total == 0 { n } else { total as i64 });
        }
        total += n as u64;
        if (n as u64) < len {
            break;
        }
    }
    Ok(total as i64)
}

fn writev(ctx: &mut Ctx, task: &mut Task, out: &mut Out, table: &mut files::Table, fd: u64, iov: u64, count: u64) -> Result<i64, i32> {
    if !table.is_open(fd) {
        return Ok(EBADF);
    }
    if count > IOV_MAX {
        return Ok(EINVAL);
    }
    let Some(raw) = task.read(iov, count * IOVEC) else { return Ok(EFAULT) };
    let mut total = 0i64;
    for chunk in raw.chunks(IOVEC as usize) {
        let base = u64::from_le_bytes(chunk[..8].try_into().unwrap());
        let len = u64::from_le_bytes(chunk[8..].try_into().unwrap()).min(WRITE_MAX);
        if len == 0 {
            continue;
        }
        let n = files::write(ctx, task, out, table, fd, base, len);
        if n < 0 {
            return Ok(if total == 0 { n } else { total });
        }
        total += n;
        if ctx.interrupted {
            return Err(ctx.end(128 + SIGPIPE));
        }
    }
    Ok(total)
}

fn fcntl(table: &mut files::Table, fd: u64, cmd: u64, arg: u64) -> Result<i64, i32> {
    let Some(desc) = table.desc(fd) else { return Ok(EBADF) };
    Ok(match cmd {
        F_DUPFD | F_DUPFD_CLOEXEC => table.dup_from(fd, arg, cmd == F_DUPFD_CLOEXEC),
        F_GETFD => table.cloexec(fd).map_or(EBADF, |c| c as i64),
        F_SETFD => {
            table.set_cloexec(fd, arg & FD_CLOEXEC != 0);
            0
        }
        F_GETFL => match &*desc.borrow() {
            files::Desc::File(f) => (if f.writable { 2 } else { 0 }) | if f.append { O_APPEND as i64 } else { 0 },
            files::Desc::Pipe(end) => (if end.nonblock { files::O_NONBLOCK as i64 } else { 0 }) | if end.is_write() { 1 } else { 0 },
            files::Desc::Socket(s) => s.flags(),
            files::Desc::Terminal => 2,
        },
        F_SETFL => {
            match &mut *desc.borrow_mut() {
                files::Desc::Pipe(end) => end.nonblock = arg & files::O_NONBLOCK != 0,
                files::Desc::Socket(s) => s.nonblock = arg & files::O_NONBLOCK != 0,
                _ => {}
            }
            0
        }
        _ => EINVAL,
    })
}

fn ppoll(ctx: &mut Ctx, task: &mut Task, table: &mut files::Table, fds: u64, count: u64, timeout: u64) -> Result<i64, i32> {
    if count > IOV_MAX {
        return Ok(EINVAL);
    }
    let Some(raw) = task.read(fds, count * POLLFD) else { return Ok(EFAULT) };
    let until = match table.retry_until.take() {
        Some(t) => Some(t),
        None if timeout == 0 => None,
        None => {
            let Some(spec) = task.read(timeout, TIMESPEC) else { return Ok(EFAULT) };
            let Some(us) = syscall::duration_us(&spec) else { return Ok(EINVAL) };
            Some(timer::now() + us)
        }
    };
    loop {
        let wants_input = raw.chunks(POLLFD as usize).any(|c| {
            let fd = i32::from_le_bytes(c[..4].try_into().unwrap());
            fd >= 0 && u16::from_le_bytes(c[4..6].try_into().unwrap()) & POLLIN != 0 && table.is_terminal(fd as u64)
        });
        let waiting = if wants_input {
            let r = table.tty.borrow_mut().readable(ctx);
            match r {
                Some(r) => r,
                None => return Err(ctx.end(128 + SIGINT)),
            }
        } else {
            false
        };
        let mut ready = 0u64;
        let mut out = Vec::new();
        for chunk in raw.chunks(POLLFD as usize) {
            let fd = i32::from_le_bytes(chunk[..4].try_into().unwrap());
            let events = u16::from_le_bytes(chunk[4..6].try_into().unwrap());
            let mut revents = 0u16;
            if fd >= 0 {
                match table.desc(fd as u64) {
                    None => revents |= POLLNVAL,
                    Some(desc) => match &*desc.borrow() {
                        files::Desc::Terminal => {
                            if waiting && events & POLLIN != 0 {
                                revents |= POLLIN;
                            }
                            revents |= events & POLLOUT;
                        }
                        files::Desc::Pipe(end) => {
                            let (readable, writable, closed) = end.poll();
                            if readable && events & POLLIN != 0 {
                                revents |= POLLIN;
                            }
                            if writable && events & POLLOUT != 0 {
                                revents |= POLLOUT;
                            }
                            if closed {
                                revents |= if end.is_write() { POLLERR } else { POLLHUP };
                            }
                        }
                        files::Desc::Socket(s) => {
                            let (readable, writable, hup) = s.poll();
                            if readable && events & POLLIN != 0 {
                                revents |= POLLIN;
                            }
                            if writable && events & POLLOUT != 0 {
                                revents |= POLLOUT;
                            }
                            if hup {
                                revents |= POLLHUP;
                            }
                        }
                        files::Desc::File(_) => revents |= events & (POLLIN | POLLOUT),
                    },
                }
            }
            if revents != 0 {
                ready += 1;
            }
            out.extend_from_slice(&revents.to_le_bytes());
        }
        if ready > 0 || ctx.poll() {
            if ctx.interrupted {
                return Err(ctx.end(128 + SIGINT));
            }
            let Some(raw) = task.read(fds, count * POLLFD) else { return Ok(EFAULT) };
            let mut patched = Vec::new();
            for (chunk, revents) in raw.chunks(POLLFD as usize).zip(out.chunks(2)) {
                patched.extend_from_slice(&chunk[..6]);
                patched.extend_from_slice(revents);
            }
            return Ok(if task.write(fds, &patched) { ready as i64 } else { EFAULT });
        }
        if let Some(end) = until
            && timer::now() >= end
        {
            return Ok(0);
        }
        if table.group {
            table.retry_until = until;
            return Ok(files::BLOCK);
        }
        match until {
            Some(end) => timer::wake_at(timer::deadline_us(SLICE_US).min(end)),
            None => timer::wake_at(timer::deadline_us(SLICE_US)),
        }
    }
}

const COMMAND_MAX: u64 = 4096;

#[allow(clippy::too_many_arguments)]
fn run_command(ctx: &mut Ctx, task: &mut Task, table: &mut files::Table, line: u64, len: u64, buf: u64, cap: u64, status_at: u64) -> Result<i64, i32> {
    if len > COMMAND_MAX {
        return Ok(EINVAL);
    }
    let Some(raw) = task.read(line, len) else { return Ok(EFAULT) };
    let Ok(text) = core::str::from_utf8(&raw) else { return Ok(EINVAL) };
    let saved_cwd = core::mem::replace(ctx.cwd, table.cwd.clone());
    let keep = core::mem::replace(&mut ctx.keep_interrupt, false);
    let (status_before, action_before, logout_before) = (ctx.status, ctx.action.take(), ctx.logout);
    let sink = console::capture();
    let status = super::parse::run_line(text, ctx);
    if ctx.action.is_some() || ctx.logout {
        println!("{text}: restart, shut down and log out work in the shell, not here");
    }
    let output = console::end_capture(sink);
    ctx.action = action_before;
    ctx.logout = logout_before;
    ctx.status = status_before;
    ctx.interrupted = false;
    ctx.keep_interrupt = keep;
    *ctx.cwd = saved_cwd;
    let take = output.len().min(cap as usize);
    if !task.write(buf, &output[..take]) {
        return Ok(EFAULT);
    }
    if status_at != 0 && !task.write(status_at, &status.to_le_bytes()) {
        return Ok(EFAULT);
    }
    Ok(output.len() as i64)
}

fn ioctl(ctx: &mut Ctx, task: &mut Task, table: &mut files::Table, fd: u64, request: u64, arg: u64) -> Result<i64, i32> {
    let Some(desc) = table.desc(fd) else { return Ok(EBADF) };
    match request {
        FIONBIO => {
            let Some(v) = task.read(arg, 4) else { return Ok(EFAULT) };
            let on = u32::from_le_bytes([v[0], v[1], v[2], v[3]]) != 0;
            match &mut *desc.borrow_mut() {
                files::Desc::Pipe(end) => end.nonblock = on,
                files::Desc::Socket(s) => s.nonblock = on,
                _ => {}
            }
            return Ok(0);
        }
        FIOCLEX | FIONCLEX => return Ok(if table.set_cloexec(fd, request == FIOCLEX) { 0 } else { EBADF }),
        FIONREAD => {
            let n = match &*desc.borrow() {
                files::Desc::Pipe(end) => end.queued(),
                files::Desc::Socket(s) => s.queued(),
                _ => 0,
            } as u32;
            return write_out(task, arg, &n.to_le_bytes());
        }
        _ if !matches!(*desc.borrow(), files::Desc::Terminal) => return Ok(syscall::ENOTTY),
        _ => {}
    }
    match request {
        TIOCGWINSZ => {
            let (cols, rows) = console::screen_size().unwrap_or((80, 24));
            let mut out = [0u8; 8];
            out[..2].copy_from_slice(&(rows as u16).to_le_bytes());
            out[2..4].copy_from_slice(&(cols as u16).to_le_bytes());
            write_out(task, arg, &out)
        }
        TCGETS => {
            let t = table.tty.borrow().termios();
            write_out(task, arg, &t)
        }
        TCSETS | TCSETSW | TCSETSF => {
            let Some(data) = task.read(arg, super::tty::TERMIOS as u64) else { return Ok(EFAULT) };
            table.tty.borrow_mut().set_termios(ctx, &data, request == TCSETSF);
            Ok(0)
        }
        _ => Ok(syscall::ENOTTY),
    }
}

fn futex(ctx: &mut Ctx, task: &Task, at: u64, op: u64, value: u64, timeout: u64, _: u64) -> Result<i64, i32> {
    match op & 0x7f {
        FUTEX_WAIT => {
            let Some(raw) = task.read(at, 4) else { return Ok(EFAULT) };
            if u32::from_le_bytes(raw[..4].try_into().unwrap()) as u64 != value {
                return Ok(syscall::EAGAIN);
            }
            if timeout == 0 {
                return Ok(EINVAL);
            }
            let Some(spec) = task.read(timeout, TIMESPEC) else { return Ok(EFAULT) };
            let Some(us) = syscall::duration_us(&spec) else { return Ok(EINVAL) };
            let end = timer::now() + us;
            while timer::now() < end {
                if ctx.poll() {
                    return Err(ctx.end(128 + SIGINT));
                }
                timer::wake_at(timer::deadline_us(SLICE_US).min(end));
            }
            Ok(syscall::ETIMEDOUT)
        }
        FUTEX_WAKE => Ok(0),
        _ => Ok(EINVAL),
    }
}

fn code(e: MapError) -> i64 {
    match e {
        MapError::Access => syscall::EACCES,
        MapError::Invalid => syscall::EINVAL,
        MapError::Exists => syscall::EEXIST,
        MapError::NoMemory => syscall::ENOMEM,
    }
}

fn write_out(task: &mut Task, ptr: u64, data: &[u8]) -> Result<i64, i32> {
    if ptr == 0 {
        return Ok(EFAULT);
    }
    Ok(if task.write(ptr, data) { 0 } else { EFAULT })
}

fn prctl(task: &mut Task, state: &mut State, option: u64, arg: u64) -> Result<i64, i32> {
    match option {
        PR_SET_PDEATHSIG => Ok(0),
        PR_GET_PDEATHSIG => write_out(task, arg, &[0; 4]),
        PR_SET_DUMPABLE => Ok(0),
        PR_GET_DUMPABLE => Ok(1),
        PR_SET_NAME => {
            let Some(data) = task.read(arg, NAME_LEN) else { return Ok(EFAULT) };
            state.name = data.try_into().unwrap_or([0; NAME_LEN as usize]);
            Ok(0)
        }
        PR_GET_NAME => {
            let name = state.name;
            write_out(task, arg, &name)
        }
        PR_SET_NO_NEW_PRIVS => {
            state.no_new_privs = 1;
            Ok(0)
        }
        PR_GET_NO_NEW_PRIVS => Ok(state.no_new_privs as i64),
        _ => Ok(EINVAL),
    }
}

fn getrandom(task: &mut Task, buf: u64, len: u64, flags: u64) -> Result<i64, i32> {
    if flags & !(GRND_NONBLOCK | GRND_RANDOM | GRND_INSECURE) != 0 {
        return Ok(EINVAL);
    }
    if len == 0 {
        return Ok(0);
    }
    let len = len.min(READ_MAX);
    let mut data = Vec::new();
    if data.try_reserve(len as usize).is_err() {
        return Ok(syscall::ENOMEM);
    }
    data.resize(len as usize, 0);
    calls::getrandom(&mut data);
    Ok(if task.write(buf, &data) { len as i64 } else { EFAULT })
}

fn sigaction(task: &mut Task, state: &mut State, sig: u64, act: u64, old: u64) -> Result<i64, i32> {
    if old != 0 {
        let value = state.sigactions.iter().find(|(s, _)| *s == sig).map_or([0; SIGACTION as usize], |(_, a)| *a);
        if !task.write(old, &value) {
            return Ok(EFAULT);
        }
    }
    if act != 0 {
        let Some(data) = task.read(act, SIGACTION) else { return Ok(EFAULT) };
        let entry = data.try_into().unwrap_or([0; SIGACTION as usize]);
        match state.sigactions.iter_mut().find(|(s, _)| *s == sig) {
            Some((_, saved)) => *saved = entry,
            None => state.sigactions.push((sig, entry)),
        }
    }
    Ok(0)
}

fn rt_sigprocmask(task: &mut Task, state: &mut State, how: u64, set: u64, old: u64, size: u64) -> Result<i64, i32> {
    if size != SIGSET || how > 2 {
        return Ok(EINVAL);
    }
    if old != 0 && !task.write(old, &state.sigmask) {
        return Ok(EFAULT);
    }
    if set != 0 {
        let Some(data) = task.read(set, SIGSET) else { return Ok(EFAULT) };
        state.sigmask = match how {
            0 => core::array::from_fn(|i| state.sigmask[i] | data[i]),
            1 => core::array::from_fn(|i| state.sigmask[i] & !data[i]),
            _ => data.try_into().unwrap_or([0; SIGSET as usize]),
        };
    }
    Ok(0)
}

fn retrying(table: &mut files::Table, f: impl FnOnce(&mut files::Table, &mut Option<u64>) -> i64) -> Result<i64, i32> {
    let mut retry = table.retry_until.take();
    let v = f(table, &mut retry);
    table.retry_until = if v == files::BLOCK { retry } else { None };
    Ok(v)
}

pub(super) fn refuse(name: &str, number: u64, unknown: &mut Vec<u64>) -> i64 {
    if !unknown.contains(&number) {
        unknown.push(number);
        println!("{name}: unknown system call {number}");
    }
    ENOSYS
}

fn dirfd(value: u64) -> i64 {
    value as u32 as i32 as i64
}

pub(super) fn path_of(task: &Task, ptr: u64) -> Option<String> {
    if ptr == 0 {
        return None;
    }
    let mut raw = Vec::new();
    let mut at = ptr;
    loop {
        let byte = task.read(at, 1)?;
        if byte[0] == 0 {
            break;
        }
        if raw.len() > PATH_MAX {
            return None;
        }
        raw.push(byte[0]);
        at += 1;
    }
    String::from_utf8(raw).ok()
}

fn nanosleep(ctx: &mut Ctx, task: &Task, req: u64) -> Result<i64, i32> {
    let Some(timespec) = task.read(req, TIMESPEC) else { return Ok(EFAULT) };
    let Some(us) = syscall::duration_us(&timespec) else { return Ok(EINVAL) };
    ctx.sleep_until(timer::deadline_us(us));
    if ctx.interrupted { Err(ctx.end(0)) } else { Ok(0) }
}

fn clock_gettime(task: &mut Task, id: u64, tp: u64) -> i64 {
    match syscall::clock(id) {
        Some(timespec) if task.write(tp, &timespec) => 0,
        Some(_) => EFAULT,
        None => EINVAL,
    }
}

pub(super) fn fault(task: &mut Task, kind: u64) -> (String, i32) {
    if kind != KIND_SYNC_EL0 {
        return (format!("{} exception", exception::kind_name(kind)), SIGBUS);
    }
    let (esr, far) = (task.regs().esr, task.regs().far);
    let rw = if esr & ISS_WRITE != 0 { "writing" } else { "reading" };
    match esr >> 26 {
        EC_DATA_ABORT if esr & 0x3f == DFSC_ALIGNMENT => (format!("misaligned access {rw} {far:#x}"), SIGBUS),
        EC_DATA_ABORT if task.in_guard(far) => (format!("stack overflow ({rw} {far:#x})"), SIGSEGV),
        EC_DATA_ABORT => (format!("data abort {rw} {far:#x}"), SIGSEGV),
        EC_INSTRUCTION_ABORT => (format!("instruction abort fetching {far:#x}"), SIGSEGV),
        EC_UNKNOWN => (String::from("undefined instruction"), SIGILL),
        EC_ILLEGAL_STATE => (String::from("illegal execution state"), SIGILL),
        EC_SYSTEM_REGISTER => (String::from("system register access"), SIGILL),
        EC_PC_ALIGNMENT => (String::from("misaligned pc"), SIGBUS),
        EC_SP_ALIGNMENT => (String::from("misaligned stack pointer"), SIGBUS),
        EC_FP => (String::from("floating-point exception"), SIGFPE),
        EC_SERROR => (String::from("SError"), SIGBUS),
        EC_BRK => (String::from("breakpoint"), SIGTRAP),
        ec => (format!("exception class {ec:#x}"), SIGILL),
    }
}
