# The x86_64 syscall adapter

`linux_abi.rs` decides what an x86_64 number *means*; the adapter in
`src/arch/x86_64/syscall_adapter.rs` executes that decision at the two ends of
the call. `pre()` rewrites the trap frame before the dispatcher reads it —
`nr` becomes the arm64 number and the arguments the arm64 ones — and `post()`
converts whatever the shared dispatcher answered back into the x86_64 form,
once, before the value reaches `x[0]`. The 320 plain calls cost one table
lookup and no memory traffic; a small set of calls adds a bounded
post-fixup; calls that need native kernel state are handed off with a
sentinel; calls with no arm64 equivalent answer `-ENOSYS` without dispatching.

Everything is measured against the numbers in `linux_abi.rs`, which are the
source of truth for the wyse user-space build (they are not a copy of the
stock kernel's x86_64 table: here `utime` is 132, `fcntl` 72, `getdents` 78;
see `docs/x86_64-linux-abi.md`).

## Hook points

- **Entry.** On the Intel board only, immediately after the system-call
  registers have been read and before dispatch: the fast path reads the number
  at `src/shell/fast.rs:263`, the slow group path at `src/shell/group.rs:2103`,
  and the SMP core dispatches through `src/smp.rs:502`. Each calls
  `adapter::pre(&mut frame, &mut user_mem)`; `Pre::Run` falls through to the
  existing dispatch, `Pre::Done` is answered in place, `Pre::NoSys` answers
  `-ENOSYS`.
- **Exit.** Before the answer is written to `x[0]`: `src/shell/fast.rs:383`
  and `src/shell/group.rs:2139`. If `pre` returned a `Post` descriptor the
  answer passes through `adapter::post`; otherwise the write is untouched.
- **Dispatcher.** `syscall::call` (`src/syscall.rs:605`) is unchanged and sees
  only arm64 numbers and arm64 structures. On the arm64 board the adapter is
  not in the path at all.

The entry work is per-calling-core; nothing here waits on another core, so
there is no new core-0 traffic (CLAUDE.md).

## Pure by construction

`Frame` is `{ nr, a: [u64; 6], scratch }`; `UserMem` is `{ load, store }`. No
crate paths: the file compiles both in the kernel (a sibling of `linux_abi`
under `arch/x86_64`) and in the host test crate, where both modules are
pulled in with `#[path]` under `tools/x86abi-host/src/`. The kernel's
`UserMem` implementation maps to the existing user-memory copy helpers on the
task's page tables; the host tests use a sparse page map.

## Per-thread scratch

16 KiB per x86 thread, allocated once at thread creation (per-thread kernel
memory, zeroed; the kernel wiring is outside this file), never per call. No
locks: the thread owns it, `pre` runs on the calling core before dispatch and
`post` after the handler has returned, and no other core touches it in
between.

| offset   | size (B) | region   | used by                                          |
| -------- | -------- | -------- | ------------------------------------------------ |
| 0x0000   | 16       | `TS`     | one timespec: poll, select, time                 |
| 0x0010   | 32       | `TS_PAIR`| utimensat inline pair: utime, utimes, futimesat  |
| 0x0030   | 32       | `ITIM`   | alarm → setitimer old/new itimerval              |
| 0x0050   | 72       | `SEM`    | semctl semid_ds (arm64 size)                     |
| 0x00A0   | 8192     | `EPOLL`  | 512 arm64 epoll_events (16 B each)               |
| 0x20A0   | 4096     | `DIRENT` | getdents64 staging                               |

Total 12448 B, inside the 16 KiB. The per-call cost is bounded by these
sizes, not by the user's `count` or `max`: the getdents and epoll requests
are clamped to 4096 and 512 respectively, and the walk stops at the smaller
of the user buffer and the staging region.

## Cost model

- **320 plain calls.** One `translate` match plus a frame copy; no memory
  traffic. This is the whole adapter cost for the common case.
- **Timeout and pair rewrites** (poll, select, utime, utimes, futimesat,
  openat2, time, alarm): one small store into the scratch (16–32 B) and, for
  the timeval/utimbuf cases, one user load. `time` and `alarm` add one small
  post load and, for `time`, an 8-byte store at the user pointer.
