/// Translate one x86_64 Linux syscall. `nr` is the x86_64 number (RAX),
/// `a` the six x86_64 arguments (RDI, RSI, RDX, R10, R8, R9).
pub fn translate(nr: u64, a: [u64; 6]) -> Call {
    match nr {
        // x86_64-only calls whose arm64 equivalents take extra arguments
        // (an AT_FDCWD-relative directory, a flags word) the old call
        // never had.
        2 => Call::Arm(A_OPENAT, [AT_FDCWD, a[0], oflags_to_arm(a[1]), a[2], 0, 0]), // open
        85 => Call::Arm(A_OPENAT, [AT_FDCWD, a[0], CREAT_FLAGS, a[1], 0, 0]), // creat
        21 => Call::Arm(A_FACCESSAT, [AT_FDCWD, a[0], a[1], 0, 0, 0]), // access
        22 => Call::Arm(A_PIPE2, [a[0], 0, 0, 0, 0, 0]), // pipe
        7 => {
            // poll(fds, nfds, int milliseconds): a negative timeout is an
            // infinite wait, which ppoll spells with a NULL timespec; any
            // other value needs the helper to build a timespec.
            if (a[2] as i32) < 0 {
                Call::Arm(A_PPOLL, [a[0], a[1], 0, 0, 0, 0])
            } else {
                Call::Special(Special::Poll(a[0], a[1], a[2]))
            }
        }
        23 => {
            // select: same split, via pselect6.
            if a[4] == 0 {
                Call::Arm(A_PSELECT6, [a[0], a[1], a[2], a[3], 0, 0])
            } else {
                Call::Special(Special::Select(a[0], a[1], a[2], a[3], a[4]))
            }
        }
        33 => {
            // dup2: oldfd == newfd must return the fd itself (or -EBADF).
            if a[0] == a[1] {
                Call::Special(Special::Dup2(a[0]))
            } else {
                Call::Arm(A_DUP3, [a[0], a[1], 0, 0, 0, 0])
            }
        }
        57 => Call::Arm(A_CLONE, [FORK_FLAGS, 0, 0, 0, 0, 0]), // fork
        58 => Call::Arm(A_CLONE, [VFORK_FLAGS, 0, 0, 0, 0, 0]), // vfork
        34 => Call::Arm(A_PPOLL, [0, 0, 0, 0, 0, 0]), // pause
        213 => Call::Arm(A_EPOLL_CREATE1, [0, 0, 0, 0, 0, 0]), // epoll_create(size) -> create1(0)
        284 => Call::Arm(A_EVENTFD2, [a[0], 0, 0, 0, 0, 0]), // eventfd(initval)
        253 => Call::Arm(A_INOTIFY_INIT1, [0, 0, 0, 0, 0, 0]), // inotify_init
        282 => Call::Arm(A_SIGNALFD4, [a[0], a[1], a[2], 0, 0, 0]), // signalfd
        111 => Call::Arm(A_GETPGID, [a[0], 0, 0, 0, 0, 0]), // getpgrp
        90 => Call::Arm(A_FCHMODAT, [AT_FDCWD, a[0], a[1], 0, 0, 0]), // chmod
        92 => Call::Arm(A_FCHOWNAT, [AT_FDCWD, a[0], a[1], a[2], 0, 0]), // chown
        94 => Call::Arm(A_FCHOWNAT, [AT_FDCWD, a[0], a[1], a[2], AT_SYMLINK_NOFOLLOW, 0]), // lchown
        // No arm64 gettimeofday; run the kernel's clock_gettime(113) into the
        // buffer and fix up the nsec->usec shape after (see Special::Gettimeofday).
        96 => Call::Special(Special::Gettimeofday { ts: a[0], tz: a[1] }), // gettimeofday
        86 => Call::Arm(A_LINKAT, [AT_FDCWD, a[0], AT_FDCWD, a[1], 0, 0]), // link
        83 => Call::Arm(A_MKDIRAT, [AT_FDCWD, a[0], a[1], 0, 0, 0]), // mkdir
        133 => Call::Arm(A_MKNODAT, [AT_FDCWD, a[0], a[1], a[2], 0, 0]), // mknod
        88 => Call::Arm(A_SYMLINKAT, [a[0], AT_FDCWD, a[1], 0, 0, 0]), // symlink
        89 => Call::Arm(A_READLINKAT, [AT_FDCWD, a[0], a[1], a[2], 0, 0]), // readlink
        82 => Call::Arm(A_RENAMEAT, [AT_FDCWD, a[0], AT_FDCWD, a[1], 0, 0]), // rename
        84 => Call::Arm(A_UNLINKAT, [AT_FDCWD, a[0], AT_REMOVEDIR, 0, 0, 0]), // rmdir
        87 => Call::Arm(A_UNLINKAT, [AT_FDCWD, a[0], 0, 0, 0, 0]), // unlink
        // Common names that need converted arguments.
        257 => Call::Arm(A_OPENAT, [a[0], a[1], oflags_to_arm(a[2]), a[3], 0, 0]), // openat
        304 => Call::Arm(A_OPEN_BY_HANDLE_AT, [a[0], a[1], oflags_to_arm(a[2]), a[3], 0, 0]), // open_by_handle_at
        300 => Call::Arm(A_FANOTIFY_INIT, [a[0], oflags_to_arm(a[1]), a[2], a[3], 0, 0]), // fanotify_init
        72 => match a[1] {
            F_GETFL => Call::Special(Special::FcntlGetfl(a[0])),
            F_SETFL => Call::Arm(A_FCNTL, [a[0], F_SETFL, oflags_to_arm(a[2]), 0, 0, 0]),
            _ => Call::Arm(A_FCNTL, a),
        },
        // Common names that do not pass through unchanged.
        56 => Call::Arm(A_CLONE, [a[0], a[1], a[2], a[4], a[3], 0]), // clone: x86_64 (flags, stack, parent, child, tls) -> arm64 (..., tls, child)
        13 => Call::Special(Special::RtSigaction(a[0], a[1], a[2])), // rt_sigaction
        15 => Call::Special(Special::RtSigreturn(a[0])), // rt_sigreturn
        4 => Call::Special(Special::Newfstatat(AT_FDCWD, a[0], a[1], 0)), // stat
        6 => Call::Special(Special::Newfstatat(AT_FDCWD, a[0], a[1], AT_SYMLINK_NOFOLLOW)), // lstat
        5 => Call::Special(Special::Fstat(a[0], a[1])), // fstat
        262 => Call::Special(Special::Newfstatat(a[0], a[1], a[2], a[3])), // newfstatat
        233 => Call::Special(Special::EpollCtl(a[0], a[1], a[2], a[3])), // epoll_ctl
        232 => Call::Special(Special::EpollWait(a[0], a[1], a[2], a[3])), // epoll_wait
        281 => Call::Special(Special::EpollPwait(a[0], a[1], a[2], a[3], a[4], a[5])), // epoll_pwait
        441 => Call::Special(Special::EpollPwait2(a[0], a[1], a[2], a[3], a[4], a[5])), // epoll_pwait2
        437 => Call::Special(Special::Openat2(a[0], a[1], a[2])), // openat2
        66 => Call::Special(Special::Semctl(a[0], a[1], a[2], a[3])), // semctl
        // x86_64-only with no arm64 counterpart.
        158 => Call::Special(Special::ArchPrctl(a[0], a[1])), // arch_prctl
        172 => Call::Special(Special::Iopl(a[0])), // iopl
        173 => Call::Special(Special::Ioperm(a[0], a[1])), // ioperm
        154 => Call::Special(Special::ModifyLdt(a[0], a[1], a[2])), // modify_ldt
        78 => Call::Special(Special::Getdents(a[0], a[1], a[2])), // getdents
        201 => Call::Special(Special::Time(a[0])), // time
        37 => Call::Special(Special::Alarm(a[0])), // alarm
        132 => Call::Special(Special::Utime(a[0], a[1])), // utime
        235 => Call::Special(Special::Utimes(a[0], a[1])), // utimes
        261 => Call::Special(Special::Futimesat(a[0], a[1], a[2])), // futimesat
        // Removed or x86_64-only syscalls with no arm64 equivalent:
        // _sysctl afs_syscall create_module epoll_ctl_old epoll_wait_old
        // get_kernel_syms get_thread_area getpmsg putpmsg query_module
        // security set_thread_area sysfs tuxcall uselib ustat vserver
        // memfd_secret.
        156 | 183 | 174 | 214 | 215 | 177 | 211 | 181 | 182 | 178 | 185 | 205
        | 139 | 184 | 134 | 136 | 236 | 447 => Call::NoSys,
        // Every remaining defined call is a direct number translation;
        // Bramble's private range passes through unchanged.
        _ => match direct(nr) {
            Some(n) => Call::Arm(n, a),
            None if (PRIVATE_FIRST..=PRIVATE_LAST).contains(&nr) => Call::Arm(nr, a),
            None => Call::NoSys,
        },
    }
}
// --- Part 2: pure conversion helpers (byte arrays in, byte arrays out) ---
//
