# x86_64 Linux user-space ABI on the arm64 kernel

This document describes the translation layer that lets x86_64 Linux user-space
processes run on the arm64 Bramble kernel. The kernel itself executes arm64
code; the Intel binary supplies its own instructions and its own copy of the
system-call ABI. The translation lives in `src/arch/x86_64/linux_abi.rs` and
is checked by the host-side crate `tools/x86abi-host/`.

Everything in this document was measured against the musl headers that the
Intel user space is built with (363 x86_64 numbers, 306 arm64 numbers) or
probe-compiled for both architectures.

## The translation model

`linux_abi.rs` maps an x86_64 number to one of:

- `Call::Arm(n)` — the arm64 number `n` accepts the arguments as-is. Most
  calls are of this kind; the kernel handler is unchanged.
- `Call::Special(Kind)` — the call is common to both ABIs but its number,
  argument encoding or payload layout differs, so the entry code must
  translate before dispatch.
- `Call::NoSys` — no arm64 equivalent exists; the call returns `-ENOSYS`.
- `Call::FcntlGetfl / FcntlSetFl` — the fcntl command decides:
  `F_GETFL` returns the arm-side value re-encoded for x86;
  `F_SETFL` converts the O_ flags before dispatch; every other command
  passes through with the arm64 number.

Counts, out of the 363 x86_64 numbers: 320 are `Arm` (295 direct, `clone`
which reorders its arguments, and the 24 x86-only numbers that have an
arm64 equivalent of the same shape), 24 are `Special`, 18 are `NoSys`, and
the one conditional `fcntl`.

## Special calls

The 24 `Special` variants and what the entry code must do:

| x86_64 call | arm64 target | what differs |
|---|---|---|
| arch_prctl | (handled) | x86-only state; emulate or `-ENOSYS` per option |
| rt_sigreturn | rt_sigreturn | frame layout is architecture specific |
| rt_sigaction | rt_sigaction | `sigaction` layout and the restorer encoding |
| iopl / ioperm / modify_ldt | (handled) | x86-only; return `-ENOSYS`/`-EINVAL` as appropriate |
| poll | pselect6-family | `struct pollfd` vs `fd_set`; 4-byte `revents` |
| select | pselect6 | 4-byte bit masks; the timeout is a `timeval` |
| dup2 | dup3 (flags=0) | dup2 has no arm64 number |
| getdents | getdents64 | 32-bit `d_ino`/`d_reclen` in the old layout |
| newfstatat / fstat | statx | the stat structs differ (below) |
| epoll_ctl | epoll_ctl | 12-byte packed event vs 16-byte aligned |
| fcntl (F_SETFL) | fcntl | O_ flags converted before dispatch |
| epoll_wait / epoll_pwait / epoll_pwait2 | same names | 12-byte events; the timeout is int-ms on both, only the mask pointer moves |
| fcntl (F_GETFL) | fcntl | flag bits re-encoded on return |
| openat2 | openat2 | `struct open_how` padding differs |
| semctl | semctl | `semid_ds` differs (below) |
| time | clock_gettime | reads CLOCK_REALTIME, stores 8 bytes |
| alarm | setitimer | seconds argument |
| utime | utimensat | two `utimbuf` → two `timespec` |
| futimesat | utimensat | same conversion, atomic |

## Struct layouts (probe-verified)

Sizes and offsets in bytes, little-endian. Where a table has one column the
layout is identical on both architectures; two columns mark the difference.

### stat

| field | x86_64 | arm64 |
|---|---|---|
| st_dev | 0 (8) | 0 (8) |
| st_ino | 8 (8) | 8 (8) |
| st_nlink | 16 (4) | 20 (4) |
| st_mode | 24 (4) | 16 (4) |
| st_uid | 28 (4) | 24 (4) |
| st_gid | 32 (4) | 28 (4) |
| __pad0 | 36 (4) | — |
| st_rdev | 40 (4) | 32 (4) |
| st_size | 48 (8) | 40 (8) |
| st_blksize | 56 (4) | 56 (4) |
| __pad2 | — | 60 (4) |
| st_blocks | 64 (8) | 64 (8) |
| st_atim / st_mtim / st_ctim | 72 / 88 / 104 (8+8 each) | 72 / 88 / 104 |
| reserved longs | 120 / 128 / 136 (3 × 8) | — |
| **size** | **144** | **128** |

