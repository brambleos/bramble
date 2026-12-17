// The kernel's x86_64 signal-frame module, compiled straight into the host
// crate so the tests exercise the real code, not a copy.
#[path = "../../../src/arch/x86_64/signal.rs"]
mod kernel_signal;

use std::collections::HashMap;

use super::linux_abi::{
    translate, Call, Special, AT_FDCWD, AT_SYMLINK_NOFOLLOW, CREAT_FLAGS, F_GETFL,
    F_SETFL, FORK_FLAGS, O_DIRECTORY, O_DIRECT, O_LARGEFILE, O_NOFOLLOW, USIG_SIZE,
    VFORK_FLAGS, CLASSIFY, oflags_to_arm, oflags_to_x86,
};

const X86: &str = "/opt/homebrew/Cellar/zig/0.17.1/lib/zig/libc/include/x86_64-linux-musl/bits/syscall.h";
const ARM: &str = "/opt/homebrew/Cellar/zig/0.17.1/lib/zig/libc/include/aarch64-linux-musl/bits/syscall.h";

fn parse(path: &str) -> HashMap<String, u64> {
    let mut out = HashMap::new();
    for line in std::fs::read_to_string(path).unwrap().lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        // Only the plain `#define __NR_name 0` / `#define SYS_name 0` form
        // carries a number; the SYS_ macro form does not.
        if parts.len() == 3 && parts[1].starts_with(|c: char| c.is_ascii_alphanumeric()) {
            let name = parts[1].strip_prefix("__NR_").or_else(|| parts[1].strip_prefix("SYS_"));
            let Some(name) = name else {
                continue;
            };
            let Ok(nr) = parts[2].parse::<u64>() else {
                continue;
            };
            assert_eq!(out.insert(name.to_string(), nr), None, "duplicate {name} in {path}");
        }
    }
    out
}

/// The common names `translate` must not pass through unchanged: their
/// structures or argument order differ between the arches (clone aside,
/// covered by its own test).
const EXCEPTIONS: [&str; 10] = [
    "rt_sigreturn",
    "rt_sigaction",
    "fstat",
    "newfstatat",
    "epoll_ctl",
    "epoll_pwait",
    "epoll_pwait2",
    "openat2",
    "semctl",
    "gettimeofday",
];

/// No arm64 name is missing from x86_64: every arm64 call has a
/// same-named x86_64 counterpart in the table.
#[test]
fn every_arm64_call_has_an_x86_name() {
    let (x, a) = (parse(X86), parse(ARM));
    assert_eq!(x.len(), 363, "x86_64 call count");
    assert_eq!(a.len(), 306, "arm64 call count");
    for name in a.keys() {
        assert!(x.contains_key(name), "arm64 {name} has no x86_64 name");
    }
}

/// Every common name outside the exception list translates to the direct
/// arm64 number with the arguments unchanged.
#[test]
fn common_calls_are_direct() {
    let (x, a) = (parse(X86), parse(ARM));
    for (name, xn) in &x {
        if name == "clone" || EXCEPTIONS.contains(&name.as_str()) {
            continue;
        }
        let Some(an) = a.get(name) else {
            continue; // x86-only: covered by the dedicated tests below.
        };
        // With zero arguments the O_ flag conversion is the identity, so
        // openat / open_by_handle_at / fanotify_init / fcntl verify here
        // too; their conversions are tested with real flags below.
        match translate(*xn, [0; 6]) {
            Call::Arm(n, args) => {
                assert_eq!(n, *an, "{name}: {xn} -> {n}, want {an}");
                assert_eq!(args, [0; 6], "{name}: arguments must pass through");
            }
            other => panic!("{name} ({xn}) should be a direct translation, got {other:?}"),
        }
    }
}

#[test]
fn clone_reorders_child_tid_and_tls() {
    // x86_64: (flags, stack, parent_tid, child_tid, tls);
    // arm64:  (flags, stack, parent_tid, tls, child_tid).
    assert_eq!(
        translate(56, [7, 8, 9, 10, 11, 0]),
        Call::Arm(220, [7, 8, 9, 11, 10, 0]),
    );
}

#[test]
fn open_is_openat_at_fdcwd() {
    assert_eq!(
        translate(2, [0x1000, 0o644, 0, 0, 0, 0]),
        Call::Arm(56, [AT_FDCWD, 0x1000, 0o644, 0, 0, 0]),
    );
}

#[test]
fn creat_passes_the_mode() {
    assert_eq!(
        translate(85, [0x1000, 0o644, 0, 0, 0, 0]),
        Call::Arm(56, [AT_FDCWD, 0x1000, CREAT_FLAGS, 0o644, 0, 0]),
    );
}

#[test]
fn at_fdcwd_is_minus_100() {
    assert_eq!(AT_FDCWD as i64, -100);
    assert_eq!(USIG_SIZE, 8);
}

#[test]
fn oflags_round_trip() {
    // Each of the four differing bits, alone and all together.
    for (x86, arm) in [
        (O_DIRECT, 0x10000),
        (O_LARGEFILE, 0x20000),
        (O_DIRECTORY, 0x4000),
        (O_NOFOLLOW, 0x8000),
        (O_DIRECT | O_LARGEFILE | O_DIRECTORY | O_NOFOLLOW, 0x3C000),
    ] {
        assert_eq!(oflags_to_arm(x86), arm);
        assert_eq!(oflags_to_x86(arm), x86);
    }
    // O_TMPFILE carries O_DIRECTORY in its value on each arch
    // (x86_64 020200000 = 0x410000, arm64 020040000 = 0x404000).
    assert_eq!(oflags_to_arm(0x410000), 0x404000);
    assert_eq!(oflags_to_x86(0x404000), 0x410000);
    // Untouched bits pass through.
    assert_eq!(oflags_to_arm(0o644 | O_DIRECTORY | O_NOFOLLOW), 0o644 | 0x4000 | 0x8000);
}

#[test]
fn open_openat_convert_the_flags() {
    let flags = O_DIRECTORY | O_NOFOLLOW;
    let arm = 0x4000 | 0x8000;
    assert_eq!(
        translate(2, [0x1000, flags, 0, 0, 0, 0]),
        Call::Arm(56, [AT_FDCWD, 0x1000, arm, 0, 0, 0]),
    );
    assert_eq!(
        translate(257, [7, 0x1000, flags, 0, 0, 0]),
        Call::Arm(56, [7, 0x1000, arm, 0, 0, 0]),
    );
    assert_eq!(
        translate(304, [7, 0x1000, flags, 0, 0, 0]),
        Call::Arm(265, [7, 0x1000, arm, 0, 0, 0]),
    );
    assert_eq!(
        translate(300, [4, flags, 0, 0, 0, 0]),
        Call::Arm(262, [4, arm, 0, 0, 0, 0]),
    );
}

#[test]
fn fcntl_translates_only_the_fl_commands() {
    assert_eq!(translate(72, [9, F_GETFL, 0, 0, 0, 0]), Call::Special(Special::FcntlGetfl(9)));
    assert_eq!(
        translate(72, [9, F_SETFL, O_DIRECT | O_LARGEFILE, 0, 0, 0]),
        Call::Arm(25, [9, F_SETFL, 0x10000 | 0x20000, 0, 0, 0]),
    );
    assert_eq!(translate(72, [9, 1, 0, 0, 0, 0]), Call::Arm(25, [9, 1, 0, 0, 0, 0])); // F_GETFD passes through
}