- **Stat family** (stat, lstat, newfstatat, fstat): the handler writes its
  128-byte arm64 buffer into the user address exactly as on the arm64 board;
  the post re-reads those 128 bytes and writes the 144-byte x86_64 layout to
  the same hot page. Two extra page touches on a page that is already dirty
  and in the cache, on a call the desktop makes rarely.
- **fcntl F_GETFL:** one word of bit fiddling in the post.
- **epoll:** at most 512 events × (16 B scratch load + 12 B user store) in
  the post; `epoll_ctl` ADD/MOD do one 12 B load and one 16 B store in the
  pre.
- **getdents:** 512-byte window loads from the `DIRENT` staging plus at most
  4096 B of user stores per pass. Directory enumeration is memory-bound
  already; the conversion adds a comparable amount, not a multiple.
- **Sentinel and ENOSYS:** answered in the pre, no dispatch, no memory
  traffic.

There is no per-frame work beyond the single `translate` match, and no
allocation: the scratch is the only memory the adapter touches.

## The 25 specials

Strategies: **(a)** the pre-rewrite turns the call into a native arm64 one
(optionally with a helper structure in the scratch); **(b)** the pre leaves
the call nearly as-is and the post converts the answer; **(c)** the payload
structure bounces through the scratch in one or both directions; **(d)** the
frame keeps its x86_64 number and the adapter returns the sentinel so the
dispatcher calls the native kernel helper that owns that state.

| x86 nr | call                   | strategy | what happens                                        |
| ------ | ---------------------- | -------- | --------------------------------------------------- |
| 158    | arch_prctl             | (d)      | native: no arm64 equivalent, kernel helper          |
| 15     | rt_sigreturn           | (d)      | native: the x86_64 ucontext is interpreted in-kernel|
| 13     | rt_sigaction           | (d)      | native: SA_RESTORER handling differs from arm64     |
| 172    | iopl                   | ENOSYS   | no port I/O on this kernel                          |
| 173    | ioperm                 | ENOSYS   | ditto                                               |
| 154    | modify_ldt             | ENOSYS   | no segment table                                    |
| 72     | fcntl (F_GETFL)        | (b)      | post: `oflags_to_x86` on the returned flags         |
| 7      | poll (ms ≥ 0)          | (a)      | ms → timespec in `TS` → ppoll; ms < 0 is answered by `translate` itself as NULL ppoll |
| 23     | select (tv ≠ NULL)     | (a)      | 12-byte 32-bit timeval → timespec in `TS` → pselect6; NULL is answered by `translate` itself |
| 33     | dup2 (oldfd = newfd)   | (d)      | native fd check (fcntl F_GETFD), not a blind -1     |
| 4, 6, 262 | stat / lstat / newfstatat | (b) | handler writes arm64 128 B, post converts in place to the 144-byte x86_64 layout |
| 5      | fstat                  | (b)      | as stat                                             |
| 437    | openat2                | (a)      | `open_how.flags` patched in place to arm64 oflags; the fd answer is identical, no post |
| 66     | semctl                 | (c)      | IPC_SET: the 96-byte x86_64 semid_ds → the kernel's 48-byte perm wire in `SEM` (pre); IPC_STAT: the kernel's 88-byte blob → the 96-byte x86_64 semid_ds (post); IPC_RMID: as-is |
| 233    | epoll_ctl              | (c)      | ADD/MOD: the one 12-byte event unpacked to the 16-byte arm64 one in `EPOLL` |
| 232    | epoll_wait             | (c)      | arm64 has no `epoll_wait`: targets the **pwait** handler (22) with the milliseconds in a3 and a NULL mask (23 is `dup` on arm64); handler writes 16-byte events to `EPOLL`, post packs 12-byte ones into the user array |
| 281    | epoll_pwait            | (c)      | as epoll_wait, mask passes through                  |
| 441    | epoll_pwait2           | (c)      | as epoll_pwait                                      |
| 201    | time                   | (a)+(b)  | no arm64 time: clock_gettime(CLOCK_REALTIME, `TS`); post stores the 8-byte seconds (or returns them for a NULL pointer) |
| 96     | gettimeofday           | (a)+(b)  | no arm64 gettimeofday: clock_gettime(CLOCK_REALTIME, tv) directly into the user buffer; post rewrites the 8-byte nsec at +8 as the 32-bit usec (nsec/1000) with a zeroed pad, and zero-fills the 8-byte timezone at tz when non-null |
| 37     | alarm                  | (a)+(b)  | no arm64 alarm: one-shot setitimer, the seconds in the it_value slot of `ITIM` (zero interval); post reads the old seconds back |
| 132    | utime                  | (a)      | the 16-byte `{tv_sec i64, tv_usec i32}` with the old -1 sentinels (`(-1,-1)` → UTIME_NOW, `(-1,u)` → seconds zero, `(s,-1)` → subseconds zero) becomes the inline pair in `TS_PAIR` → utimensat; a NULL utimbuf is the handler's "now" (null array) |
| 235    | utimes                 | (a)      | two 16-byte `{sec i64, usec i32}` timevals, per-field `-1` sentinels (sec → UTIME_NOW, usec → zero subseconds), → the inline pair → utimensat |
| 261    | futimesat              | (a)      | as utimes with the caller's dirfd                   |

