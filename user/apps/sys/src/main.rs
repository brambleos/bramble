#![no_std]
#![no_main]

use rt::{CLOCK_MONOTONIC, CLOCK_REALTIME, EBADF, EFAULT, EINVAL, ENOSYS, ENOTTY, SYS_CLOCK_GETTIME, SYS_NANOSLEEP, Timespec};

const READ_ONLY: &str = "read-only text";
const UNKNOWN: [u64; 4] = [1000, 5000, 1000, 0];

fn sleep(tv_sec: i64, tv_nsec: i64) -> i64 {
    rt::nanosleep(&Timespec { tv_sec, tv_nsec }, None)
}

fn now(clock: u64) -> Timespec {
    let mut t = Timespec::default();
    rt::clock_gettime(clock, &mut t);
    t
}

fn checks() -> [(&'static str, i64, i64); 12] {
    let msg = b"x";
    [
        ("write to fd 3", rt::write(3, msg.as_ptr(), 1), EBADF),
        ("write to fd 9", rt::write(9, msg.as_ptr(), 1), EBADF),
        ("write from a null pointer", rt::write(rt::STDOUT, core::ptr::null(), 1), EFAULT),
        ("nanosleep with tv_nsec 1000000000", sleep(0, 1_000_000_000), EINVAL),
        ("nanosleep with tv_nsec -1", sleep(0, -1), EINVAL),
        ("nanosleep with tv_sec -1", sleep(-1, 0), EINVAL),
        ("nanosleep from a null pointer", rt::syscall(SYS_NANOSLEEP, 0, 0, 0), EFAULT),
        ("nanosleep for 0", sleep(0, 0), 0),
        ("clock_gettime of clock 99", rt::clock_gettime(99, &mut Timespec::default()), EINVAL),
        ("clock_gettime into a null pointer", rt::syscall(SYS_CLOCK_GETTIME, CLOCK_MONOTONIC, 0, 0), EFAULT),
        ("clock_gettime into read-only memory", rt::syscall(SYS_CLOCK_GETTIME, CLOCK_MONOTONIC, READ_ONLY.as_ptr() as u64, 0), EFAULT),
        ("clock_gettime of CLOCK_REALTIME", rt::clock_gettime(CLOCK_REALTIME, &mut Timespec::default()), 0),
    ]
}

fn fds_and_futex() -> bool {
    let mut ok = true;
    let mut report = |what: &str, got: i64, want: i64, ok: &mut bool| {
        if got != want {
            rt::println!("sys: {what} returned {got}, expected {want}");
            *ok = false;
        }
    };
    report("close of fd 9", rt::close(9), EBADF, &mut ok);
    let dup = rt::dup(1);
    report("dup of fd 1", if dup < 0 { dup } else { 0 }, 0, &mut ok);
    report("dup3 of fd 1 onto fd 7", rt::dup3(1, 7, 0), 7, &mut ok);
    report("close of fd 7", rt::close(7), 0, &mut ok);
    report("close of fd 7 again", rt::close(7), EBADF, &mut ok);
    report("fcntl F_GETFD", rt::fcntl(1, rt::F_GETFD, 0), 0, &mut ok);
    report("fcntl with an unknown command", rt::fcntl(1, 99, 0), EINVAL, &mut ok);
    report("ioctl with an unknown request", rt::ioctl(1, 0x1234, 0), ENOTTY, &mut ok);
    let mut size = [0u8; 8];
    report("ioctl TIOCGWINSZ", rt::ioctl(1, rt::TIOCGWINSZ, size.as_mut_ptr() as u64), 0, &mut ok);
    let (cols, rows) = (u16::from_le_bytes([size[2], size[3]]), u16::from_le_bytes([size[0], size[1]]));
    if cols == 0 || rows == 0 {
        rt::println!("sys: the terminal size is {cols}x{rows}");
        ok = false;
    }
    let mut termios = [0u8; 36];
    report("ioctl TCGETS", rt::ioctl(1, rt::TCGETS, termios.as_mut_ptr() as u64), 0, &mut ok);
    let mut poll = [rt::PollFd { fd: 1, events: rt::POLLOUT, revents: 0 }];
    report("ppoll on fd 1", rt::ppoll(&mut poll, Some(&rt::Timespec::from_us(10_000))), 1, &mut ok);
    if poll[0].revents & rt::POLLOUT == 0 {
        rt::println!("sys: ppoll did not report POLLOUT on fd 1");
        ok = false;
    }
    let mut poll = [rt::PollFd { fd: 1, events: rt::POLLIN, revents: 0 }];
    report("ppoll on fd 1 without POLLIN", rt::ppoll(&mut poll, Some(&rt::Timespec::from_us(10_000))), 0, &mut ok);
    let word = 7u32;
    report("futex wait on a wrong value", rt::futex(&word, rt::FUTEX_WAIT, 8, Some(&rt::Timespec::from_us(10_000))), rt::EAGAIN, &mut ok);
    report("futex wait that times out", rt::futex(&word, rt::FUTEX_WAIT, 7, Some(&rt::Timespec::from_us(10_000))), rt::ETIMEDOUT, &mut ok);
    report("futex wake", rt::futex(&word, rt::FUTEX_WAKE, 1, None), 0, &mut ok);
    let mut buf = [0u8; 8];
    let mut iov = [rt::IoVec::new(&mut buf)];
    report("readv of zero bytes", rt::readv(0, &mut iov[..0]), 0, &mut ok);
    ok
}

fn clocks() -> bool {
    let wall = now(CLOCK_REALTIME);
    let before = now(CLOCK_MONOTONIC);
    sleep(0, 10_000_000);
    let after = now(CLOCK_MONOTONIC);
    let slept = after.as_us() - before.as_us();
    let ok = wall.tv_sec > 1_600_000_000 && (0..1_000_000_000).contains(&wall.tv_nsec) && slept >= 10_000;
    if !ok {
        rt::println!("sys: realtime {}.{:09}, slept {slept} us for 10000", wall.tv_sec, wall.tv_nsec);
    }
    ok
}

#[unsafe(no_mangle)]
extern "C" fn main() -> i32 {
    let mut ok = true;
    for (what, got, want) in checks() {
        if got != want {
            rt::println!("sys: {what} returned {got}, expected {want}");
            ok = false;
        }
    }
    for n in UNKNOWN {
        let got = rt::syscall(n, 0, 0, 0);
        if got != ENOSYS {
            rt::println!("sys: system call {n} returned {got}, expected {ENOSYS}");
            ok = false;
        }
    }
    if ok && fds_and_futex() && clocks() {
        rt::println!("sys ok");
        rt::exit_group(0)
    }
    1
}