#[test]
fn openat2_and_semctl_are_special() {
    assert_eq!(
        translate(437, [AT_FDCWD, 0x1000, 144, 0, 0, 0]),
        Call::Special(Special::Openat2(AT_FDCWD, 0x1000, 144)),
    );
    assert_eq!(
        translate(66, [2, 1, 0, 0x1000, 0, 0]),
        Call::Special(Special::Semctl(2, 1, 0, 0x1000)),
    );
}

#[test]
fn stat_lstat_fstat_are_special() {
    assert_eq!(
        translate(4, [0x1000, 0x2000, 0, 0, 0, 0]),
        Call::Special(Special::Newfstatat(AT_FDCWD, 0x1000, 0x2000, 0)),
    );
    assert_eq!(
        translate(6, [0x1000, 0x2000, 0, 0, 0, 0]),
        Call::Special(Special::Newfstatat(AT_FDCWD, 0x1000, 0x2000, AT_SYMLINK_NOFOLLOW)),
    );
    assert_eq!(translate(5, [7, 0x2000, 0, 0, 0, 0]), Call::Special(Special::Fstat(7, 0x2000)));
}

#[test]
fn fork_and_vfork_are_clones() {
    assert_eq!(translate(57, [0; 6]), Call::Arm(220, [FORK_FLAGS, 0, 0, 0, 0, 0]));
    assert_eq!(translate(58, [0; 6]), Call::Arm(220, [VFORK_FLAGS, 0, 0, 0, 0, 0]));
}

#[test]
fn dup2_is_dup3_or_a_special() {
    assert_eq!(translate(33, [1, 2, 0, 0, 0, 0]), Call::Arm(24, [1, 2, 0, 0, 0, 0]));
    assert_eq!(translate(33, [3, 3, 0, 0, 0, 0]), Call::Special(Special::Dup2(3)));
}

#[test]
fn poll_and_select_split_on_the_timeout() {
    // x86_64 poll(fds, nfds, int ms): negative is an infinite wait.
    assert_eq!(translate(7, [0x1000, 2, u32::MAX as u64, 0, 0, 0]), Call::Arm(73, [0x1000, 2, 0, 0, 0, 0]));
    // Zero is "return at once", a 0 ms timespec, not a NULL one.
    assert_eq!(
        translate(7, [0x1000, 2, 0, 0, 0, 0]),
        Call::Special(Special::Poll(0x1000, 2, 0)),
    );
    assert_eq!(
        translate(7, [0x1000, 2, 500, 0, 0, 0]),
        Call::Special(Special::Poll(0x1000, 2, 500)),
    );
    assert_eq!(
        translate(23, [2, 0x1000, 0x2000, 0x3000, 0, 0]),
        Call::Arm(72, [2, 0x1000, 0x2000, 0x3000, 0, 0]),
    );
    assert_eq!(
        translate(23, [2, 0x1000, 0x2000, 0x3000, 0x4000, 0]),
        Call::Special(Special::Select(2, 0x1000, 0x2000, 0x3000, 0x4000)),
    );
}

#[test]
fn signalfd_is_signalfd4() {
    // The user sigset is 8 bytes on both arches; the callee rejects a bad len.
    assert_eq!(
        translate(282, [4, 0x1000, USIG_SIZE, 0, 0, 0]),
        Call::Arm(74, [4, 0x1000, USIG_SIZE, 0, 0, 0]),
    );
}

#[test]
fn epoll_create_and_eventfd_take_no_flags() {
    assert_eq!(translate(213, [64, 0, 0, 0, 0, 0]), Call::Arm(20, [0, 0, 0, 0, 0, 0]));
    assert_eq!(translate(284, [5, 0, 0, 0, 0, 0]), Call::Arm(19, [5, 0, 0, 0, 0, 0]));
}

#[test]
fn the_epoll_family() {
    assert_eq!(
        translate(233, [5, 1, 9, 0x1000, 0, 0]),
        Call::Special(Special::EpollCtl(5, 1, 9, 0x1000)),
    );
    assert_eq!(
        translate(232, [5, 0x1000, 3, 0x2000, 0, 0]),
        Call::Special(Special::EpollWait(5, 0x1000, 3, 0x2000)),
    );
    assert_eq!(
        translate(281, [5, 0x1000, 3, 0x2000, 0, 0]),
        Call::Special(Special::EpollPwait(5, 0x1000, 3, 0x2000, 0, 0)),
    );
    assert_eq!(
        translate(441, [5, 0x1000, 3, 0, 0x2000, 0]),
        Call::Special(Special::EpollPwait2(5, 0x1000, 3, 0, 0x2000, 0)),
    );
}

#[test]
fn the_x86_only_specials() {
    assert_eq!(
        translate(158, [1, 0x1000, 0, 0, 0, 0]),
        Call::Special(Special::ArchPrctl(1, 0x1000)),
    );
    assert_eq!(translate(172, [3, 0, 0, 0, 0, 0]), Call::Special(Special::Iopl(3)));
    assert_eq!(
        translate(173, [0x10, 256, 0, 0, 0, 0]),
        Call::Special(Special::Ioperm(0x10, 256)),
    );
    assert_eq!(
        translate(154, [0, 5, 0x1000, 0, 0, 0]),
        Call::Special(Special::ModifyLdt(0, 5, 0x1000)),
    );
    assert_eq!(
        translate(15, [0x1000, 0, 0, 0, 0, 0]),
        Call::Special(Special::RtSigreturn(0x1000)),
    );
    assert_eq!(
        translate(13, [17, 0x1000, 0x2000, 0, 0, 0]),
        Call::Special(Special::RtSigaction(17, 0x1000, 0x2000)),
    );
    assert_eq!(
        translate(78, [3, 0x1000, 1024, 0, 0, 0]),
        Call::Special(Special::Getdents(3, 0x1000, 1024)),
    );
    assert_eq!(translate(201, [0x1000, 0, 0, 0, 0, 0]), Call::Special(Special::Time(0x1000)));
    assert_eq!(translate(37, [30, 0, 0, 0, 0, 0]), Call::Special(Special::Alarm(30)));
}

/// The removed and x86-only calls with no arm64 equivalent are all
/// NoSys, and so is a number outside the table.
#[test]
fn the_nosys_set() {
    for nr in [
        134, 136, 139, 156, 174, 177, 178, 181, 182, 183, 184, 185, 205, 211, 214, 215, 236, 447,
    ] {
        assert_eq!(translate(nr, [0; 6]), Call::NoSys, "x86 {nr}");
    }
    assert_eq!(translate(500, [0; 6]), Call::NoSys);
}

