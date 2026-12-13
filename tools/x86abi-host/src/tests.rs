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
const EXCEPTIONS: [&str; 9] = [
    "rt_sigreturn",
    "rt_sigaction",
    "fstat",
    "newfstatat",
    "epoll_ctl",
    "epoll_pwait",
    "epoll_pwait2",
    "openat2",
    "semctl",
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
/// still NoSys.
#[test]
fn private_calls_pass_through_unchanged() {
    assert_eq!(translate(1025, [1, 2, 3, 4, 5, 6]), Call::Arm(1025, [1, 2, 3, 4, 5, 6]));
    assert_eq!(translate(1048, [1, 2, 3, 4, 5, 6]), Call::Arm(1048, [1, 2, 3, 4, 5, 6]));
    assert_eq!(translate(500, [0; 6]), Call::NoSys);
    assert_eq!(translate(1024, [0; 6]), Call::NoSys);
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
fn semid_ds_both_directions() {
    let mut a = [0u8; ARM_SEMID_DS_SIZE];
    a[0] = 0o244; a[1] = 0o1; // mode 0644 in little-endian bytes
    a[32..40].copy_from_slice(&100u64.to_le_bytes()); // otime
    a[40..48].copy_from_slice(&200u64.to_le_bytes()); // ctime
    a[48..50].copy_from_slice(&3u16.to_le_bytes()); // nsems
    let d = semid_ds_arm_to_x86(&a);
    assert_eq!((d[1] as u16) << 8 | d[0] as u16, 0o644);
    assert_eq!(u64::from_le_bytes(d[32..40].try_into().unwrap()), 100);
    assert_eq!(&d[40..48], &[0; 8]); // __unused1
    assert_eq!(u64::from_le_bytes(d[48..56].try_into().unwrap()), 200);
    assert_eq!(&d[56..64], &[0; 8]); // __unused2
    assert_eq!(u16::from_le_bytes([d[64], d[65]]), 3);
    assert_eq!(&d[66..96], &[0; 30]);
    assert_eq!(semid_ds_x86_to_arm(&d), a);
}

#[test]
fn timeval_and_utimbuf() {
    let mut tv = [0u8; TIMEVAL_SIZE];
    tv[0..8].copy_from_slice(&1i64.to_le_bytes());
    tv[8..16].copy_from_slice(&250_000i64.to_le_bytes());
    let ts = timeval_to_timespec(&tv).unwrap();
    assert_eq!(i64::from_le_bytes(ts[8..16].try_into().unwrap()), 250_000_000);
    let mut bad = tv;
    bad[8..16].copy_from_slice(&1_000_000i64.to_le_bytes());
    assert!(timeval_to_timespec(&bad).is_none());
    let mut ub = [0u8; UTIMBUF_SIZE];
    ub[0..16].copy_from_slice(&tv);
    ub[16..32].copy_from_slice(&tv);
    let ts2 = utimbuf_to_timespecs(&ub).unwrap();
    assert_eq!(ts2[0..16], ts);
    assert_eq!(ts2[16..32], ts);
    ub[24..32].copy_from_slice(&(-1i64).to_le_bytes());
    assert!(utimbuf_to_timespecs(&ub).is_none());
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


