# What the kernel gives WebKit (and Node)

WPE WebKit and Cog run as ordinary Linux programs: Cog is a Wayland client of `wayland.app`, and it
starts `WPEWebProcess` and `WPENetworkProcess` as child processes that talk over AF_UNIX sockets and
share memory through memfds. All of them go through the ordinary program layer (`src/shell/group.rs`
and `run_call` in `src/shell/app.rs`), not the smaller window-app layer in `src/shell/proc.rs`. That
holds in kiosk mode too: the window server starts a Wayland client such as Cog as an ordinary
program (`program` in `src/shell/service.rs`), not as a window app.

`make test-webkern` builds `user/linux/webkern` (one test program, a no-JIT copy of it and a 68 MiB
library with TLS), boots BOARD=virt and then BOARD=pi3 under QEMU and runs every area as one command.
Each failed check is printed as `BAD AREA: what was expected (what happened)`, with any console
line the kernel printed meanwhile. `make webkern-run BOARD=virt` runs one board; `WEBKERN_NOTES=1`
also prints the notes (timings, which optional files exist).

| area | what is checked | what was missing and is now there |
|---|---|---|
| unix | stream, seqpacket and datagram pairs and named sockets, fd passing with `SCM_RIGHTS`, `SCM_CREDENTIALS`, `MSG_CTRUNC`, shutdown, poll, `SO_PEERCRED`, big writes | `MSG_PEEK` and `MSG_WAITALL` on socket pairs (`src/shell/streamrecv.rs`) |
| shm | `memfd_create` with sealing, `MAP_SHARED` across fork and fd passing, `shm_open`, `ftruncate` growing and shrinking, `madvise` | nothing |
| events | eventfd (counter and semaphore), timerfd (relative, absolute, cancel-on-set), epoll with many fds, `EPOLLONESHOT`, `EPOLLET`, `ppoll` with more than 64 fds | `EPOLLET` reported every scan (`src/shell/edge.rs`); `ppoll` refused more than 64 fds (now up to the fd limit) |
| jit | RW to RX `mprotect` round trips, patching code from EL0 with `dc cvau`/`ic ivau`, code run on other cores after a patch, JSC's 512 MiB RWX pool, a memfd mapped twice (RW and RX), `DC ZVA` | no way to get write+execute memory at all (see "JIT memory" below) |
| vm | 8 GiB of `PROT_NONE` reservations, `MAP_NORESERVE` commits, `MAP_FIXED` over reservations, `mremap`, guard pages, `/proc/self/statm` and `status` | `/proc/self/statm`, `status` with `VmRSS` and `Threads`, `smaps_rollup` (`src/shell/ownproc.rs`) |
| suspend | signals sent to one thread with `tgkill`, a handler that waits on a semaphore (the way WTF suspends threads), register state seen in the `ucontext`, `SA_ONSTACK`, `sigaltstack`, `si_code` for faults | `sigaltstack` was accepted but ignored: handlers now run on the alternate stack and `uc_stack` is filled in (`src/shell/altstack.rs`); faults now carry `SEGV_MAPERR`, `SEGV_ACCERR` or `BUS_ADRERR` (`src/shell/faultcode.rs`) |
| spawn | a crash in one thread ending the whole process, `posix_spawn`, `vfork`, close-on-exec, `/proc/self/fd` (glib's fd walk), `PR_SET_PDEATHSIG`, `prctl` and `/proc/self/task/TID/comm` thread names, `pidfd_open` fallback, `/bin/sh -c` over a socket pair (how libuv gives a child its stdio) | the shell could not read or write a socket pair as its stdin or stdout, so Node's `child_process.exec` and npm scripts got status 130 and no output (`src/shell/sock.rs`); `PR_SET_PDEATHSIG`; `/proc/self/fd`, `/proc/self/task` and per-thread `comm` and `status` (`src/shell/threads.rs`, `src/shell/ownproc.rs`); a name longer than 15 bytes was kept whole |
| misc | `CNTVCT_EL0` and `CNTFRQ_EL0` read from EL0, `CLOCK_*` ids, `clock_nanosleep` absolute, `CLOCK_PROCESS_CPUTIME_ID`, `CLOCK_THREAD_CPUTIME_ID` and `pthread_getcpuclockid`, futex wait/wake/requeue/bitset (and requeue across two processes running the same program), `sched_*`, `sched_setattr`, `setpriority` per thread, sysconf, `/proc` files GLib and WebKit read, netlink route sockets, inotify, 120 threads, `dlopen` of a 68 MiB library with TLS | EL0 could not read the virtual counter, so V8's and abseil's cycle clocks crashed with "system register access" (`CNTKCTL_EL1.EL0VCTEN` is now set, as on Linux); `FUTEX_REQUEUE` moved waiters of any process with a waiter at the same address, so a program spawned by a copy of itself (Node starting Node) hung in a condition variable (now only the caller's own threads, or shared memory); CPU-time clocks (`src/shell/cputime.rs`); `FUTEX_WAIT_BITSET`/`FUTEX_WAKE_BITSET` masks (`src/shell/futexbits.rs`); `sched_setattr`/`sched_getattr` (`src/shell/schedattr.rs`); `io_uring_setup` (425 to 427) printed "unknown system call" into the output of every Node child run from a script (now a quiet ENOSYS, and libuv uses epoll); private file maps were copied in whole (now paged in on demand); missing `/sys` files said EACCES instead of ENOENT |

## JIT memory

Bramble keeps write and execute apart: `mmap` and `mprotect` refuse `PROT_WRITE|PROT_EXEC` with
EACCES, and memory backed by an object (a memfd, `shm_open`, a shared file map) cannot be made
executable. JavaScriptCore on Linux reserves its JIT pool with
`mmap(512 MiB, PROT_READ|PROT_WRITE|PROT_EXEC, MAP_PRIVATE|MAP_ANONYMOUS|MAP_NORESERVE)`, and V8
needs RWX code space unless it runs with `--jitless`; refused, JSC falls back to its interpreter
and V8 stops.

A program can now ask for JIT memory. Either:

- an `.app` lists the `jit` permission in its manifest (`bramble-app` and `pack` accept it), or
- a plain ELF program carries a note: name `Bramble`, type 1, a 4-byte descriptor with bit 0 set.
  Linking this file into the program adds it (`sdk/ports/node/jitnote.S`,
  `user/linux/webkern/jitnote.S`):

```asm
.section .note.bramble.jit,"a",%note
.balign 4
.long 8
.long 4
.long 1
.asciz "Bramble"
.balign 4
.long 1
.section .note.GNU-stack,"",%progbits
```

For such a program (`Mm.jit` in `src/task.rs`, read in `src/jitnote.rs` and `src/app.rs`)
anonymous memory may be mapped or `mprotect`ed write+execute, and memfd or shared memory may be
mapped executable, so both JSC's RWX pool and a dual mapping (one RW view, one RX view of the same
memfd) work. Only the main program's note counts; a library cannot ask. The mark lasts until the
next `exec`. Programs without it behave as before: the `jit` area runs `webkern-nojit` and checks
that it is still refused all three. The kernel still cleans the data cache and invalidates the
instruction cache whenever a page becomes executable; code patched in place in an RWX page needs
the program's own `dc cvau`/`ic ivau` (`__builtin___clear_cache`), as on Linux.

For WebKit: give `cog.app` the `jit` permission only if Cog itself runs JS; the process that needs
it is `WPEWebProcess`. Link the note object into it (`-Wl,` nothing special: add `jitnote.o` to its
link line). That relinks one program, not WebKit.

## Private file maps

A `MAP_PRIVATE` map of a file used to be read in full at `mmap` time, so every process that loaded
a 68 MiB library paid 68 MiB. Now (`src/shell/lazymap.rs`, `map_private` and the fault paths in
`src/task.rs`) the pages come from the same page cache shared file maps use, read only when
touched and shared read-only between processes; a write copies the page into the process. msync
and munmap never write a private map back. `madvise(MADV_DONTNEED)` drops the copies, so the file's
contents show again, as on Linux. Pages wholly past the end of the file give SIGBUS.

## Programs bigger than 64 MiB

An ELF program, a `.app` image and a files package may now be up to 256 MiB each (they were 64 MiB;
`pack` and `pkg` take the same limit). The whole image is still read and copied in at `exec` and
copied on `fork`, so a 90 MiB program costs 90 MiB per process; Node is the case in point.

## Scripts with `#!`

`execve` already followed `#!`. Typed at the shell prompt, a script whose interpreter is an ELF
program now runs too (`src/shell/shebang.rs`); one naming `/bin/sh` still says "not a Bramble app".

## Node and npm

`make node` builds Node.js 26.15.0 (MIT, with npm) as one static PIE with small ICU, in the pinned
Alpine container with Bramble's own gcc (like `make llvm`), and packs it as `build/node/pkg/node.pkg`:
`/usr/bin/node` (a 90 MiB `.app` with the `home`, `drives`, `network`, `shell` and `jit`
permissions), `/usr/lib/node_modules/npm`, and `/usr/bin/npm` and `/usr/bin/npx` as two-line
`#!/usr/bin/node` scripts. The binary also carries the JIT note, so V8 runs with its JIT.
`make test-node BOARD=virt` (2 GiB) or `BOARD=pi3` (1 GiB) boots it under QEMU and runs
`user/linux/nodetest/run.js`: JIT and `--jitless`, files, timers, worker threads with `Atomics`,
child processes, pipes, `/bin/sh -c` and `child_process.exec`, HTTP and AF_UNIX servers, crypto
and zlib, then `npm --version`, `npm pack`, `npm init -y`, an offline `npm install` of the packed
tarball, `npm run` of a script and, when `registry.npmjs.org` resolves, `npm install is-number`
from the registry. All 34 checks pass on virt; on raspi3b the registry does not resolve, and the
other 33 pass. A hot loop runs in about 50 ms on virt with the JIT. Without a writable card,
memory storage (a quarter of free memory) holds `node.pkg` (99 MiB) and its files only with about
1 GiB of RAM, so install it on a card. Being over 64 MiB, it goes in `pool/index-large` (see Large
packages in the README). The kernel headers the build needs (`sdk/ports/node/include/linux/*.h`)
are small ones written for this port.

## Not done

- The desktop starts only window apps itself; Launchpad opens Cog in a Terminal (browser item 3).
  That is the window server's launcher, not a system call.
- `pidfd_open` (434) is unknown; GLib falls back to `waitpid`.
- `sched_setattr` takes no utilisation clamps (EOPNOTSUPP) and no `SCHED_DEADLINE` (EPERM);
  WebKit retries without the clamp.
- Window apps (`src/shell/proc.rs`) still limit `ppoll` to 64 fds and ignore `TIMER_ABSTIME` in
  `clock_nanosleep`; nothing WebKit runs uses that layer.
- The program image itself is still loaded eagerly (see above).

## Testing on hardware

Not run on a real Pi. Every check passes on QEMU virt and raspi3b, but QEMU does not model the
caches, so the JIT checks that matter most on hardware are the cross-core patch (`code patched
on one core runs on another`) and `DC ZVA` with the real line sizes. To check on a Pi 3B, 4 or 5:

1. `make webkern-run BOARD=virt` once, then copy `build/webkern/usr/bin/webkern`,
   `build/webkern/usr/bin/webkern-nojit` and `build/webkern/usr/lib/libwkbig.so` into a folder
   `webkern` in your home folder on the card.
2. Log in at the console or in Terminal and run
   `LD_LIBRARY_PATH=$HOME/webkern $HOME/webkern/webkern`.
3. It prints `ok`, `note` and `BAD` lines per area and ends with `webkern: all ok` or
   `webkern: N failed`. The `jit` area should print `CTR_EL0 reads from EL0` with I-line and
   D-line sizes of 64 bytes, and `DC ZVA zeroes one 64-byte block`.

For Node: install `node.pkg` with `pkg`, or copy it out of `build/node/stage/node`, and run
`node /usr/lib/nodetest/run.js` after copying `user/linux/nodetest/run.js` there; it ends with
`nodetest: all ok`.