/// Bramble's private system calls pass through unchanged, same number on
/// both arches; numbers outside the table and just below the range are
/// still NoSys. 1024 is the shell-run call, the first private number: a
/// program without the shell permission must get the kernel's EPERM for it,
/// not ENOSYS from the translation.
#[test]
fn private_calls_pass_through_unchanged() {
    assert_eq!(translate(1024, [1, 2, 3, 4, 5, 6]), Call::Arm(1024, [1, 2, 3, 4, 5, 6]));
    assert_eq!(translate(1025, [1, 2, 3, 4, 5, 6]), Call::Arm(1025, [1, 2, 3, 4, 5, 6]));
    assert_eq!(translate(1048, [1, 2, 3, 4, 5, 6]), Call::Arm(1048, [1, 2, 3, 4, 5, 6]));
    assert_eq!(translate(2047, [0; 6]), Call::Arm(2047, [0; 6]));
    assert_eq!(translate(500, [0; 6]), Call::NoSys);
    assert_eq!(translate(1023, [0; 6]), Call::NoSys);
    assert_eq!(translate(2048, [0; 6]), Call::NoSys);
}

use super::linux_abi::*;

fn arm_stat() -> [u8; ARM_STAT_SIZE] {
    let mut s = [0u8; ARM_STAT_SIZE];
    let put = |s: &mut [u8; ARM_STAT_SIZE], off: usize, v: u64| {
        s[off..off + 8].copy_from_slice(&v.to_le_bytes());
    };
    put(&mut s, 0, 0x1122334455667788); // st_dev
    put(&mut s, 8, 99); // st_ino
    put(&mut s, 16, 0o100755); // st_mode
    put(&mut s, 20, 7); // st_nlink
    put(&mut s, 24, 1000); // st_uid
    put(&mut s, 28, 100); // st_gid
    put(&mut s, 32, 0x1234); // st_rdev
    put(&mut s, 48, (-5i64) as u64); // st_size
    put(&mut s, 56, 4096); // st_blksize (32-bit)
    put(&mut s, 64, 128); // st_blocks (after __pad2)
    put(&mut s, 72, 1); put(&mut s, 80, 2_000_000); // atim
    put(&mut s, 88, 3); put(&mut s, 96, 4_000_000); // mtim
    put(&mut s, 104, 5); put(&mut s, 112, 6_000_000); // ctim
    s
}

#[test]
// The struct-layout table below is compiled ground truth: sizeof/offsetof of
// each struct in musl (zig 0.17.1's vendored musl, the libc every translated
// binary links) for both x86_64-linux-musl and aarch64-linux-musl, probed
// with `zig cc -target <t> -c` and read out of the object's constant pool.
// Anything marked "same" needs no adapter conversion for the direct calls;
// the two "DIFFER" rows are the only converted structs (stat, epoll_event),
// covered by stat_conversion_layout and epoll_event_both_directions.
#[test]
fn compiled_struct_layout_table() {
    // (struct, x86_64 size, arm64 size, converted)
    let table: &[(&str, u64, u64, bool)] = &[
        ("struct stat", 144, 128, true),
        ("struct statfs", 120, 120, false),
        ("struct rlimit", 16, 16, false),
        ("struct timespec", 16, 16, false),
        ("struct itimerval", 32, 32, false),
        ("struct sigevent", 64, 64, false),
        ("siginfo_t", 128, 128, false),
        ("struct sigaction", 152, 152, false),
        ("struct epoll_event", 12, 16, true),
        ("struct msghdr", 56, 56, false),
        ("struct cmsghdr", 16, 16, false),
        ("struct sockaddr_in", 16, 16, false),
        ("struct sockaddr_in6", 28, 28, false),
        ("struct sockaddr_un", 110, 110, false),
        ("struct termios", 60, 60, false),
        ("struct utsname", 390, 390, false),
        ("struct dirent (userspace)", 280, 280, false),
        ("struct pollfd", 8, 8, false),
        ("struct sched_param", 48, 48, false),
        ("struct msgbuf", 16, 16, false),
        ("struct shmid_ds", 112, 112, false),
    ];
    for (name, x, a, conv) in table {
        if !conv {
            assert_eq!(x, a, "{name} differs between the ABIs but has no converter");
        }
    }
    let stat = table.iter().find(|t| t.0 == "struct stat").unwrap();
    assert_ne!(stat.1, stat.2, "stat is the converted struct");
    let ev = table.iter().find(|t| t.0 == "struct epoll_event").unwrap();
    assert_ne!(ev.1, ev.2, "epoll_event is the converted struct");
    // the adapter's own constants must agree with the compiled sizes
    assert_eq!(X86_STAT_SIZE as u64, 144);
    assert_eq!(ARM_STAT_SIZE as u64, 128);
    assert_eq!(X86_EPOLL_EVENT_SIZE as u64, 12);
    assert_eq!(ARM_EPOLL_EVENT_SIZE as u64, 16);
    assert_eq!(TIMEVAL_SIZE as u64, 16);
    assert_eq!(TIMESPEC_SIZE as u64, 16);
    assert_eq!(X86_UTIMBUF_SIZE as u64, 16);
    assert_eq!(X86_RT_SIGFRAME_SIZE as u64, 792);
}

#[test]
fn compiled_stat_field_offsets() {
    // Compiled offsetof for struct stat, both ABIs (zig 0.17.1 musl).
    // Compiled offsetof, zig 0.17.1 musl, both ABIs (the only differences
    // are the middle fields):
    // x86_64: dev 0, ino 8, nlink(u64) 16, mode(u32) 24, uid 28,
    //         gid 32, __pad0 36, rdev(u32) 40, size 48, blksize 56, blocks 64,
    //         atim 72, mtim 88, ctim 104, __unused 120..144.
    // arm64:  dev 0, ino 8, mode(u32) 16, nlink(u32) 20, uid 24,
    //         gid 28, rdev(u32) 32, __pad 40..48, size 48, blksize 56, blocks
    //         64, atim 72, mtim 88, ctim 104, __unused 120..128.
    let s = arm_stat();
    assert_eq!(&s[16..20], &0o100755u32.to_le_bytes(), "arm mode at 16");
    assert_eq!(&s[20..24], &7u32.to_le_bytes(), "arm nlink at 20");
    let d = stat_arm_to_x86(&s);
    assert_eq!(&d[16..20], &7u32.to_le_bytes(), "x86 nlink at 16");
    assert_eq!(&d[20..24], &[0, 0, 0, 0], "x86 nlink is 64-bit: zero upper");
    assert_eq!(&d[24..28], &0o100755u32.to_le_bytes(), "x86 mode at 24");
    assert_eq!(&d[28..32], &1000u32.to_le_bytes(), "x86 uid at 28");
    assert_eq!(&d[32..36], &100u32.to_le_bytes(), "x86 gid at 32");
    assert_eq!(&d[40..44], &0x1234u32.to_le_bytes(), "x86 rdev at 40");
    // blksize and blocks sit at 56/64 on both ABIs - identity, no swap
    assert_eq!(&d[56..60], &4096u32.to_le_bytes(), "x86 blksize at 56");
    assert_eq!(&d[64..72], &128u64.to_le_bytes(), "x86 blocks at 64");
}