The only differences are the nlink/mode order, the 32-bit uid/gid/rdev/
blksize on arm64, the 4-byte pad after gid on x86_64, and the three
reserved longs at the tail of the x86_64 struct.

`stat_arm_to_x86` and `stat_x86_to_arm` in `linux_abi.rs` are the only
converters; both are `const fn` so the entry path can inline them.

### Other structs identical on both (no translation needed)

| struct | size | notes |
|---|---|---|
| statfs | 120 | f_type@0, f_bsize@8, f_blocks@16, f_bfree@24, f_files@40, f_flags@80 |
| flock | 32 | l_type@0, l_whence@2, l_start@8, l_len@16, l_pid@24 |
| rlimit | 16 | rlim_cur@0, rlim_max@8 |
| sysinfo | 368 | |
| utsname | 390 | 64-char fields; nodename@65, release@130, machine@260 |
| iovec | 16 | base@0, len@8 |
| sigset | 8 | 65 bits, `USIG_SIZE = 8` on both |
| sockaddr | 16 | sa_family@0 |
| termios | 60 | iflag@0, oflag@4, cflag@8, lflag@12, c_cc@17 |
| winsize | 8 | ws_row@0, ws_col@2 |
| sembuf | 6 | sem_num@0, sem_op@2, sem_flg@4 |
| timeval / timespec | 16 / 16 | sec@0, usec/nsec@8 |
| msqid_ds | 120 | msg_perm@0, msg_cbytes@72, msg_qnum@80, msg_qbytes@88 |
| shmid_ds | 112 | shm_perm@0, shm_segsz@48, shm_atime@56 |
| semid_ds | 96 (x86) / 72 (arm) | arm lacks the two reserved longs at 64/72 |
| ucontext | 936 (x86) / 2496 (arm) | machine context; never translated, rebuilt per arch |

### dirent

x86_64 `struct dirent` (getdents): `d_ino`@0 (4), `d_off`@8 (8),
`d_reclen`@16 (4), `d_name`@20, with `d_type` in the last byte of the
name region. arm64 `dirent64`: `d_ino`@0 (8), `d_off`@8 (8),
`d_reclen`@16 (4), `d_name`@20, `d_type`@19 (before the name).
`dirent64_to_linux_dirent` rewrites the header, moves `d_type` to the end
of the name, and keeps 4-byte alignment.

### epoll_event

x86_64: 12 bytes, packed — `events`@0 (4), `data`@4 (8, 4-aligned).
arm64: 16 bytes — `events`@0 (4), pad@4 (4), `data`@8 (8).
`epoll_event_x86_to_arm` and the inverse move `data` down four bytes.
A batch of `n` events is converted one at a time; the kernel's arm64
`epoll_ctl` then sees a correctly aligned array.

## Flag translation

Only the bits that differ are translated; everything else passes through.

| flag | x86_64 | arm64 |
|---|---|---|
| O_DIRECT | 0x4000 | 0x10000 |
| O_LARGEFILE | 0x8000 | 0x20000 |
| O_DIRECTORY | 0x10000 | 0x4000 |
| O_NOFOLLOW | 0x20000 | 0x8000 |
| O_TMPFILE | 0x410000 (O_TMPFILE\|O_DIRECTORY) | 0x404000 |
| MAP_32BIT | 0x40 | (no arm64 equivalent) |