The utimensat target reads an *inline* 32-byte timespec pair (second half the
mtime), not the stock Linux pointer array: that is the convention of this
kernel's arm64 handler (`src/shell/files.rs:3278`), and the utime/utimes NULL
and -1 sentinels map onto its sentinels (`UTIME_OMIT = 0x3fff_fffe`, `UTIME_NOW =
0x3fff_ffff`). A zero usec is a plain zero, never an omit.

## The sentinel

`ADAPTER_NATIVE = -(1 << 62)`. It cannot collide with any legitimate answer:
errors are small negative values, fds and counts are small positives. The
dispatcher sees it in `x[0]`, re-derives the `Special` variant from the
unchanged x86_64 number, and calls the native helper. The adapter never
interprets signal state, port flags or segment descriptors itself.

## ABI notes found while wiring this

- **x86_64 `epoll_event` is packed.** The musl header
  (`generic-musl/sys/epoll.h`) puts `__attribute__((packed))` on the x86_64
  form: 12 bytes, `events` u32 at 0, `data` u64 at 4 (4-aligned, not 8). The
  arm64 form is 16 bytes with 4 padding bytes after `events`. The helper's
  pack/unpack shifts `data` down by 4.
- **The getdents wire layout** (getdents(2)): `d_ino` u64 @ 0, `d_off` u64
  @ 8, `d_reclen` u16 @ 16, `d_name` @ **18** NUL-terminated, zero padding,
  and `d_type` in the **last** byte of the record (offset `d_reclen - 1`),
  with `d_reclen = round_up(18 + strlen + 2, 8)`. The arm64 `dirent64` has
  its `d_type` at 18 and the name at 19, so the conversion is a shift of
  the name down one byte, not a block copy: `dirent64_to_linux_dirent`
  takes the source's strlen (bounded by the source record), 8-aligns the
  new reclen, zero-fills the padding, and puts `d_type` last; it returns 0
  if the record does not fit the target. The adapter's windowed walk sizes
  each output record with that returned reclen, advances the scratch by
  the *source* reclen, and stops — returning the bytes written so far,
  the getdents contract — when a record would not fit the rest of the user
  buffer: no partial writes, no overrun.
- **The x86_64 numbers are this kernel's own table.** They are the
  probe-verified set in `linux_abi.rs` (363 numbers), which the wyse
  user-space is built against; a few differ from the stock kernel's table
  (utime 132 not 137, fcntl 72 not 54, getdents 78 not 71).

## Tests

`tools/x86abi-host`: 42 tests — the 29 existing `linux_abi` checks plus 13
adapter tests over the fake sparse page-table `UserMem`: the stat round trip
(128 B arm64 in, 144-byte x86_64 out, field by field), fstat, the openat2
in-place flags patch, fcntl F_GETFL, the dup2/arch_prctl/rt_sig* sentinels,
poll with a real and an infinite timeout, time through clock_gettime (stored
and returned forms), utime/utimes NULL semantics (now, omit sentinel, pair
conversion), the getdents three-entry walk and the small-buffer stop, the
epoll three-event pack, the `-ENOSYS` answer, and the scratch layout fit.