#[test]
fn stat_conversion_layout() {
    let d = stat_arm_to_x86(&arm_stat());
    let get8 = |d: &[u8; X86_STAT_SIZE], off: usize| -> u64 {
        u64::from_le_bytes(d[off..off + 8].try_into().unwrap())
    };
    let get4 = |d: &[u8; X86_STAT_SIZE], off: usize| -> u64 {
        u32::from_le_bytes(d[off..off + 4].try_into().unwrap()) as u64
    };
    assert_eq!(get8(&d, 0), 0x1122334455667788); // st_dev
    assert_eq!(get8(&d, 8), 99); // st_ino
    assert_eq!(get4(&d, 16), 7); // st_nlink before mode
    assert_eq!(get4(&d, 24), 0o100755); // st_mode
    assert_eq!(get4(&d, 28), 1000);
    assert_eq!(get4(&d, 32), 100);
    assert_eq!(&d[36..40], &[0, 0, 0, 0]); // __pad0
    assert_eq!(get4(&d, 40), 0x1234);
    assert_eq!(i64::from_le_bytes(d[48..56].try_into().unwrap()), -5);
    assert_eq!(get4(&d, 56), 4096);
    assert_eq!(get8(&d, 64), 128);
    assert_eq!(get8(&d, 72), 1);
    assert_eq!(get8(&d, 80), 2_000_000);
    assert_eq!(get8(&d, 104), 5);
    assert_eq!(get8(&d, 112), 6_000_000);
    assert_eq!(&d[120..144], &[0; 24]); // three reserved longs
}

#[test]
fn stat_roundtrip() {
    let s = arm_stat();
    assert_eq!(stat_x86_to_arm(&stat_arm_to_x86(&s)), s);
}

#[test]
fn epoll_event_both_directions() {
    let mut e = [0u8; X86_EPOLL_EVENT_SIZE];
    e[0..4].copy_from_slice(&9u32.to_le_bytes()); // EPOLLIN|EPOLLOUT
    e[4..12].copy_from_slice(&0xdeadbeef1234u64.to_le_bytes());
    let a = epoll_event_x86_to_arm(&e);
    assert_eq!(u64::from_le_bytes(a[0..8].try_into().unwrap()), 9);
    assert_eq!(u64::from_le_bytes(a[8..16].try_into().unwrap()), 0xdeadbeef1234);
    assert_eq!(epoll_event_arm_to_x86(&a), e);
}

#[test]
fn dirent64_to_linux_dirent_layout() {
    // dirent64: ino(8) off(8) reclen(2) type(1) name@19, NUL, padding.
    let mut rec = [0u8; 32];
    rec[0..8].copy_from_slice(&5u64.to_le_bytes());
    rec[8..16].copy_from_slice(&9u64.to_le_bytes());
    rec[16..18].copy_from_slice(&32u16.to_le_bytes()); // 20 + 5 + 1, 8-aligned
    rec[18] = 8; // DT_REG
    rec[19..24].copy_from_slice(b"hello"); // NUL at 24, padding to 32
    let mut dst = [0u8; 64];
    let n = dirent64_to_linux_dirent(&rec, &mut dst);
    // x86_64 linux_dirent: ino@0 off@8 reclen@16 name@18 NUL padding type.
    assert_eq!(n, 32); // 18 + 5 + 2, 8-aligned
    assert_eq!(u64::from_le_bytes(dst[0..8].try_into().unwrap()), 5);
    assert_eq!(u64::from_le_bytes(dst[8..16].try_into().unwrap()), 9);
    assert_eq!(u16::from_le_bytes([dst[16], dst[17]]), 32);
    assert_eq!(&dst[18..23], b"hello");
    assert_eq!(dst[23], 0, "NUL after the name");
    for i in 24..31 {
        assert_eq!(dst[i], 0, "padding byte {i}");
    }
    assert_eq!(dst[31], 8, "d_type is the last byte of the record");
    assert_eq!(dirent64_to_linux_dirent(&rec, &mut [0u8; 31]), 0); // does not fit
    assert_eq!(dirent64_to_linux_dirent(&rec, &mut [0u8; 20]), 0); // too small
    assert_eq!(dirent64_to_linux_dirent(&rec[..8], &mut dst), 0); // short src
}

#[test]
fn dirent64_to_linux_dirent_all_lengths() {
    // Every name length the kernel can produce: the wire record must have
    // the name at 18, a NUL, zero padding, the type in the last byte, and
    // a reclen that is an 8-multiple of 18 + strlen + 2.
    for len in 1..=255usize {
        let src_reclen = (20 + len + 7) & !7;
        let mut src = [0u8; 288];
        src[0..8].copy_from_slice(&(len as u64).to_le_bytes());
        src[8..16].copy_from_slice(&(len as u64 * 3).to_le_bytes());
        src[16..18].copy_from_slice(&(src_reclen as u16).to_le_bytes());
        src[18] = 4; // DT_DIR
        let mut name = [0u8; 255];
        for (i, c) in name.iter_mut().enumerate().take(len) {
            *c = b'a' + (i % 26) as u8;
        }
        src[19..19 + len].copy_from_slice(&name[..len]); // NUL + padding stay zero
        let mut dst = [0u8; 352];
        let n = dirent64_to_linux_dirent(&src[..src_reclen], &mut dst);
        assert_eq!(n, (20 + len + 7) & !7, "reclen for len {len}");
        assert_eq!(n % 8, 0, "reclen is an 8-multiple");
        assert_eq!(u64::from_le_bytes(dst[0..8].try_into().unwrap()), len as u64);
        assert_eq!(u64::from_le_bytes(dst[8..16].try_into().unwrap()), len as u64 * 3);
        assert_eq!(u16::from_le_bytes([dst[16], dst[17]]), n as u16);
        assert_eq!(&dst[18..18 + len], &name[..len], "name at 18 for len {len}");
        assert_eq!(dst[18 + len], 0, "NUL after the name");
        for i in 19 + len..n - 1 {
            assert_eq!(dst[i], 0, "padding {i} for len {len}");
        }
        assert_eq!(dst[n - 1], 4, "type in the last byte");
    }
}

#[test]
fn semctl_stat_wire_to_userspace() {
    // The kernel's 88-byte generic semid64_ds to the 104-byte x86_64
    // semid_ds of musl's arch/x86_64/bits/sem.h.
    assert_eq!(X86_SEMID_DS_SIZE, 104);
    let mut a = [0u8; SEMCTL_STAT_WIRE];
    a[0..4].copy_from_slice(&0x1234u32.to_le_bytes()); // key (i32)
    a[4..8].copy_from_slice(&1000u32.to_le_bytes()); // uid
    a[8..12].copy_from_slice(&100u32.to_le_bytes()); // gid
    a[12..16].copy_from_slice(&1001u32.to_le_bytes()); // cuid
    a[16..20].copy_from_slice(&101u32.to_le_bytes()); // cgid
    a[20..24].copy_from_slice(&0o644u32.to_le_bytes()); // mode
    a[24..28].copy_from_slice(&99u32.to_le_bytes()); // seq
    a[48..56].copy_from_slice(&222u64.to_le_bytes()); // sem_otime (times[0], semop)
    a[56..64].copy_from_slice(&111u64.to_le_bytes()); // sem_ctime (times[1])
    a[64..72].copy_from_slice(&3u64.to_le_bytes()); // nsems
    let d = semctl_stat_wire_to_x86(&a);
    let w32 = |o: usize| u32::from_le_bytes(d[o..o + 4].try_into().unwrap());
    let w64 = |o: usize| u64::from_le_bytes(d[o..o + 8].try_into().unwrap());
    assert_eq!(w32(0), 0x1234, "key");
    assert_eq!(w32(4), 1000, "uid");
    assert_eq!(w32(8), 100, "gid");
    assert_eq!(w32(12), 1001, "cuid");
    assert_eq!(w32(16), 101, "cgid");
    assert_eq!(w32(20), 0o644, "mode");
    assert_eq!(w32(24), 99, "seq");
    assert_eq!(w64(48), 222, "sem_otime");
    assert_eq!(w64(56), 0, "__unused1");
    assert_eq!(w64(64), 111, "sem_ctime");
    assert_eq!(w64(72), 0, "__unused2");
    assert_eq!(u16::from_le_bytes(d[80..82].try_into().unwrap()), 3, "sem_nsems");
    assert_eq!(&d[82..104], &[0; 22], "pad and the two reserved words");
}