`O_ flags are converted by a `const fn` that swaps exactly these five
values; the common bits (RDONLY/WRONLY/APPEND/CREAT/EXCL/NOCTTY/NONBLOCK/
TRUNC/NOSYMFOLLOW/…) are identical and pass through untouched.

Identical on both, so never translated: SA_RESTART 0x10000000,
SA_NODEFER 0x40000000, SA_RESTORER 0x04000000, SA_SIGINFO 4, SA_ONSTACK
0x8000000; MAP_SHARED 1, MAP_PRIVATE 2, MAP_FIXED 0x10, MAP_ANONYMOUS
0x20, MAP_POPULATE 0x8000; PROT_READ 1 / WRITE 2 / EXEC 4 / NONE 0; the
AF_* and SOCK_* values; SOL_SOCKET 1 and the SO_* values; SHUT_RD 0 /
WR 1 / RDWR 2; the RLIMIT_* indices; the F_GETLK/SETLK/SETLKW command
numbers (5/6/7 on both 64-bit ABIs); TCGETS 5401, TCSETS 5402,
TIOCGWINSZ 5413 (decimal, probe-confirmed on both arches).

Signal numbers: 1–11 are identical; from 12 upward the two ABIs diverge
(x86_64's extra RT slots and arm64's real-time range start at 35, so the
numbers must be translated per call — the entry code owns that table).
Only `rt_sigprocmask` and friends carry the 8-byte sigset, which is
identical on both.

## Time conversion

`timeval` (usec) to `timespec` (nsec) is a `const fn` that rejects
`usec` outside `[0, 999999]` (returns `None` so the caller can map to
`-EINVAL`). `utime`/`futimesat` build a two-element timespec array the
same way. Millisecond timeouts (epoll, nanosleep) convert with floor
division so that negative (infinite) values are detected by the caller
and passed as NULL rather than converted.

## What the Intel entry code must do differently

1. Read the x86_64 number from the user's `orig_rax` equivalent and run
   `linux_abi::translate`.
2. For `Arm(n)`, dispatch to the arm64 handler with the registers as-is.
   `clone` is the only exception to register order: x86_64 passes
   (flags, stack, parent_tid, child_tid, tls) in (rdi, rsi, rdx, r10, r8)
   while the kernel's arm64 clone takes (flags, stack, parent_tid,
   tls, child_tid); the table swaps the last two so the Intel side
   keeps its own convention.
3. For `Special`, run the relevant conversion (stat, event, flags,
   timeout) before dispatch. The conversions are `const fn` over byte
   arrays; no allocation and no copying beyond the struct itself.
4. On return, reverse any conversion that re-encoded a value for the
   Intel side (stat, fcntl F_GETFL flags, time).
5. For `NoSys`, return `-ENOSYS` without touching the kernel dispatch.

Cost model: the hot path is one table lookup plus, for the handful of
`Special` calls that carry a payload, a 16–144-byte register/stack copy.
No path on the common `Arm(n)` case does more than the lookup; that is
the invariant the Pi 5 measurements check.

## Full syscall table (generated)

Regenerated by `tools/x86abi-host/scripts/gen_table.py`; kind 0/1/2/3 = Arm/Special/NoSys/conditional in the module's `CLASSIFY` const. The host test re-checks every row against `translate()`.

<!-- gen_table:begin -->
| x86_64 # | name | arm64 # | kind | notes |
|---|---|---|---|---|
| 0 | read | 63 | Arm | direct |
| 1 | write | 64 | Arm | direct |
| 2 | open | 56 | Arm | arguments re-encoded for arm64 |
| 3 | close | 57 | Arm | direct |
| 4 | stat | 79 | Special | stat payload via statx |
| 5 | fstat | 80 | Special | fstat payload via statx |
| 6 | lstat | 79 | Special | lstat via statx (AT_SYMLINK_NOFOLLOW) |
| 7 | poll | 73 | Arm* | conditional: fast path Arm, else Special (ppoll) |
| 8 | lseek | 62 | Arm | direct |
| 9 | mmap | 222 | Arm | direct |
| 10 | mprotect | 226 | Arm | direct |
| 11 | munmap | 215 | Arm | direct |
| 12 | brk | 214 | Arm | direct |
| 13 | rt_sigaction | 134 | Special | sigaction layout + restorer encoding |
| 14 | rt_sigprocmask | 135 | Arm | direct |
| 15 | rt_sigreturn | 139 | Special | signal frame is architecture specific |
| 16 | ioctl | 29 | Arm | direct |
| 17 | pread64 | 67 | Arm | direct |
| 18 | pwrite64 | 68 | Arm | direct |
| 19 | readv | 65 | Arm | direct |
| 20 | writev | 66 | Arm | direct |
| 21 | access | 48 | Arm | arguments re-encoded for arm64 |
| 22 | pipe | 59 | Arm | arguments re-encoded for arm64 |
| 23 | select | 72 | Arm* | conditional: fast path Arm, else Special (pselect6) |
| 24 | sched_yield | 124 | Arm | direct |
| 25 | mremap | 216 | Arm | direct |
| 26 | msync | 227 | Arm | direct |
| 27 | mincore | 232 | Arm | direct |
| 28 | madvise | 233 | Arm | direct |
| 29 | shmget | 194 | Arm | direct |
| 30 | shmat | 196 | Arm | direct |
| 31 | shmctl | 195 | Arm | direct |
| 32 | dup | 23 | Arm | direct |
| 33 | dup2 | 24 | Arm* | conditional: fast path Arm, else Special (dup3) |
| 34 | pause | 73 | Arm | ppoll(NULL) = sleep forever |
| 35 | nanosleep | 101 | Arm | direct |
| 36 | getitimer | 102 | Arm | direct |
| 37 | alarm | 103 | Special | seconds argument |
| 38 | setitimer | 103 | Arm | direct |
| 39 | getpid | 172 | Arm | direct |
| 40 | sendfile | 71 | Arm | direct |
| 41 | socket | 198 | Arm | direct |
| 42 | connect | 203 | Arm | direct |
| 43 | accept | 202 | Arm | direct |
| 44 | sendto | 206 | Arm | direct |
| 45 | recvfrom | 207 | Arm | direct |
| 46 | sendmsg | 211 | Arm | direct |
| 47 | recvmsg | 212 | Arm | direct |
| 48 | shutdown | 210 | Arm | direct |
| 49 | bind | 200 | Arm | direct |
| 50 | listen | 201 | Arm | direct |
| 51 | getsockname | 204 | Arm | direct |
| 52 | getpeername | 205 | Arm | direct |
| 53 | socketpair | 199 | Arm | direct |
| 54 | setsockopt | 208 | Arm | direct |
| 55 | getsockopt | 209 | Arm | direct |
| 56 | clone | 220 | Arm | arg order: tls/child_tid swapped for the kernel clone |
| 57 | fork | 220 | Arm | clone(SIGCHLD) |
| 58 | vfork | 220 | Arm | clone(CLONE_VM|CLONE_VFORK|SIGCHLD) |
| 59 | execve | 221 | Arm | direct |
| 60 | exit | 93 | Arm | direct |
| 61 | wait4 | 260 | Arm | direct |
| 62 | kill | 129 | Arm | direct |
| 63 | uname | 160 | Arm | direct |
| 64 | semget | 190 | Arm | direct |
| 65 | semop | 193 | Arm | direct |
| 66 | semctl | 191 | Special | semid_ds 96B x86 vs 72B arm |
| 67 | shmdt | 197 | Arm | direct |
| 68 | msgget | 186 | Arm | direct |
| 69 | msgsnd | 189 | Arm | direct |
| 70 | msgrcv | 188 | Arm | direct |
| 71 | msgctl | 187 | Arm | direct |
| 72 | fcntl | 25 | Arm* | conditional: fast path Arm, else Special (fcntl) |
| 73 | flock | 32 | Arm | direct |
| 74 | fsync | 82 | Arm | direct |
| 75 | fdatasync | 83 | Arm | direct |
| 76 | truncate | 45 | Arm | direct |
| 77 | ftruncate | 46 | Arm | direct |
| 78 | getdents | 61 | Special | old dirent layout; d_type at name end |
| 79 | getcwd | 17 | Arm | direct |
| 80 | chdir | 49 | Arm | direct |
| 81 | fchdir | 50 | Arm | direct |
| 82 | rename | 38 | Arm | arguments re-encoded for arm64 |
| 83 | mkdir | 34 | Arm | arguments re-encoded for arm64 |
| 84 | rmdir | 35 | Arm | rmdir via unlinkat(AT_REMOVEDIR) |
| 85 | creat | 56 | Arm | arguments re-encoded for arm64 |
| 86 | link | 37 | Arm | arguments re-encoded for arm64 |
| 87 | unlink | 35 | Arm | arguments re-encoded for arm64 |
| 88 | symlink | 36 | Arm | arguments re-encoded for arm64 |
| 89 | readlink | 78 | Arm | arguments re-encoded for arm64 |
| 90 | chmod | 53 | Arm | arguments re-encoded for arm64 |
| 91 | fchmod | 52 | Arm | direct |
| 92 | chown | 54 | Arm | arguments re-encoded for arm64 |
| 93 | fchown | 55 | Arm | direct |
| 94 | lchown | 54 | Arm | lchown via fchownat(AT_SYMLINK_NOFOLLOW) |
| 95 | umask | 166 | Arm | direct |
| 96 | gettimeofday | 113 | Special | reads CLOCK_REALTIME, stores 8 bytes |
| 97 | getrlimit | 163 | Arm | direct |
| 98 | getrusage | 165 | Arm | direct |
| 99 | sysinfo | 179 | Arm | direct |
| 100 | times | 153 | Arm | direct |
| 101 | ptrace | 117 | Arm | direct |
| 102 | getuid | 174 | Arm | direct |
| 103 | syslog | 116 | Arm | direct |
| 104 | getgid | 176 | Arm | direct |
| 105 | setuid | 146 | Arm | direct |
| 106 | setgid | 144 | Arm | direct |
| 107 | geteuid | 175 | Arm | direct |
| 108 | getegid | 177 | Arm | direct |
| 109 | setpgid | 154 | Arm | direct |
| 110 | getppid | 173 | Arm | direct |
| 111 | getpgrp | 155 | Arm | getpgid(0) when pid is zero |
| 112 | setsid | 157 | Arm | direct |
| 113 | setreuid | 145 | Arm | direct |
| 114 | setregid | 143 | Arm | direct |
| 115 | getgroups | 158 | Arm | direct |
| 116 | setgroups | 159 | Arm | direct |
| 117 | setresuid | 147 | Arm | direct |
| 118 | getresuid | 148 | Arm | direct |
| 119 | setresgid | 149 | Arm | direct |
| 120 | getresgid | 150 | Arm | direct |
| 121 | getpgid | 155 | Arm | direct |
| 122 | setfsuid | 151 | Arm | direct |
| 123 | setfsgid | 152 | Arm | direct |
| 124 | getsid | 156 | Arm | direct |
| 125 | capget | 90 | Arm | direct |
| 126 | capset | 91 | Arm | direct |
| 127 | rt_sigpending | 136 | Arm | direct |
| 128 | rt_sigtimedwait | 137 | Arm | direct |
| 129 | rt_sigqueueinfo | 138 | Arm | direct |
| 130 | rt_sigsuspend | 133 | Arm | direct |
| 131 | sigaltstack | 132 | Arm | direct |
| 132 | utime | 88 | Special | two timeval -> two timespec |
| 133 | mknod | 33 | Arm | arguments re-encoded for arm64 |
| 134 | uselib | none | NoSys | no arm64 equivalent |
| 135 | personality | 92 | Arm | direct |
| 136 | ustat | none | NoSys | no arm64 equivalent |
| 137 | statfs | 43 | Arm | direct |
| 138 | fstatfs | 44 | Arm | direct |
| 139 | sysfs | none | NoSys | no arm64 equivalent |
| 140 | getpriority | 141 | Arm | direct |
| 141 | setpriority | 140 | Arm | direct |
| 142 | sched_setparam | 118 | Arm | direct |
| 143 | sched_getparam | 121 | Arm | direct |
| 144 | sched_setscheduler | 119 | Arm | direct |
| 145 | sched_getscheduler | 120 | Arm | direct |
| 146 | sched_get_priority_max | 125 | Arm | direct |
| 147 | sched_get_priority_min | 126 | Arm | direct |
| 148 | sched_rr_get_interval | 127 | Arm | direct |
| 149 | mlock | 228 | Arm | direct |
| 150 | munlock | 229 | Arm | direct |
| 151 | mlockall | 230 | Arm | direct |
| 152 | munlockall | 231 | Arm | direct |
| 153 | vhangup | 58 | Arm | direct |
| 154 | modify_ldt | none | Special | x86-only local descriptor table |
| 155 | pivot_root | 41 | Arm | direct |
| 156 | _sysctl | none | NoSys | no arm64 equivalent |
| 157 | prctl | 167 | Arm | direct |
| 158 | arch_prctl | none | Special | x86-only processor state |
| 159 | adjtimex | 171 | Arm | direct |
| 160 | setrlimit | 164 | Arm | direct |
| 161 | chroot | 51 | Arm | direct |
| 162 | sync | 81 | Arm | direct |
| 163 | acct | 89 | Arm | direct |
| 164 | settimeofday | 170 | Arm | direct |
| 165 | mount | 40 | Arm | direct |
| 166 | umount2 | 39 | Arm | direct |
| 167 | swapon | 224 | Arm | direct |
| 168 | swapoff | 225 | Arm | direct |
| 169 | reboot | 142 | Arm | direct |
| 170 | sethostname | 161 | Arm | direct |
| 171 | setdomainname | 162 | Arm | direct |
| 172 | iopl | none | Special | x86-only IO privilege level |
| 173 | ioperm | none | Special | x86-only IO port permissions |
| 174 | create_module | none | NoSys | no arm64 equivalent |
| 175 | init_module | 105 | Arm | direct |
| 176 | delete_module | 106 | Arm | direct |
| 177 | get_kernel_syms | none | NoSys | no arm64 equivalent |
| 178 | query_module | none | NoSys | no arm64 equivalent |
| 179 | quotactl | 60 | Arm | direct |
| 180 | nfsservctl | 42 | Arm | direct |
| 181 | getpmsg | none | NoSys | no arm64 equivalent |
| 182 | putpmsg | none | NoSys | no arm64 equivalent |
| 183 | afs_syscall | none | NoSys | no arm64 equivalent |
| 184 | tuxcall | none | NoSys | no arm64 equivalent |
| 185 | security | none | NoSys | no arm64 equivalent |
| 186 | gettid | 178 | Arm | direct |
| 187 | readahead | 213 | Arm | direct |
| 188 | setxattr | 5 | Arm | direct |
| 189 | lsetxattr | 6 | Arm | direct |
| 190 | fsetxattr | 7 | Arm | direct |
| 191 | getxattr | 8 | Arm | direct |
| 192 | lgetxattr | 9 | Arm | direct |
| 193 | fgetxattr | 10 | Arm | direct |
| 194 | listxattr | 11 | Arm | direct |
| 195 | llistxattr | 12 | Arm | direct |
| 196 | flistxattr | 13 | Arm | direct |
| 197 | removexattr | 14 | Arm | direct |
| 198 | lremovexattr | 15 | Arm | direct |
| 199 | fremovexattr | 16 | Arm | direct |
| 200 | tkill | 130 | Arm | direct |
| 201 | time | 113 | Special | reads CLOCK_REALTIME, stores 8 bytes |
| 202 | futex | 98 | Arm | direct |
| 203 | sched_setaffinity | 122 | Arm | direct |
| 204 | sched_getaffinity | 123 | Arm | direct |
| 205 | set_thread_area | none | NoSys | no arm64 equivalent |
| 206 | io_setup | none | Arm | direct |
| 207 | io_destroy | 1 | Arm | direct |
| 208 | io_getevents | 4 | Arm | direct |
| 209 | io_submit | 2 | Arm | direct |
| 210 | io_cancel | 3 | Arm | direct |
| 211 | get_thread_area | none | NoSys | no arm64 equivalent |
| 212 | lookup_dcookie | 18 | Arm | direct |
| 213 | epoll_create | 20 | Arm | epoll_create1(0) |
| 214 | epoll_ctl_old | none | NoSys | no arm64 equivalent |
| 215 | epoll_wait_old | none | NoSys | no arm64 equivalent |
| 216 | remap_file_pages | 234 | Arm | direct |
| 217 | getdents64 | 61 | Arm | direct |
| 218 | set_tid_address | 96 | Arm | direct |
| 219 | restart_syscall | 128 | Arm | direct |
| 220 | semtimedop | 192 | Arm | direct |
| 221 | fadvise64 | 223 | Arm | direct |
| 222 | timer_create | 107 | Arm | direct |
| 223 | timer_settime | 110 | Arm | direct |
| 224 | timer_gettime | 108 | Arm | direct |
| 225 | timer_getoverrun | 109 | Arm | direct |
| 226 | timer_delete | 111 | Arm | direct |
| 227 | clock_settime | 112 | Arm | direct |
| 228 | clock_gettime | 113 | Arm | direct |
| 229 | clock_getres | 114 | Arm | direct |
| 230 | clock_nanosleep | 115 | Arm | direct |
| 231 | exit_group | 94 | Arm | direct |
| 232 | epoll_wait | 22 | Special | 12-byte events; mask pointer moves |
| 233 | epoll_ctl | 21 | Special | 12-byte packed event, 4-byte data offset |
| 234 | tgkill | 131 | Arm | direct |
| 235 | utimes | 88 | Special | two timeval -> two timespec |
| 236 | vserver | none | NoSys | no arm64 equivalent |
| 237 | mbind | 235 | Arm | direct |
| 238 | set_mempolicy | 237 | Arm | direct |
| 239 | get_mempolicy | 236 | Arm | direct |
| 240 | mq_open | 180 | Arm | direct |
| 241 | mq_unlink | 181 | Arm | direct |
| 242 | mq_timedsend | 182 | Arm | direct |
| 243 | mq_timedreceive | 183 | Arm | direct |
| 244 | mq_notify | 184 | Arm | direct |
| 245 | mq_getsetattr | 185 | Arm | direct |
| 246 | kexec_load | 104 | Arm | direct |
| 247 | waitid | 95 | Arm | direct |
| 248 | add_key | 217 | Arm | direct |
| 249 | request_key | 218 | Arm | direct |
| 250 | keyctl | 219 | Arm | direct |
| 251 | ioprio_set | 30 | Arm | direct |
| 252 | ioprio_get | 31 | Arm | direct |
| 253 | inotify_init | 26 | Arm | inotify_init1(0) |
| 254 | inotify_add_watch | 27 | Arm | direct |
| 255 | inotify_rm_watch | 28 | Arm | direct |
| 256 | migrate_pages | 238 | Arm | direct |
| 257 | openat | 56 | Arm | arguments re-encoded for arm64 |
| 258 | mkdirat | 34 | Arm | direct |
| 259 | mknodat | 33 | Arm | direct |
| 260 | fchownat | 54 | Arm | direct |
| 261 | futimesat | 88 | Special | two timeval -> two timespec |
| 262 | newfstatat | 79 | Special | newfstatat payload via statx |
| 263 | unlinkat | 35 | Arm | direct |
| 264 | renameat | 38 | Arm | direct |
| 265 | linkat | 37 | Arm | direct |
| 266 | symlinkat | 36 | Arm | direct |
| 267 | readlinkat | 78 | Arm | direct |
| 268 | fchmodat | 53 | Arm | direct |
| 269 | faccessat | 48 | Arm | direct |
| 270 | pselect6 | 72 | Arm | direct |
| 271 | ppoll | 73 | Arm | direct |
| 272 | unshare | 97 | Arm | direct |
| 273 | set_robust_list | 99 | Arm | direct |
| 274 | get_robust_list | 100 | Arm | direct |
| 275 | splice | 76 | Arm | direct |
| 276 | tee | 77 | Arm | direct |
| 277 | sync_file_range | 84 | Arm | direct |
| 278 | vmsplice | 75 | Arm | direct |
| 279 | move_pages | 239 | Arm | direct |
| 280 | utimensat | 88 | Arm | direct |
| 281 | epoll_pwait | 22 | Special | 12-byte events; mask pointer moves |
| 282 | signalfd | 74 | Arm | signalfd4(mask = 8 bytes, 0) |
| 283 | timerfd_create | 85 | Arm | direct |
| 284 | eventfd | 19 | Arm | eventfd2(initval, 0) |
| 285 | fallocate | 47 | Arm | direct |
| 286 | timerfd_settime | 86 | Arm | direct |
| 287 | timerfd_gettime | 87 | Arm | direct |
| 288 | accept4 | 242 | Arm | direct |
| 289 | signalfd4 | 74 | Arm | direct |
| 290 | eventfd2 | 19 | Arm | direct |
| 291 | epoll_create1 | 20 | Arm | direct |
| 292 | dup3 | 24 | Arm | direct |
| 293 | pipe2 | 59 | Arm | direct |
| 294 | inotify_init1 | 26 | Arm | direct |
| 295 | preadv | 69 | Arm | direct |
| 296 | pwritev | 70 | Arm | direct |
| 297 | rt_tgsigqueueinfo | 240 | Arm | direct |
| 298 | perf_event_open | 241 | Arm | direct |
| 299 | recvmmsg | 243 | Arm | direct |
| 300 | fanotify_init | 262 | Arm | arguments re-encoded for arm64 |
| 301 | fanotify_mark | 263 | Arm | direct |
| 302 | prlimit64 | 261 | Arm | direct |
| 303 | name_to_handle_at | 264 | Arm | direct |
| 304 | open_by_handle_at | 265 | Arm | arguments re-encoded for arm64 |
| 305 | clock_adjtime | 266 | Arm | direct |
| 306 | syncfs | 267 | Arm | direct |
| 307 | sendmmsg | 269 | Arm | direct |
| 308 | setns | 268 | Arm | direct |
| 309 | getcpu | 168 | Arm | direct |
| 310 | process_vm_readv | 270 | Arm | direct |
| 311 | process_vm_writev | 271 | Arm | direct |
| 312 | kcmp | 272 | Arm | direct |
| 313 | finit_module | 273 | Arm | direct |
| 314 | sched_setattr | 274 | Arm | direct |
| 315 | sched_getattr | 275 | Arm | direct |
| 316 | renameat2 | 276 | Arm | direct |
| 317 | seccomp | 277 | Arm | direct |
| 318 | getrandom | 278 | Arm | direct |
| 319 | memfd_create | 279 | Arm | direct |
| 320 | kexec_file_load | 294 | Arm | direct |
| 321 | bpf | 280 | Arm | direct |
| 322 | execveat | 281 | Arm | direct |
| 323 | userfaultfd | 282 | Arm | direct |
| 324 | membarrier | 283 | Arm | direct |
| 325 | mlock2 | 284 | Arm | direct |
| 326 | copy_file_range | 285 | Arm | direct |
| 327 | preadv2 | 286 | Arm | direct |
| 328 | pwritev2 | 287 | Arm | direct |
| 329 | pkey_mprotect | 288 | Arm | direct |
| 330 | pkey_alloc | 289 | Arm | direct |
| 331 | pkey_free | 290 | Arm | direct |
| 332 | statx | 291 | Arm | direct |
| 333 | io_pgetevents | 292 | Arm | direct |
| 334 | rseq | 293 | Arm | direct |
| 424 | pidfd_send_signal | 424 | Arm | direct |
| 425 | io_uring_setup | 425 | Arm | direct |
| 426 | io_uring_enter | 426 | Arm | direct |
| 427 | io_uring_register | 427 | Arm | direct |
| 428 | open_tree | 428 | Arm | direct |
| 429 | move_mount | 429 | Arm | direct |
| 430 | fsopen | 430 | Arm | direct |
| 431 | fsconfig | 431 | Arm | direct |
| 432 | fsmount | 432 | Arm | direct |
| 433 | fspick | 433 | Arm | direct |
| 434 | pidfd_open | 434 | Arm | direct |
| 435 | clone3 | 435 | Arm | direct |
| 436 | close_range | 436 | Arm | direct |
| 437 | openat2 | 437 | Special | struct open_how layout |
| 438 | pidfd_getfd | 438 | Arm | direct |
| 439 | faccessat2 | 439 | Arm | direct |
| 440 | process_madvise | 440 | Arm | direct |
| 441 | epoll_pwait2 | 441 | Special | 12-byte events; mask pointer moves |
| 442 | mount_setattr | 442 | Arm | direct |
| 444 | landlock_create_ruleset | 444 | Arm | direct |
| 445 | landlock_add_rule | 445 | Arm | direct |
| 446 | landlock_restrict_self | 446 | Arm | direct |
| 447 | memfd_secret | none | NoSys | no arm64 equivalent |
| 448 | process_mrelease | 448 | Arm | direct |
| 449 | futex_waitv | 449 | Arm | direct |
| 450 | set_mempolicy_home_node | 450 | Arm | direct |
| 451 | cachestat | 451 | Arm | direct |
| 452 | fchmodat2 | 452 | Arm | direct |
<!-- gen_table:end -->