#[test]
fn semctl_set_userspace_to_wire() {
    // The x86_64 semid_ds's ipc_perm is the 48-byte perm the kernel's
    // IPC_SET reads (uid @ 4, gid @ 8, mode @ 20).
    let mut s = [0u8; X86_SEMID_DS_SIZE];
    s[0..4].copy_from_slice(&0x1234u32.to_le_bytes()); // key
    s[4..8].copy_from_slice(&1000u32.to_le_bytes()); // uid
    s[8..12].copy_from_slice(&100u32.to_le_bytes()); // gid
    s[20..24].copy_from_slice(&0o640u32.to_le_bytes()); // mode
    s[48..56].copy_from_slice(&7u64.to_le_bytes()); // sem_otime, not part of the wire
    let w = semctl_set_wire_from_x86(&s);
    assert_eq!(u32::from_le_bytes(w[4..8].try_into().unwrap()), 1000);
    assert_eq!(u32::from_le_bytes(w[8..12].try_into().unwrap()), 100);
    assert_eq!(u32::from_le_bytes(w[20..24].try_into().unwrap()), 0o640);
    assert_eq!(w.len(), 48);
}

#[test]
fn timeval_and_utimbuf() {
    let mut tv = [0u8; TIMEVAL_SIZE];
    tv[0..8].copy_from_slice(&1i64.to_le_bytes());
    tv[8..12].copy_from_slice(&250_000u32.to_le_bytes());
    let ts = timeval_to_timespec(&tv).unwrap();
    assert_eq!(i64::from_le_bytes(ts[8..16].try_into().unwrap()), 250_000_000);
    let mut bad = tv;
    bad[8..12].copy_from_slice(&1_000_000u32.to_le_bytes());
    assert!(timeval_to_timespec(&bad).is_none());
    // The 4 bytes after the u32 usec are padding: garbage there must not
    // fail the conversion (the old u64-wide read rejected a real, legal
    // timeval because of uninitialised pad bytes).
    let mut pad = tv;
    pad[12..16].copy_from_slice(&0xff_ff_ff_ffu32.to_le_bytes());
    assert_eq!(timeval_to_timespec(&pad).unwrap(), ts);
    // The utimbuf converter: the 16-byte {tv_sec i64, tv_usec i32, pad}
    // with the old -1 sentinels. (sec, usec) -> (mtime sec, nsec).
    let mut ub = [0u8; X86_UTIMBUF_SIZE];
    ub[0..8].copy_from_slice(&(-1i64).to_le_bytes());
    ub[8..12].copy_from_slice(&(-1i32).to_le_bytes());
    let p = utimbuf_to_utimensat(&ub).unwrap();
    assert_eq!(i64::from_le_bytes(p[16..24].try_into().unwrap()), 0);
    assert_eq!(i64::from_le_bytes(p[24..32].try_into().unwrap()), UTIME_NOW);
    let mut ub = [0u8; X86_UTIMBUF_SIZE];
    ub[0..8].copy_from_slice(&5i64.to_le_bytes());
    ub[8..12].copy_from_slice(&(-1i32).to_le_bytes());
    ub[12] = 0xab; // the pad is ignored
    let p = utimbuf_to_utimensat(&ub).unwrap();
    assert_eq!(i64::from_le_bytes(p[16..24].try_into().unwrap()), 5);
    assert_eq!(i64::from_le_bytes(p[24..32].try_into().unwrap()), 0);
    let mut ub = [0u8; X86_UTIMBUF_SIZE];
    ub[0..8].copy_from_slice(&5i64.to_le_bytes());
    ub[8..12].copy_from_slice(&1_000_000i32.to_le_bytes());
    assert!(utimbuf_to_utimensat(&ub).is_none(), "a usec past the range is not a sentinel");
    // The two-timeval converter: per-field sentinels; the atime half is
    // carried (the kernel's utimensat never reads it) and the mtime half
    // is what the handler applies.
    let mut t = [0u8; 32];
    t[0..8].copy_from_slice(&(-1i64).to_le_bytes());
    t[8..12].copy_from_slice(&3i32.to_le_bytes());
    t[16..24].copy_from_slice(&(-1i64).to_le_bytes());
    t[24..28].copy_from_slice(&(-1i32).to_le_bytes());
    let p = timeval_pair_to_utimensat(&t).unwrap();
    assert_eq!(i64::from_le_bytes(p[0..8].try_into().unwrap()), 0);
    assert_eq!(i64::from_le_bytes(p[8..16].try_into().unwrap()), UTIME_NOW);
    assert_eq!(i64::from_le_bytes(p[16..24].try_into().unwrap()), 0);
    // (-1, -1): the -1 sec wins; UTIME_NOW is the faithful spelling of
    // "now" for this second-granular kernel clock.
    assert_eq!(i64::from_le_bytes(p[24..32].try_into().unwrap()), UTIME_NOW);
    let mut t = [0u8; 32];
    t[16..24].copy_from_slice(&9i64.to_le_bytes());
    t[24..28].copy_from_slice(&4i32.to_le_bytes());
    let p = timeval_pair_to_utimensat(&t).unwrap();
    assert_eq!(i64::from_le_bytes(p[16..24].try_into().unwrap()), 9);
    assert_eq!(i64::from_le_bytes(p[24..32].try_into().unwrap()), 4_000);
    let mut t = [0u8; 32];
    t[16..24].copy_from_slice(&9i64.to_le_bytes());
    t[24..28].copy_from_slice(&1_000_000i32.to_le_bytes());
    assert!(timeval_pair_to_utimensat(&t).is_none());
}

#[test]
fn ms_to_timespec_values() {
    let ts = ms_to_timespec(1234);
    assert_eq!(i64::from_le_bytes(ts[0..8].try_into().unwrap()), 1);
    assert_eq!(i64::from_le_bytes(ts[8..16].try_into().unwrap()), 234_000_000);
    let zero = ms_to_timespec(0);
    assert_eq!(&zero, &[0; 16]);
}

// --- documentation table ----------------------------------------------
//
// The full 363-row table in docs/x86_64-linux-abi.md is generated by
// tools/x86abi-host/scripts/gen_table.py from the same classify_all() the
// generator uses for the CLASSIFY const, so these tests are the drift
// guard: the doc must list every call, match the classification, and the
// classification must be what translate() actually does.

const DOC_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/x86_64-linux-abi.md");

/// Parsed doc rows as (x86 number, kind, arm64 number); kind 0 = Arm,
/// 1 = Special, 2 = NoSys, 3 = Arm* (conditional), matching CLASSIFY.
fn doc_rows() -> Vec<(u64, u8, u64)> {
    let text = std::fs::read_to_string(DOC_PATH).expect("read the doc");
    let begin = "<!-- gen_table:begin -->";
    let end = "<!-- gen_table:end -->";
    let i = text.find(begin).expect("begin marker missing");
    let j = text.find(end).expect("end marker missing");
    let mut rows = Vec::new();
    for line in text[i..j].lines() {
        let line = line.trim();
        if !line.starts_with('|') || line.starts_with("| x86_64") || line.starts_with("|---")
        {
            continue;
        }
        let cols: Vec<&str> = line.trim_matches('|').split('|').map(|s| s.trim()).collect();
        let nr: u64 = cols[0].parse().unwrap_or_else(|_| panic!("bad number in {line}"));
        let kind = match cols[3] {
            "Arm" => 0,
            "Special" => 1,
            "NoSys" => 2,
            "Arm*" => 3,
            k => panic!("unknown kind {k:?} in {line}"),
        };
        let arm: u64 = if cols[2] == "none" {
            0
        } else {
            cols[2].parse().unwrap_or_else(|_| panic!("bad arm number in {line}"))
        };
        rows.push((nr, kind, arm));
    }
    rows
}

#[test]
fn doc_table_has_363_rows_matching_classify() {
    let rows = doc_rows();
    assert_eq!(rows.len(), 363, "the doc must list all 363 x86_64 calls");
    assert_eq!(rows.len(), CLASSIFY.len(), "CLASSIFY must cover every call");
    let mut sorted = rows.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), 363, "duplicate x86 numbers in the doc");
    for r in &rows {
        let c = CLASSIFY
            .iter()
            .find(|c| c.0 == r.0)
            .unwrap_or_else(|| panic!("doc number {} not in CLASSIFY", r.0));
        assert_eq!(
            *r, *c,
            "doc row ({}, {}, {}) differs from CLASSIFY {:?}",
            r.0, r.1, r.2, c
        );
    }
}

#[test]
fn classify_is_what_translate_does() {
    for (nr, kind, arm) in CLASSIFY {
        match translate(*nr, [0; 6]) {
            Call::NoSys => {
                assert_eq!(*kind, 2, "nr {nr} is NoSys in translate but kind {kind} in the table");
            }
            Call::Arm(n, _) => {
                assert!(*kind != 2, "nr {nr} is NoSys in the table but Arm({n}) in translate");
                assert_eq!(n, *arm, "nr {nr} dispatches to {n}, table says {arm}");
            }
            Call::Special(_) => {
                assert!(*kind == 1 || *kind == 3, "nr {nr} is Special in translate but kind {kind} in the table");
            }
        }
    }
}



// --- cross-check against the kernel's native table ----------------------
//
// A translation target is only valid if it lands on a handler in the
// kernel's own CALLS table (src/syscall.rs) with the right name: the
// musl aarch64 header numbers match the kernel's space, but a constant
// that points at a different handler (e.g. 23 = Dup instead of the
// epoll wait) compiles fine and breaks at runtime. Targets listed with
// an empty name are deliberate -ENOSYS: the kernel has no such handler.

const KERNEL: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/syscall.rs");
const ADAPTER_SRC: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/arch/x86_64/syscall_adapter.rs");
const ABI_SRC: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/arch/x86_64/linux_abi.rs");

fn kernel_call_table() -> HashMap<u64, String> {
    let text = std::fs::read_to_string(KERNEL).expect("read src/syscall.rs");
    let mut out = HashMap::new();
    for line in text.lines() {
        let Some(l) = line.trim().strip_prefix('(') else {
            continue;
        };
        let Some(end) = l.find("),") else {
            continue;
        };
        let Some((n, c)) = l[..end].split_once(", ") else {
            continue;
        };
        let Some(call) = c.strip_prefix("Call::") else {
            continue;
        };
        let Ok(n) = n.parse::<u64>() else {
            continue;
        };
        assert_eq!(out.insert(n, call.to_string()), None, "duplicate {n} in CALLS");
    }
    out
}

fn abi_const(src: &str, name: &str) -> u64 {
    let text = std::fs::read_to_string(src).unwrap();
    let pat = format!("const {name}: u64 = ");
    for line in text.lines() {
        let Some(i) = line.find(&pat) else {
            continue;
        };
        let rest = &line[i + pat.len()..];
        let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap();
        return rest[..end].parse().unwrap();
    }
    panic!("{name} not found in {src}");
}

/// Every arm64 target the translations reference (the A_* constants in
/// both generated and adapter files) resolves to a kernel handler of the
/// expected name, or is a deliberate -ENOSYS (no kernel handler).
#[test]
fn every_target_resolves_to_a_kernel_handler() {
    let kernel = kernel_call_table();
    let expect = |name: &str, want: &str, value: u64| {
        let got = kernel.get(&value).map(|s| s.as_str());
        if want.is_empty() {
            assert_eq!(got, None, "{name} = {value} must be a deliberate ENOSYS (no kernel handler)");
        } else {
            assert_eq!(got, Some(want), "{name} = {value} resolves to {got:?}, want {want}");
        }
    };
    // syscall_adapter.rs: the targets of the Special and conditional arms.
    for (name, want) in [
        ("A_CLOCK_GETTIME", "ClockGettime"),
        ("A_EPOLL_CTL", "EpollCtl"),
        ("A_EPOLL_PWAIT", "EpollPwait"),
        ("A_EPOLL_PWAIT2", "EpollPwait2"),
        // aarch64 has no epoll_wait: the x86_64 call reuses A_EPOLL_PWAIT
        // (22) directly, with the milliseconds in a3 and a NULL mask; 23
        // is Dup on arm64.
        ("A_FCNTL", "Fcntl"),
        ("A_FSTAT", "Fstat"),
        ("A_GETDENTS64", "Getdents64"),
        // stat/lstat/newfstatat must land on Newfstatat (79), which
        // writes the 128-byte arm64 stat Post::Stat converts; Statx (291)
        // would read its flags word as the buffer pointer.
        ("A_NEWFSTATAT", "Newfstatat"),
        ("A_PSELECT6", "Pselect6"),
        ("A_PPOLL", "Ppoll"),
        ("A_SEMCTL", "Semctl"),
        ("A_SETITIMER", "Setitimer"),
        ("A_UTIMENSAT", "Utimensat"),
        // The kernel has no openat2: deliberate -ENOSYS.
        ("A_OPENAT2", ""),
    ] {
        expect(name, want, abi_const(ADAPTER_SRC, name));
    }
    // linux_abi.rs: the targets of the x86-only body arms.
    for (name, want) in [
        ("A_CLONE", "Clone"),
        ("A_DUP3", "Dup3"),
        ("A_EPOLL_CREATE1", "EpollCreate1"),
        ("A_EVENTFD2", "Eventfd2"),
        ("A_FACCESSAT", "Faccessat"),
        ("A_FCNTL", "Fcntl"),
        ("A_FCHMODAT", "Fchmodat"),
        ("A_FCHOWNAT", "Fchownat"),
        // No kernel handler: deliberate -ENOSYS (musl does not call them).
        ("A_FANOTIFY_INIT", ""),
        ("A_GETPGID", "Getpgid"),
        ("A_INOTIFY_INIT1", "InotifyInit1"),
        ("A_LINKAT", "Linkat"),
        ("A_MKDIRAT", "Mkdirat"),
        ("A_MKNODAT", "Mknodat"),
        ("A_OPENAT", "Openat"),
        ("A_OPEN_BY_HANDLE_AT", ""),
        ("A_PIPE2", "Pipe2"),
        ("A_PSELECT6", "Pselect6"),
        ("A_PPOLL", "Ppoll"),
        ("A_READLINKAT", "Readlinkat"),
        ("A_RENAMEAT", "Renameat"),
        ("A_SIGNALFD4", "Signalfd4"),
        ("A_SYMLINKAT", "Symlinkat"),
        ("A_UNLINKAT", "Unlinkat"),
    ] {
        expect(name, want, abi_const(ABI_SRC, name));
    }
}

// --- x86_64 signal frame (the kernel's wyse-mode writer, src/arch/x86_64/signal.rs) ---
//
// Offsets below are the compiled values from zig 0.17.1's musl headers for
// x86_64-linux-musl (probe: ucontext 936 = flags@0, link@8, stack@16
// {sp@0, flags@8, size@16}, mcontext@40, sigmask@296 (128B), __fpregs_mem@424
// (512B); mcontext = gregs 23*8@0, fpregs@184, reserved1[8]@192 (64B);
// _fpstate 512: mxcsr@24, rip@8, _st@32, _xmm@160; stack_t 24; sigset 128;
// siginfo 128).

#[test]
fn signal_frame_constants_match_musl_headers() {
    use kernel_signal as s;
    // ucontext_t and its fields.
    assert_eq!((s::UCONTEXT_SIZE, s::UC_FLAGS, s::UC_LINK, s::UC_STACK), (936, 0, 8, 16));
    assert_eq!((s::UC_STACK_SP, s::UC_STACK_FLAGS, s::UC_STACK_SIZE), (0, 8, 16));
    assert_eq!((s::UC_MCONTEXT, s::UC_SIGMASK, s::SIGSET_SIZE), (40, 296, 128));
    // mcontext_t and _fpstate.
    assert_eq!((s::NGREG, s::MC_GREGS, s::MC_FPREGS, s::MC_RESERVED1), (23, 0, 184, 192));
    assert_eq!((s::FPSTATE_SIZE, s::FP_MXCSR), (512, 24));
    // The frame geometry relative to the pretcode slot.
    assert_eq!((s::OFF_UCONTEXT, s::OFF_SIGINFO), (8, 8 + 936));
    assert_eq!(s::OFF_FPSTATE, s::OFF_SIGINFO + 128 + 8);
    assert_eq!(s::FRAME_SIZE, s::OFF_FPSTATE + 512);
    assert_eq!((s::SIGINFO_SIZE, s::RED_ZONE, s::FP_ALIGN), (128, 128, 64));
    // greg indices, kernel x86_64 gregset order (musl's sigcontext field
    // order matches: r8..r15, rdi, rsi, rbp, rbx, rdx, rax, rcx, rsp, rip,
    // eflags, cs|gs|fs packed, err, trapno, oldmask, cr2).
    let idx = [
        s::REG_R8, s::REG_R9, s::REG_R10, s::REG_R11, s::REG_R12, s::REG_R13, s::REG_R14,
        s::REG_R15, s::REG_RDI, s::REG_RSI, s::REG_RBP, s::REG_RBX, s::REG_RDX, s::REG_RAX,
        s::REG_RCX, s::REG_RSP, s::REG_RIP, s::REG_EFL, s::REG_CSGSFS, s::REG_ERR,
        s::REG_TRAPNO, s::REG_OLDMASK, s::REG_CR2,
    ];
    let want = 0..23;
    assert_eq!(idx.as_slice(), &(0usize..23).collect::<Vec<_>>());
}

fn frame_fixture() -> (kernel_signal::Frame<'static>, [u8; 512], [u8; 128]) {
    let fx = {
        let mut b = [0u8; 512];
        b[kernel_signal::FP_MXCSR..kernel_signal::FP_MXCSR + 4].copy_from_slice(&0x1F80u32.to_le_bytes());
        b
    };
    let info = {
        let mut b = [0u8; 128];
        // signo, errno, code.
        b[0..4].copy_from_slice(&11i32.to_le_bytes());
        b[4..8].copy_from_slice(&13i32.to_le_bytes());
        b[8..12].copy_from_slice(&1i32.to_le_bytes());
        b
    };
    let regs = kernel_signal::X86Regs {
        rax: 1, rbx: 2, rcx: 3, rdx: 4, rsi: 0x1000, rdi: 11, rbp: 0x5000, rsp: 0x6000,
        r8: 8, r9: 9, r10: 10, r11: 11, r12: 12, r13: 13, r14: 14, r15: 15,
        rip: 0x40_0000, rflags: 0x202, cs: kernel_signal::USER_CS, ss: kernel_signal::USER_SS,
        fs_base: 0xdead_beef, err: 0, trapno: 0, cr2: 0xdead_c0de,
    };
    let info: &'static [u8; 128] = Box::leak(info.into());
    let fx: &'static [u8; 512] = Box::leak(fx.into());
    let regs: &'static kernel_signal::X86Regs = Box::leak(Box::new(regs));
    (
        kernel_signal::Frame {
            regs,
            fx,
            mask: 0x1000,
            info,
            altstack: Default::default(),
            restorer: 0x40_1234,
        },
        fx.to_owned(),
        info.to_owned(),
    )
}

#[test]
fn signal_frame_layout_is_aligned_and_avoids_the_red_zone() {
    use kernel_signal as s;
    // Every base residue mod 64: the invariants must hold for all of them.
    for base in (0..64).map(|r| 0x10_0000 + r) {
        let p = s::layout(base, false, Default::default());
        assert_eq!(p.rsp & 15, 8, "rsp {base:#x}");
        assert_eq!((p.rsp + 8) & 15, 0, "rsp+8 {base:#x}");
        assert_eq!(p.fpstate & 63, 0, "fpstate {base:#x}");
        assert_eq!(p.ucontext & 15, 0, "ucontext {base:#x}");
        assert_eq!(p.siginfo & 15, 8, "siginfo {base:#x}"); // 936 (0 mod 16) + 8 offset.
        assert_eq!(p.siginfo - p.ucontext, 936);
        assert_eq!(p.fpstate - p.siginfo, 136); // 128 siginfo + 8 padding.
        assert!(p.fpstate + 512 <= base - s::RED_ZONE as u64, "fpstate past red zone {base:#x}");
        assert!(p.rsp >= base - s::RED_ZONE as u64 - 64 - s::FRAME_SIZE as u64, "{base:#x}");
        // Red zone: the frame ends above the red zone below the base.
        assert!(p.rsp + s::FRAME_SIZE as u64 <= base - s::RED_ZONE as u64 + 64, "{base:#x}");
    }
}

#[test]
fn signal_frame_write_sigreturn_roundtrip() {
    use kernel_signal as s;
    let (frame, fx_want, info_want) = frame_fixture();
    let base = 0x20_0000u64; // 64-aligned so the frame is deterministic.
    let p = s::layout(base, false, Default::default());
    // The buffer starts at the pretcode position (buffer index 0 == rsp).
    let mut out = [0u8; s::FRAME_SIZE];
    s::write(&frame, &p, &mut out);

    // pretcode slot.
    assert_eq!(&out[0..8], &frame.restorer.to_le_bytes());
    // ucontext at +8.
    let u = 8;
    assert_eq!(&out[u..u + 8], &0u64.to_le_bytes()); // uc_flags
    assert_eq!(&out[u + 8..u + 16], &0u64.to_le_bytes()); // uc_link
    assert_eq!(&out[u + 16..u + 24], &frame.altstack.sp.to_le_bytes());
    assert_eq!(&out[u + 24..u + 28], &frame.altstack.flags.to_le_bytes());
    assert_eq!(&out[u + 32..u + 40], &frame.altstack.size.to_le_bytes());
    // gregs, at the compiled indices.
    let g = |i: usize| u + s::UC_MCONTEXT + i * 8;
    assert_eq!(&out[g(s::REG_R8)..g(s::REG_R8) + 8], &8u64.to_le_bytes());
    assert_eq!(&out[g(s::REG_RDI)..g(s::REG_RDI) + 8], &11u64.to_le_bytes());
    assert_eq!(&out[g(s::REG_RAX)..g(s::REG_RAX) + 8], &1u64.to_le_bytes());
    assert_eq!(&out[g(s::REG_RIP)..g(s::REG_RIP) + 8], &0x40_0000u64.to_le_bytes());
    assert_eq!(&out[g(s::REG_EFL)..g(s::REG_EFL) + 8], &0x202u64.to_le_bytes());
    assert_eq!(&out[g(s::REG_CSGSFS)..g(s::REG_CSGSFS) + 8], &(kernel_signal::USER_CS as u64).to_le_bytes());
    assert_eq!(&out[g(s::REG_CR2)..g(s::REG_CR2) + 8], &0xdead_c0deu64.to_le_bytes());
    // fs_base parked in __reserved1[0].
    assert_eq!(&out[u + s::UC_MCONTEXT + s::MC_RESERVED1..][..8], &0xdead_beefu64.to_le_bytes());
    // The fpregs pointer points at the external FXSAVE area.
    assert_eq!(&out[u + s::UC_MCONTEXT + s::MC_FPREGS..][..8], &p.fpstate.to_le_bytes());
    // uc_sigmask: the low 64 bits, the rest zero.
    assert_eq!(&out[u + s::UC_SIGMASK..u + s::UC_SIGMASK + 8], &0x1000u64.to_le_bytes());
    assert!(out[u + s::UC_SIGMASK + 8..u + s::UC_SIGMASK + 128].iter().all(|&b| b == 0));
    // siginfo at +944.
    assert_eq!(&out[s::OFF_SIGINFO..s::OFF_SIGINFO + 128], &info_want[..]);
    // fpstate at +1080, 64-aligned.
    assert_eq!(&out[s::OFF_FPSTATE..s::OFF_FPSTATE + 512], &fx_want[..]);
    assert_eq!(&out[s::OFF_FPSTATE + 24..s::OFF_FPSTATE + 28], &0x1F80u32.to_le_bytes());

    // sigreturn: the kernel reads from the ucontext (pretcode popped).
    let bytes = &out[u..];
    let (r, fx, mask) = s::sigreturn(bytes).expect("frame must parse");
    assert_eq!(r.rax, 1);
    assert_eq!(r.rbx, 2);
    assert_eq!(r.rcx, 3);
    assert_eq!(r.rdx, 4);
    assert_eq!(r.rsi, 0x1000);
    assert_eq!(r.rdi, 11);
    assert_eq!(r.rbp, 0x5000);
    assert_eq!(r.rsp, 0x6000);
    assert_eq!((r.r8, r.r9, r.r10, r.r11), (8, 9, 10, 11));
    assert_eq!((r.r12, r.r13, r.r14, r.r15), (12, 13, 14, 15));
    assert_eq!(r.rip, 0x40_0000);
    assert_eq!(r.rflags, (0x202 & s::RFLAGS_KEEP) | s::RFLAGS_FORCE);
    assert_eq!(r.cs, kernel_signal::USER_CS);
    assert_eq!(r.ss, kernel_signal::USER_SS);
    assert_eq!(r.fs_base, 0xdead_beef);
    assert_eq!(r.cr2, 0xdead_c0de);
    assert_eq!(fx, fx_want);
    assert_eq!(mask, 0x1000);

    // Hostile RIP: non-canonical is rejected.
    let mut bad = out.to_vec();
    let rip = u + s::UC_MCONTEXT + s::REG_RIP * 8;
    bad[rip..rip + 8].copy_from_slice(&0x4000_0000_0000_0000u64.to_le_bytes()); // bit 62 only: non-canonical.
    assert!(s::sigreturn(&bad[u..]).is_err());
    // Hostile MXCSR: bits above the FXSAVE-defined ones are rejected.
    let mut bad2 = out.to_vec();
    let mx = s::OFF_FPSTATE + 24;
    bad2[mx..mx + 4].copy_from_slice(&0x1_FFFFu32.to_le_bytes());
    assert!(s::sigreturn(&bad2[u..]).is_err());
}

/// The clone flags are Linux's own numbers, not just whatever the
/// constants say: vfork must ask for a shared address space (CLONE_VM,
/// 0x100) and a parked parent (CLONE_VFORK, 0x4000) with SIGCHLD (17), the
/// same 0x4111 musl's posix_spawn passes to clone itself. A wrong
/// CLONE_VM (it was 0x1) turns vfork into a copying fork.
#[test]
fn vfork_asks_for_the_shared_address_space() {
    assert_eq!(VFORK_FLAGS, 0x4111);
    assert_eq!(FORK_FLAGS, 17);
    assert_eq!(translate(58, [0; 6]), Call::Arm(220, [0x4111, 0, 0, 0, 0, 0]));
    assert_eq!(translate(57, [0; 6]), Call::Arm(220, [17, 0, 0, 0, 0, 0]));
}

/// The *at flags are Linux's own numbers, the same on every arch, checked
/// as literals so a wrong constant cannot test itself green: AT_REMOVEDIR
/// was 0x1000 (that is AT_EMPTY_PATH), which made rmdir an unlink of a
/// folder and every rmdir on the Intel port answer EISDIR.
#[test]
fn at_flags_are_the_linux_values() {
    assert_eq!(AT_FDCWD as i64, -100);
    assert_eq!(AT_SYMLINK_NOFOLLOW, 0x100);
    assert_eq!(AT_REMOVEDIR, 0x200);
    assert_eq!(translate(84, [0x1000, 0, 0, 0, 0, 0]), Call::Arm(35, [AT_FDCWD, 0x1000, 0x200, 0, 0, 0]));
    assert_eq!(translate(87, [0x1000, 0, 0, 0, 0, 0]), Call::Arm(35, [AT_FDCWD, 0x1000, 0, 0, 0, 0]));
}
