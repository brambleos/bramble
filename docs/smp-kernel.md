# The multi-core kernel

Until 0.60 every system call and page fault was answered on core 0, and cores 1–3 only ran user code (see [core0.md](core0.md)). This note is the plan and the rulebook for answering calls on the core that made them: which kernel state may be touched from which core, the lock that guards it, the order locks are taken in, and what stays on core 0. Any code that runs on cores 1–3 must follow it.

## How a call is answered

Core 0 still owns the scheduler. It picks a thread, fills in the thread's *fast context* (below) and posts it to a free core with `smp::post_fast`. The core runs the thread until its slice ends (`AWAY_US`, 4 ms) or the thread traps:

- A system call the calling core can answer (the *fast calls*, below) is answered there and the thread goes straight back to user mode. No core-0 round trip.
- Any other call, or a fast call that cannot finish locally (a fault reading user memory, a seccomp verdict other than allow, a kick from core 0), ends the run with the call untouched; core 0 answers it as before.
- A fast call that blocks (futex wait, nanosleep) *parks* the thread on the calling core: the core waits with `wfe` until the thread is woken, its time is up, core 0 kicks it, core 0 wants the core for another thread, or the slice ends. In the last three cases the run ends with the thread still blocked, and core 0 takes over the wait (`Park::Futex`, `Park::Sleep`) with nothing lost: the thread stays in the futex table.

Core 0 never touches a posted thread's `Task`. Everything a fast call needs besides the `Task` is either in its fast context, which core 0 fills before posting and does not change while the thread is posted, or in state guarded by the locks below.

## Who owns what

| State | Scope | Where it lives | Guard |
|---|---|---|---|
| Registers, TLS, single-step flag | thread | `Task` | owned by whichever core runs the thread; core 0 only touches it while the thread is not posted |
| Slot (posted task, deadline, trap, kick, parked state) | core | `smp::SLOTS` | atomics; core 0 writes before `POSTED` (release), the core writes before `FINISHED` (release) |
| Current address space, single-step and recovery flags | core | `task::CURRENT`, `task::STEPPING`, `exception::RECOVER` | only the owning core writes them |
| Fast context: pid, tgid, credentials, seccomp filters, sleep rule | thread | `Member::fast`, a `Box` that does not move | written by core 0 while the thread is not posted; read by the calling core |
| Futex wait cell (`Sleeper`): state, key, bitset, where it is parked | thread | `Arc<Sleeper>` in the member and in the futex table | atomics; key and bitset change only under the bucket lock |
| Futex wait table | global | `futex::TABLE`, 256 hashed buckets | one ticket lock per bucket |
| Seccomp filter chain | thread | `Arc<Vec<Arc<Filter>>>`, copy-on-write | immutable once built; a new filter makes a new chain |
| Signal state (pending, mask, actions), park, ptrace state | thread / process | `Member` in its `Group` | core 0 only |
| File table and descriptions | process / shared | `Rc<RefCell<..>>` in `files` | core 0 only |
| File table mirror: per descriptor, the shared object behind a pipe end or eventfd, or "always ready" for files | process | `files::Mirror`, an `Arc<SpinLock<Vec<Option<Quick>>>>` beside the table | written by core 0 in `Table::place`, `exec` and `fork`, read under its lock by the calling core |
| Pipe buffer and its reader and writer counts | shared | `Arc<SpinLock<Pipe>>` | its lock; never held across user memory access on core 0 |
| Eventfd counter | shared | `Arc<event::Counter>` | an atomic |
| Connected Unix stream socket: its two pipes | shared | the same `Arc<SpinLock<Pipe>>` as pipes; the pipe also counts bytes pushed and taken (stream positions) and pending fd attachments (`marks`) | the pipe lock |
| Passed fds waiting in a stream (`Rights`), other sockets, `epoll`/`timerfd`/`signalfd` state | shared | `Rc<RefCell<..>>` | core 0 only |
| Memory map (`Mm`: VMAs, page tables, `used`, objects) | process | `Rc<MmCell>`: the `RefCell<Mm>` behind a gate word | core 0 holds the gate while any borrow is live (nested borrows count, so the `RefCell` rules are unchanged); cores 1–3 take it only to answer a fault on an anonymous page, and give up at once if core 0 has it |
| Kernel heap | global | `heap::HEAP` | ticket lock, leaf |
| Process list, VFS, drivers, window server, consoles | global | various | core 0 only (their `SpinLock`s are for core 0's fibers and interrupt paths) |

## Locks

`sync::SpinLock` is a ticket lock: a 32-bit word holding the next ticket and the ticket being served, taken with one `fetch_add` and released with a store of the owner half. Interrupts are masked while it is held, so a lock taken on core 0 cannot be re-entered by core 0's own interrupt handler, and a holder is never preempted. Tickets make it fair: a core spinning on a busy bucket is served in turn and cannot starve.

Lock order, outermost first. A path may take a later lock while holding an earlier one, never the reverse:

1. futex bucket locks, in increasing bucket index when two are held (requeue);
2. a file table mirror lock;
3. an epoll set lock (cores 1–3 copy the set's `Arc` out of the mirror and drop the mirror lock before taking it; core 0 takes it with nothing else held and never reads readiness under it);
4. a pipe lock (`ppoll` on cores 1–3 polls pipes while holding the mirror lock, `epoll_pwait` while holding the set lock; nothing takes a mirror or set lock while holding a pipe lock), `FIFOS` before a pipe lock; or an open file's position claim (a bit in `Pos`, not a lock: cores 1–3 only try it, core 0 spins on it only while one call on another core finishes); or the network stack lock `NET` (cores 1–3 take it for one TCP read or one TCP, UDP or listener readiness check, holding at most a mirror or set lock, never a pipe lock; core 0 takes it holding none of those, and nothing under it but driver state and the heap);
5. an open file's pages link (`Pos::pages`, held only to copy or upgrade the `Weak`);
6. a `Pages` lock (cores 1–3 only `try_lock` it);
7. the name cache lock (`vfs::names`; `newfstatat` and `faccessat` on cores 1–3 take it holding no other lock, once per path part, and copy the entry out);
8. the notify queue, or the inotify registry lock (cores 1–3 take it for one readiness check under a mirror or set lock);
9. `seccomp` log lock;
10. the heap lock (any allocation, including a `Vec` push under a bucket, set or pipe lock).

The VFS's `FILES` map lock is taken only on core 0 (`task::file_pages`), and never while a pages link or `Pages` lock is held.

The address-space gate sits outside this list. Cores 1–3 take it holding no other lock and take only the heap lock under it, and core 0 never waits for it while holding the heap lock, so it cannot close a cycle. Core 0 spins for it only while another core finishes one fault (a heap allocation and a page of zeroes).

Rules for code on cores 1–3:

- No `Rc`, `RefCell` or `Cell` reached from a posted thread, other than the thread's own `Task` fields. Objects that cross cores are `Arc` with interior atomics or a lock.
- No `println!` and no `process::current()`: the console and the current-process marker belong to core 0. Anything that would log falls back to core 0.
- User memory is read and written only with `exception::load_user` / `store_user` (unprivileged `ldtr`/`sttr` with fault recovery), never through `Mm`. A fault means: fall back to core 0, which pages the memory in. The recovered fault enters the kernel's own exception vectors, whose stack-overflow test looks at SP bit 18, so the stacks of cores 1–3 sit in the low half of a 512 KiB block (`link.ld` asserts it). When they did not, every recovered fault on cores 1–3 was reported as a stack overflow.
- Never block on anything but a futex or a sleep, and never wait for core 0.
- After setting a sleeper's state, wake waiters with `sev`; if a woken waiter is parked on core 0, also bump `smp::notes()` and, from cores 1–3, raise the wake interrupt on core 0.

## Kicks, demand and the slice

- **Kick** (`smp::kick(core)`): core 0 sets the slot's kick flag and signals. A running thread notices at its next system call: an unanswered call goes to core 0, an answered one returns to core 0 right after. A parked thread hands its wait to core 0 at once. Core 0 kicks when it raises a signal for a posted thread, stops it, recalls it (exec, exit, group teardown), syncs a seccomp filter onto it (`TSYNC`), or changes the credentials of a process with a posted thread. A kick read on the calling core is preceded by `dmb ish`, so a call that starts after the change that caused a kick is visible cannot use stale state.
- **Reclaim** (`smp::reclaim(mask)`): when a process group's thread finds no free core in its mask, core 0 kicks one core of that mask whose thread is parked in a wait and not already kicked. That one wait is handed back and the core is free at once, not at the end of the parked thread's slice. The thread that wanted the core waits up to 1 ms (`WANT_US`) for it without being picked: its group rests until a core finishes or is collected (collecting a slot during a reclaim bumps `smp::notes()`, which wakes resting groups) or the 1 ms is up, and it runs on core 0 only if no core frees in that time (`waited_out` on the `reclaims` line of `/proc/bramble/speed`); a thread whose mask leaves out core 0 reclaims again instead. A wait that was handed back is reposted only while a core of its mask is free and no reclaim is in its 1 ms window, and never reclaims one; otherwise core 0 answers it. So two waits cannot keep evicting each other, and a reclaimed core is not taken back by the wait it just handed back.
- **Demand** (`smp::want()`): bumps a counter and signals; every thread parked on cores 1–3 hands its wait back. It is raised when reclaim finds no parked core in the mask (all cores of the mask are running) and by window apps' threads (`proc.rs`), which do not reclaim. A failed post no longer raises it by itself: when it did, every failed post woke every parked core, and the thread that wanted a core still ran on core 0. `sched_yield` on a calling core returns to core 0 only when there is demand.
- **Kept core** (`smp::kept`): a group collects its finished thread and posts it again in the same step, before the window apps are looked at. With every core running such a thread, a window app that only tried to post never got a core: its window stayed blank until one of them ended. A refused window app therefore keeps the next idle core for 5 ms: `smp::free` and `post_fast` pass it over. After a kept core is used, a group's thread must be posted before another can be kept, so the two sides alternate. Meanwhile (`smp::short`) a long-running thread that finds no core waits 1 ms at a time instead of running on core 0. `kept_for_apps` on the `reclaims` line counts them.
- **Slice**: a running thread ends its run by its deadline (4 ms). A parked wait keeps its core for up to 50 ms from the start of the park (`PARK_US`) even past that deadline, instead of handing the wait to core 0 at the deadline and being reposted a moment later. The slice timer is off while parked. A thread woken after its deadline gets a fresh slice of the length it was posted with, so its first instruction is not preempted at once. Core 0 still gets the core back at any time: a kick, a reclaim (parked cores are the ones reclaim picks) and demand all end the park at once, and a signal for a posted thread kicks it. Time spent parked is not counted as busy or as the thread's CPU time.
- **Collect**: a finished slot stays `FINISHED`, and no one else can post to that core, until the owner of the slice calls `smp::poll`. Every holder of a posted thread must poll it on each pass of its loop, including when it has no other work: the picture decoder used to stop polling once its last picture was done, so one core stayed finished from boot onwards and never ran an app again. `/proc/bramble/speed` shows each slot as `state/age ms/ms past deadline` on the `cores` line; a slot long past its deadline is one no one is collecting.

Parked cores wait with `wfe`. Wakers, kicks and demand all `sev`. The generic timer's event stream (`CNTKCTL_EL1.EVNTEN`, about every 25–40 µs; set on entry to a park and cleared on exit) is on while a core is parked, so time limits are seen without a timer interrupt (interrupts are masked in the kernel on cores 1–3).

## Seccomp and compat threads

Compat (glibc, Debian) threads use the same arm64 call numbers and structures for every fast call, so they take the fast paths too. A thread with seccomp filters runs its filters on the calling core: core 0 puts a clone of the thread's filter chain (one atomic increment) in the fast context; the calling core builds `seccomp_data` from the registers and runs every filter, newest first. Only a verdict of *allow* is answered there; anything else (errno, trap, kill, log, trace) goes to core 0, which runs the filters again and acts on the result exactly as before. Strict mode answers nothing on the calling core. When `TSYNC` changes the filters of a posted thread, core 0 kicks it, so its next call uses the new chain. Traced (ptrace) threads never take fast paths: every call must stop for the tracer.

## Waits core 0 keeps

`rt_sigsuspend` blocks on core 0 with an empty keyed wake set: no file or network event makes it due, only a deliverable signal or the 100 ms retry. It used to be retried on every file event and every 10 ms, although only a signal can end it.

`wait4` and `waitid` wait on one key of their own, `edge::wait_key(tgid)`. It is odd, so it is never the address of an object. What can end such a wait stirs it: a child that ends or stops, in this group or another, and a traced one that stops. Before that the wait sat on the 100 ms retry, and `wait` heard of a finished child after 75 ms on average; now it takes under 1 ms.

## Futexes

One global table of 256 buckets, hashed from the key, each a ticket lock over a list of `Arc<Sleeper>`. A key is an address space and an address: `(space, va)` for private futexes (and for non-private ones on private mappings, as Linux), `(0, object key)` for futexes in shared memory. Calls with `FUTEX_PRIVATE_FLAG` (musl and glibc mutexes and condition variables) need no page table walk, so they are answered on the calling core; non-private calls and requeues go to core 0, which uses the same table and keys.

- Wait: lock the bucket, read the word (`ldtr` on the calling core; a present-page read on core 0), compare, queue the sleeper, unlock, then park. The read under the lock makes a wake between the compare and the queueing impossible to miss.
- Wake: lock the bucket, take up to *n* matching sleepers (key and bitset) off the list, set each to woken, unlock, notify. A wake goes only to the threads it wakes.
- Timeout, signal, exit: remove the sleeper from its bucket under the lock (retrying if a requeue moved it); if a waker took it first, the wait returns 0.
- Requeue (core 0): both buckets locked in index order; sleepers keep their cells, so a waiter parked anywhere follows its new key.
- Hand-back: a sleeper records the core it is parked on. A parked core gives its wait to core 0 by storing core 0 and then reading the sleeper's state; a waker stores *woken* and then reads the core, both sequentially consistent. Either the parked core sees *woken* and keeps the thread, or the waker sees core 0 and bumps the notes counter that wakes core 0's schedulers. Core 0 then keeps the thread in `Park::Futex` with the same time limit.
- A sleeper must leave the table whenever its thread stops waiting by any path other than a wake: core 0 does this in `prepare` (timeout, signal), in `terminate` and exec's thread takeover, and when a thread's fast context is dropped.
- Window apps (`proc.rs`) keep their own futex list; shared-memory futexes still meet across the two schedulers through `shm::futex_post`, which now also wakes table waiters on that key. A futex post no longer stirs every file waiter: table waiters are woken directly, window apps' waiters are checked by the main loop's `next_wake`, and services see the post counter (which includes the notes counter).

## Pipes, eventfds, socket pairs and ppoll

`read` and `write` on a pipe end, an eventfd or a connected Unix stream socket, `sendto`/`recvfrom` without an address and `sendmsg`/`recvmsg` without control data on such a socket, and `ppoll` on descriptors that are all of these or plain files, are answered on the calling core when they complete at once: data was there, space was there, or some descriptor is ready. Everything else (would block, end of file, `EPIPE` with its `SIGPIPE`, a fault, a descriptor without a mirror entry, a signal mask passed to `ppoll`, more than 64 descriptors) goes to core 0 unchanged, so `O_NONBLOCK` never matters on the calling core.

- The mirror holds an entry only while it equals what the descriptor is; `Table::place` is the one place descriptors change, and it updates the mirror after the slot. A descriptor whose description is borrowed at that moment gets no entry, which only means core 0 answers it. Sockets change kind in place, so every call that does so refreshes the entry afterwards (below).
- A pipe read on the calling core copies from the buffer to user memory with `sttr` under the pipe lock and drains only if every byte landed. Core 0 cannot hold the lock across `Task::write`, which may page in: it copies the bytes out, writes them, and drains only if the pipe's `taken` count did not move meanwhile; otherwise it starts again. Writes do the same with space: core 0 reads user memory first and appends only if the space is still there.
- `splice`, `tee` and the other peek-then-drain paths mark a pipe `peeked`; the calling core then leaves that pipe to core 0 for good, so no peeked byte is consumed twice. `MSG_PEEK` only copies under the pipe lock and leaves the mark alone.
- A stream socket's fd attachments are tied to stream positions. The positions are the pipe's own `pushed` and `taken` counts, so bytes moved on any core keep them right. Core 0 raises the pipe's `marks` (under its lock, before writing the bytes that carry fds) and lowers it when the receiver takes them; while it is non-zero, every read and write of that pipe stays on core 0, so no attached byte is read past and no other write slips in at the marked position.
- A socket's mirror entry is the pair of pipes. `shutdown(SHUT_WR)` swaps the write end in place: the old pipe then has no writer, which the calling core treats as a stale entry. `SHUT_RD` and `SO_PASSCRED` mark the read pipe core-0-only. `connect` refreshes the caller's mirror entry, since the socket became a pair in place. Netlink sockets, which are pairs too, get no entry.
- `recvmsg` rewrites `msg_controllen` and `msg_flags` with their own values before taking any data, so it never consumes data it cannot report; it then stores 0 in both, as core 0 does when no fds or credentials came. Like core 0, it fills only the first non-empty `iovec`.
- An eventfd is an atomic counter; reads and writes are compare-and-swap loops with the same limits as core 0's.
- Every change stirs the object's key (atomics, then `sev`) and, from cores 1–3, notes core 0 so a waiter it holds is retried at once.
- A `ppoll` that finds nothing ready parks on its core like a futex wait (`Parked::Poll`). It records `files::events()` (with an acquire fence) before each readiness check and checks again whenever the count moves, so a change made after a check is always seen. At its timeout it answers 0. At the slice deadline, on a kick or on demand, it hands back: core 0 rewinds the `svc` as it does for a blocked call, sets the retry deadline to the poll's and the retry count to the last one the core checked, and marks the thread `handed`.
- When a `handed` wait (`ppoll` or `epoll_pwait`) is due again and its thread would be posted anyway, core 0 does not run the call itself: it posts the thread with the `svc` still rewound, and moves the retry deadline into the fast context (`Fast::resume_at`; `NEVER` for no deadline), so the call re-runs on the calling core against its original deadline rather than a fresh timeout. The calling core clears the deadline once it answers or parks the call. If it sends the call to core 0 instead, or the thread comes back before reaching the `svc`, collection moves the deadline back into the thread's retry, so core 0's own `ppoll` gets it; if the deadline was used, collection also drops the rewound mark, so the next call is not counted as a retry. A wait that core 0 blocked itself is marked `handed` too when the calling core could answer it (`edge::rewaitable`: no signal mask, at most 64 descriptors that all have mirror entries, or an epoll set whose armed watches all have fast entries and no close since its last prune). A wait with any other descriptor (UDP, packet, inotify, a terminal) keeps running on core 0 as before. A thread is reposted only if it may park on a core (more than one thread, or a background app); otherwise its wait would come straight back.
- A thread with a retry deadline pending on core 0 gets no mirror for that slice, except for such a repost, so a stale deadline is never left behind by a call answered elsewhere.
- `pselect6` takes the same path as `ppoll`. It needs no signal mask (a null mask pointer in its sixth argument), `nfds` at most 1024 and at most 64 descriptors set across its three sets, all of them with mirror entries. A descriptor counts as readable on `POLLIN`, `POLLHUP` or `POLLERR` and writable on `POLLOUT` or `POLLERR`, as on core 0, and the exception set is never reported. Ready sets are written back whole, `nfds` rounded up to 64 bits. At its timeout a parked `pselect6` clears all three sets before answering 0; if it cannot write them, it hands back to core 0, which answers `EFAULT`. When core 0 blocks a `pselect6` itself, it registers the wait under the stir keys of the descriptors in its sets (`edge::select_stirs`), like `ppoll` and `epoll_pwait`. Before this, a thread waiting in `select` with a terminal, a pty or any socket was run again on every change of `files::events()`. On the first Pi 5 profile that was about 2,500 times a second, and almost every run blocked again.
- When core 0 runs a thread itself (`smp::run_local`), it first tries the calling-core answer for calls that never wait or park: the clocks, `gettimeofday`, `getcpu`, the id calls, pipe, socket-pair, eventfd and file `read`/`write`/`lseek`/`pread`/`pwrite`, `sendto`/`recvfrom`/`sendmsg`/`recvmsg` on such sockets, `newfstatat`/`faccessat`, and futex wakes. On an answer the thread runs on locally until the next call, trap or `poll_at`, without a pick or a dispatch. The fast context is armed the same way as for a post (`Member::arm` with no sleeping and no resume), so seccomp filters, tracing and pending retry deadlines decline exactly as on cores 1 to 3.

## Sockets and inotify on the calling core

A connected TCP socket's mirror entry is a copy of its stack handle (`net::TcpRef`: slot index and generation), a TCP listener's is the listener's id (`net::ListenRef`, numbered from the TCP table's generation), a bound UDP socket's is its number and the connected peer (`net::UdpRef`), and a Unix listener's is a shared count of waiting connections (`Backlog::waiting`, an `AtomicUsize` that core 0 stores after every push and pop under the backlog's `RefCell`). A Unix datagram or seqpacket socket's entry is a `PacketView`: its own queue's `Seen` (message count, bytes, closed, as atomics that core 0 stores after every push, pop and hang-up under the queue's `RefCell`), the peer queue's `Seen` (which also says when that queue is gone), whether it may write, its stir keys and an epoch. An inotify descriptor's entry is its registry key (`notify::HandleRef`).

- `read`, `recvfrom` without an address or flags other than `MSG_DONTWAIT`, and `recvmsg` (first `iovec`) on a TCP socket with bytes queued are answered on the calling core: under `NET` it copies at most 64 KiB from the receive queue to user memory with `sttr`, and drains only what landed (`tcp::Table::recv_with`). The window update core 0's `recv` would send is pushed onto the stack's output queue but not sent; the calling core notes core 0, whose network wake time is "now" while that queue is non-empty, and core 0's next poll sends it. An empty queue, end of file, an error, `MSG_PEEK` and every send go to core 0 unchanged.
- `ppoll` and `epoll_pwait` read TCP readiness under `NET` (`tcp::Table::poll`, the same three answers as `Socket::poll`), listener readiness as "a connection is waiting", UDP readiness under `NET` (a datagram queued, or a refusal from the connected peer, which it clears as core 0's poll does when it names another peer), packet socket readiness from the atomics, and inotify readiness under the registry lock, and report them as core 0 does. A parked wait on any of them is woken by `files::events()`, which counts stirs, network events and notify events. Reads, sends and accepts on these sockets stay on core 0.
- An entry that outlives what it names finds nothing and sends the call to core 0: TCP handles are generation-checked, a listener's id and a UDP port's id are never reused, an inotify key is never reused, and a dropped packet queue marks its `Seen` gone. A packet socket that changes in place (`connect` on a datagram socket, `shutdown`) bumps its epoch, and a view with another epoch is stale.
- `connect` and `shutdown` refresh every entry of the table, so a duplicate of a socket that changed in place (a UDP peer, a datagram target, a shut end) never keeps the old answer. `listen`, `bind` and a UDP send that binds the socket refresh the caller's entry; a duplicate without an entry only costs a trip to core 0. An unbound UDP socket has no entry, since its first send binds it in place.
- These kinds keep their wake classes (`Any`, `Keyless`, `Notify`): having a mirror entry no longer means a socket is keyed (`Socket::keyed`, true only for Unix stream pairs). An epoll edge stamp from an entry uses the same keys as core 0's `files::stamp` for the descriptor: none for TCP, UDP, listeners and inotify, the queue pointers for packet sockets.

## epoll on the calling core

`epoll_pwait` without a signal mask is answered on the calling core when every armed watch in the set has a fast entry: a pipe end, an eventfd counter, a connected Unix stream or TCP socket, a bound UDP socket, a Unix datagram or seqpacket socket, an inotify descriptor, or a TCP or Unix listener (devices and the other always-ready kinds count too). It reports what is ready at once, or parks like `ppoll`, checks again whenever `files::events()` moves, and hands back to core 0 the same way. `epoll_pwait2`, a signal mask, a set holding a timerfd, signalfd, unbound UDP, raw or unconnected Unix stream socket or pty, a descriptor closed since core 0 last pruned the set, a fault on the events buffer and a failed allocation all go to core 0 unchanged.

- The set is split in two. Core 0's `Epoll` keeps each watch's id, fd number and a `Weak` to its description (`Rc`, core 0 only). The shared `Set` (`Arc` with a ticket lock) keeps the same ids with the wanted events, user data, armed flag, edge state and the watched object's fast entry; the epoll descriptor's mirror entry is this `Set`. `epoll_ctl` changes both, the shared half under the set lock. Core 0 refreshes each watch's fast entry during its own scan, for a socket that became a pair after it was added or whose write end `shutdown` replaced; a pair whose pipes lost their reader or writer is treated as stale and sends the call to core 0, as `ppoll` does.
- Dropping a description bumps a drop count (`files::drops()`, in `Desc::drop`, for every kind epoll can watch). Core 0 records the count whenever it prunes dead watches; a calling core that sees another count leaves the call to core 0, which prunes, so a closed descriptor is never reported from a stale fast entry.
- A calling core scans and stores the events with `sttr` while holding the set lock, and commits edge state, one-shot disarming and the move of reported watches to the back only if every store landed. Core 0 reads readiness outside the set lock (it may page in or touch a descriptor with no fast entry), then takes the lock to commit: a level-triggered hit is reported regardless, an edge-triggered or one-shot hit is dropped if a calling core changed that watch's edge state or disarmed it in between, so an edge is never reported twice.

## Socket options

`setsockopt` keeps an option and gives it back, acts on it, or refuses it with ENOPROTOOPT, the same answer `getsockopt` gives. It never says yes to an option it drops, so a program that has another way takes it. `SO_SNDBUF` and `SO_RCVBUF` are the exception: they are wishes everywhere, accepted, and `getsockopt` tells the real size.

- Acted on: the receive and send time limits, `SO_LINGER`, `SO_KEEPALIVE` with its three TCP times, `SO_BROADCAST` (a broadcast without it is EACCES), `IP_PKTINFO` and `IPV6_RECVPKTINFO`.
- Kept, with nothing to act on here: `SO_PRIORITY`, `SO_OOBINLINE`, `IP_TOS`, `IPV6_TCLASS`.
- A close with `SO_LINGER` and a time of 0 resets the connection. With a longer time, the `close` waits until the data is out or the time is over; the thread sleeps and holds no core.

## Waking only the right waiters

A call that blocks on core 0 gives the scheduler a stir set: the keys of the objects it waits on (a pipe, an eventfd counter, the two pipes of a socket pair, an epoll set's own key) and the stir count it started from. It is retried only when one of its keys was stirred since then.

- Each object puts its set in one of three classes, and the set takes the widest:
  - keyed: every change that can make it ready stirs its own key. Pipes, connected Unix stream sockets and eventfd counters. Plain files, devices, proc and shared-memory descriptors are always ready and add no key.
  - keyless: its keyed stirs are complete except for changes that call `files::wake()`. Seqpacket and datagram Unix sockets (a peer's close), netlink pairs, unconnected and listening Unix sockets (connect and accept), timerfds (`timerfd_settime`; expiry is the set's deadline), ptys (every read, write, termios change, flush, open and close of either end stirs the pty's key, `PTY_KEY | n << 32 | generation`). The set is also retried on any keyless stir.
  - notify: inotify descriptors. The set is retried on a keyless stir and whenever the notify counter moves (an event was queued for some watcher), not on network activity.
  - any: depends on the network stack, or changes without a stir. TCP, UDP and raw sockets, signalfds. The set is also retried on a keyless stir and on any network or notify activity, as every waiter was before.
- A blocked `read` or `write` on a pty gives its stir set too, so a shell waiting at its prompt is retried only when its terminal changes.
- `epoll_ctl` add and modify stir the set's own key, not every waiter. Delete stirs nothing, since it cannot make a set ready.
- `epoll_pwait` on core 0 starts its stir set before its scan, so a change during the scan is caught.
- A `ppoll` or `epoll_pwait` handed back by a calling core gets its stir set rebuilt by core 0 from the call's registers, starting from the count the core last checked, so it too waits for its own keys. A set of the any class is not rebuilt; that waiter keeps the 10 ms retry. The core's count is `files::events()`, the ring count plus the network and notify counters, so core 0 (`Stirs::after`) subtracts the current network and notify counts to get a ring position no later than the core's, and starts the network and notify baselines the same way. Read after the hand-back, those counts can only be larger, so the set may be retried once too often but never misses a stir. Used as a ring position directly, the combined count lies ahead of the ring and reads as a wrapped ring, so every handed wait was retried on the next stir and blocked again.
- The last 1024 stirs are kept in a ring; if the ring wrapped past a waiter's count, the waiter is retried. Every waiter with a stir set is still retried every 100 ms as a safety net.

## Page faults on the calling core

A fault in a thread posted with a fast context first goes to `Task::quick_fault` on the core it happened on, under the address-space gate:

- an access-flag fault on a mapped page sets the flag (`young`);
- a fault on an entry another core has already filled and that now allows the access drops that page from the local TLB and resumes;
- the first touch of an anonymous private page (no object behind the VMA, the access allowed, the app under its limit, free memory at or above the low mark) takes a zeroed frame from the heap, maps it and resumes.

`madvise` is answered there too. `MADV_DONTNEED` and `MADV_FREE` over at most 16 MiB that is all anonymous private memory, with no swapped, copy-on-write or shared entries, drop the pages under the gate: the entries are cleared, the TLB is invalidated with a broadcast `tlbi vale1is`, the frames go back to the heap. Any other advice is a no-op on core 0 as well and returns 0 at once.

## mmap, munmap and mprotect on the calling core

These run `Mm`'s own code (`Mm::mmap`, `Mm::munmap`, `Mm::mprotect`) on the calling core under the address-space gate, for the cases that touch no `Rc`:

- `mmap`: `MAP_PRIVATE | MAP_ANONYMOUS` only, with known protection bits. With `MAP_FIXED` or `MAP_FIXED_NOREPLACE` the range must be free; replacing a mapping goes to core 0. Nothing is mapped yet, so no TLB work.
- `munmap`: at most 16 MiB, every VMA in the range anonymous with no file name (so no stack, no object, no file to write back), and no swapped, copy-on-write or shared page entries. The entries are cleared and the TLB invalidated with a broadcast `tlbi vale1is` before the frames are freed.
- `mprotect`: at most 16 MiB, the whole range covered by anonymous VMAs with no file name. Entries are rewritten as on core 0 (copy-on-write and read-only shared entries stay read-only), then a broadcast `tlbi vale1is`; `PROT_EXEC` cleans the data cache to the point of coherency and invalidates the instruction cache on all cores (`ic ialluis`).

Anything else, and any failure, goes to core 0, which runs the call from the start; a failed attempt leaves at most a VMA split in two, which is the same mapping. Rules:

- The gate is exclusive: core 0 holds it (`GATE_MAIN`) for every `Mm` access, pageout and swap-off included (`try_borrow_mut` goes through it), and only one calling core holds it (`GATE_CORE`) at a time. A core that cannot get it in `GATE_SPINS` tries sends the call to core 0, which spins until the core is done; a core never waits for core 0.
- Under the gate the calling core may split, join, insert and drop VMAs whose `object` and `file` are `None`; cloning or dropping one touches no reference count. A join only happens between two VMAs that are the same kind, so a VMA with an `Rc` is never cloned or dropped on a calling core.
- Every change that narrows access is followed by a broadcast invalidation before the call returns, so a thread of the same process on any core faults on the next access; a frame is freed only after its entry is cleared and the invalidation has completed (`dsb ish`). A thread that faults on a range another core is unmapping takes the gate after it and finds no VMA.
- `smpstress` checks it: one thread reads a fresh page (so its core has it in the TLB), another `mprotect`s it read-only or unmaps it, and the first must then fault on a write or a read.

Anything else goes to core 0 unchanged: swap entries, copy-on-write and shared-write upgrades, file and shared-memory pages, memory below the low mark (core 0 reclaims), and traced threads (they get no fast context). The same page faulting twice in a row also goes to core 0, so a fault that does not clear cannot spin a core.

`Space::map` links a new page table only after a `dsb`, so a walker on another core never sees a table before its zeroes. Each core's copy of the user window's top entries is refreshed on every resume, so a table added by another core is picked up when the faulting access is retried. A new entry or a set access flag needs no TLB invalidation, since entries that would fault are never cached; every change that narrows access (unmap, `mprotect`, copy-on-write, pageout clearing the access flag) is made by core 0 under the gate with a broadcast `tlbi ...is`.

## Path lookups on the calling core

`newfstatat`, `faccessat` and `faccessat2` are answered on cores 1–3 from lane B's name cache (`vfs::names::lookup`), when every part of the path is already in it.

Before posting a thread, core 0 hands it a path context (`files::Paths`, an `Arc`): the table's permissions, home folder, effective uid and gid, and a `live` flag. A table that is chrooted gets none. Core 0 builds one per table and reuses it while those four fields are unchanged. `set_uids`, `set_gids` and `chroot` clear `live` and drop it, so a thread already running on another core sends its next path call to core 0 and is re-armed with the new context. A call that started before the change finishes with the old identity, as a call in flight does on Linux.

The calling core walks the path from `/` one part at a time, each part one locked lookup that copies the `Attrs` out. It answers only an absolute path whose parts are all in the cache, and sends the call to core 0 when:

- the path is relative, has `.` or `..` parts, names something under `/proc`, `/sys` or `/dev`, or a `.bramble` name;
- a part is not in the cache, or the cache is out of date (lookup returns `None`);
- a symlink has to be followed (a final symlink under `AT_SYMLINK_NOFOLLOW` is answered);
- a non-directory has more than one link (core 0 refreshes its name when it looks one up, and its inode number comes from ramfs);
- any part crosses a volume root or a bind (`Attrs::crosses`). Without crossings and symlinks the path core 0 would rebuild with `fs.path` is the lexical path, so the sandbox check (`looks`/`allowed`, now free functions shared with `Table`) gives core 0's answer on the lexical path;
- `AT_EMPTY_PATH` with an empty path, a stat buffer outside the user window, or a fault reading the path or writing the result.

A cached miss answers `ENOENT` (core 0 gives the same without a sandbox check for `stat`, after it for `access`). A hit fills the stat buffer with `stat_bytes`, using the id as the inode number: for directories and single-link files that is what `vfs::inode` returns.

Races: each part is looked up under the name cache lock, but the walk as a whole is not atomic, so a rename or unlink on core 0 between two parts gives either the old or the new answer for that part, as a path walk racing a rename can on Linux. Core 0 forgets the entries a change touches (the `Named` and `Removed` guards) before the changing call returns. A lookup on another core between the change and the forget sees the old entry, which orders it before the change; once the call has returned, any later lookup on any core sees the new state. `smpstress` checks this: three threads `stat` and `access` a file while another replaces and removes it, and a call made with no change running must see the latest state. Nothing a path call does on cores 1–3 writes VFS state, so a wrong or stale cache entry can give a wrong answer but cannot corrupt anything.

## What stays on core 0

- Drivers and their interrupts, the window server and its relay, the VFS, swap and the pager.
- Process creation, `clone`, `execve`, `exit`, `wait4`, signals and their delivery, `rt_sigprocmask`, ptrace, timers.
- File-backed and shared-memory page faults, swap-ins, copy-on-write, and every other `Mm` change (`mmap` of files or shared memory and over existing mappings, `munmap` and `mprotect` of file, stack or shared memory or of more than 16 MiB, `mremap`, `brk`, and `madvise` over file, shared, swapped or copy-on-write memory).
- Window apps' threads (`proc.rs`) take no fast paths yet.
- Datagram and seqpacket sockets, UDP, TCP sends and every TCP call that would wait, `epoll_ctl`, `epoll_pwait` on sets with a descriptor that has no fast entry, `readv`/`writev`, fd passing, `MSG_PEEK`/`MSG_WAITALL`, and every pipe, socket or eventfd call that has to wait (except `ppoll` and `epoll_pwait`, which park).

## Picking a thread on core 0

Each process group keeps a ready queue (`group/queue.rs`). A pick takes the first thread in the run queue that a core can take now, checks it again (alive, not on a core, not stopped, `ready`) and returns it. It never walks the group: before stage 11 a pick went round all members from `next`, and in a Firefox run the successful picks walked about 40 of the group's 90 threads each.

- **Waiting threads are registered** under what can make them ready, with the thread's stamp (`Member::stamp`):
  - every time limit goes into a heap;
  - a `Retry` wait with a stir set: under each of its keys, plus the keyless, notify and network lists for its class (see "Waking only the right waiters"); without a stir set, on the loose list (any change of `files::events()`);
  - a `Futex` wait: under its sleeper;
  - a `Page` wait: on the completions list;
  - a `Run` thread waiting up to 1 ms for a core it asked back: on the finished list.
- Registering again bumps the stamp, which voids the thread's older entries. A list is emptied when it fires, since every thread it names is then checked again and registers again if it still waits. Stale entries are skipped, and dropped when a list grows past four times the group.
- **Each pick first gathers the threads that may have changed:**
  - the thread it returned last, whatever its dispatch did to it;
  - threads marked by `touch` (the table below);
  - due timers;
  - the stir ring since the group last read it: a stirred key wakes the waiters registered under it, a keyless stir wakes the keyless list, and an entry still being written wakes every stir waiter;
  - a change of the files, network, notify, finished or completions counter: that counter's list; a thread coming off a core also wakes the finished list, since its core is free;
  - the futex ring: `futex::take` records each woken sleeper whose core is 0, and the group wakes the thread registered under that sleeper;
  - shell members, running or not, on every pick.
- **Those threads get the same `ready` test as before.** Ready ones go to the back of the run queue, so picking stays round robin; the rest are registered again.
- **A ready thread no free core can take keeps its place.** Its mask leaves out core 0 and every core in it is busy. The pick passes over it and takes the next one, and while such a thread waits the group rests at most 1 ms. Moving it to the back instead starves it: two threads pinned to one core, both spinning on `sched_yield` until the other starts, would hand the core to the same thread every time.
- **The whole queue is rebuilt**, in round-robin order from `next`:
  - on first use;
  - when the member list changes shape, since the queue holds indices;
  - when the stir ring wrapped since the group last read it;
  - after `terminate`, `exit_thread` and `recall`.
  A wrapped futex ring wakes every registered sleeper.
- **If memory for the queue runs out**, the group falls back to the old scan of all members until a rebuild succeeds.
- **Resting:** when nothing is ready, the group rests until the earliest registered limit, `poll_at` or the group's timers; groups with shell members use the old computation. Launchd's service loop asks a background group for its wake time the same way: if nothing has changed since the group's last pick, the answer is the earliest registered limit; otherwise it is worked out over all members as before.

Every change core 0 makes that can make another thread ready, and how it reaches the queue:

| Where | What changes | How the queue learns |
|---|---|---|
| `raise`, `raise_info` (from `signal_info`, `tkill`, `kill`, `queue`, `take_posts`, `fire_timers`, `tty_signals`, Ctrl-C, `run_shell`, SIGPIPE, ptrace) | a pending signal; `Traced` to `Run` on SIGKILL | `touch` |
| `sent` (SIGCONT) | `stopped` cleared | `touch` on each continued thread |
| `affinity` (`sched_setaffinity` of another thread) | which cores can take it | `touch` |
| `release_vfork` (exit, exec, `become_shell` of the child) | parent `Vfork` to `Run` | `touch` |
| ptrace `detach`, `resume` | `Traced` to its saved park, a passed signal, the restored mask | `touch` |
| `PTRACE_SETSIGMASK` | the tracee's mask | `touch` |
| `terminate` (exit_group, fatal signals, a tracee leaving) | threads removed, status, the parent's SIGCHLD, orphans' death signals, the vfork parent | rebuild |
| `exit_thread` | thread removed or gone, `clear_child_tid` wake | rebuild |
| `recall` (exec, exit) | threads taken off cores without `collect` | rebuild |
| `remove`, `reap`, `clone_member`, `become_leader` | the member list | rebuild |
| `collect` | a thread back from a core: a handed `Futex`, `Sleep` or `Retry` park, or a trap to answer | marked |
| the picked thread's own dispatch: its calls, `prepare`, signal frames, `sigsuspend`, masked waits, futex waits, blocking, its own exec, `become_shell`, `replace_shell` | its own park, mask, stirs and task | checked on the next pick (`last`) |
| `run_shell` | the shell member | marked after it pauses; shells are checked on every pick |
| futex wakes of core-0 sleepers, from any core | the sleeper | futex ring |
| stirs (pipes, sockets, eventfds, ptys, epoll sets) | `Retry` readiness | stir ring and lists |
| block completions; slice ends, notes and reclaims | `Page`; free cores | the counters' lists |
| time | every limit | heap |

Clearing pending signals, stopping (`stop`, `trace_stop`, `halt`), a vfork parent starting to wait and `Gone` only make a thread less ready. A thread already in the run queue is checked again when popped. Writes to fields `ready` does not read (`report`, `ppid`, `debug`, usage, timers' own fields, `away`) need no mark.

`CHECK` in `group/queue.rs` is a test switch. With it on, an empty pick gathers once more and then scans every member. Any ready thread the queue missed is counted on the `picks` line of `/proc/bramble/speed` (`pick_missed`, by park) and the first 20 are printed. It is off in normal builds.

## Tracing a process of another group

A debugger started from one shell can attach to a process of another. The tracee's group is the only one that may touch its threads, so the tracer's group asks:

- `Group::ptrace` puts the request, with the bytes it brings along, on a list and parks the caller as a blocking read would. No lock is held and the core is free.
- The tracee's group takes the requests in its `step`. With none waiting that is one atomic load. It checks the process again by number and start time, checks the permission again, runs the request through the same code as one from its own group, and writes the answer.
- The caller finds its answer by the number its request was given. An answered request is never run twice.
- The record of who traces whom is made by the tracee's group, after the check. A refused request leaves nothing behind.
- Locks: `HANDS`, then `PENDING`.

A tracer can make its tracee do anything, so it must be allowed everything the tracee is (`covers` in `group/trace.rs`): every permission of the tracee's bundle, and the same user and group in all three ids unless it is root. A sealed program can only trace sealed ones.

## Where core 0's time goes

`/proc/bramble/speed` has a `core0_loop_ms` line. Every millisecond core 0 spends is charged to exactly one part (`smp::section` guards; nested parts take their time out of the outer one; interrupt time is taken out of whatever it interrupted). The parts:

- **Main loop:** `usb`, `sound`, `input`, `bluetooth`, `net`, `fan`, `health`, `vfs`, `session`, `services`, `winserver`, `share`, `console`, `idle`, `irq`, `other`.
- **Inside a process group's step:** `calls` (answering system calls), `faults`, `slices` (posting and collecting), `local` (app code run on core 0 itself), `collect`, `pick`, `dispatch` (signals and the decision where to run), `upkeep` (timers, posted signals, usage reports), `rest` (waiting for another core).
- **Launchd services:** `service_tail` (bookkeeping after stepping each service).

The same line also counts `loops` (main-loop passes), `service_steps` and `group_steps`. A group's own call to `vfs::poll` (which writes back dirty file pages) is charged to `vfs`, not `upkeep`. The `epoll` line counts ready scans, the descriptors they looked at, the time they took, and the waits that blocked with and without a timeout.

Upkeep is kept cheap:
- a group skips its timer scan until the earliest armed timer is due; setting or creating any timer resets that;
- CPU usage is reported once per process, not once per thread;
- the collect scan is skipped when no core has finished;
- launchd's status list is rebuilt only when a service starts, ends or changes.

## File calls on the calling core (plan)

Goal: a regular-file call that the page cache or the name cache can answer completely never visits core 0. Misses, anything that needs the card, and every error go to core 0 as today. The calling core only answers a call when its result would be exactly the result core 0 would give.

Where the time goes now (Pi 5, Firefox on Wikipedia, 170 s, 0.75): `pwrite64` 14,866 calls / 26.9 s, `pread64` 63,388 / 7.4 s, `openat` 11,786 / 3.9 s, `newfstatat` 6,551 / 3.5 s, `close` 12,050 / 3.4 s, `faccessat` 1,023 / 1.0 s. `fstat` (9,536 / 23 ms) and `lseek` (800 / 5 ms) cost almost nothing on core 0. `close` is dear because it syncs the volume every time (`Vfs::flush`).

### Who builds what

- **Lane C (this note):** the locking framework and the dispatch. The shared open-file record, its mirror entry, file-descriptor numbering under the mirror lock, the fast-path handlers in `fast.rs`, the notify queue, the per-process path context, the lock order, and the tests in `smpstress`.
- **Lane B (page cache):** the cache structures and their core-safe entry points. A page-cache object that can be read and written under its own lock, write-back for `pwrite`, and the name and attribute cache. Each entry point either answers the call or says it can't; none of them waits.

### The shared open-file record

`File` keeps the VFS id and the flags fixed at `open` (writable, append, sync). Its position lives in a shared `Arc<Pos>`, so `dup`, `fork` and fd passing share it as they share the `Desc`. The position word's top bit is a claim:

- Core 0 claims it (`Pos::claim`) around every read, write, seek or `getdents64` that uses or moves the position. It spins only while a calling core finishes one call, and never claims twice at once.
- Cores 1–3 only try (`Pos::try_claim`). If the position is claimed, the call goes to core 0.
- The new position is stored, and the claim released, in one store. A call that fails leaves the position as it was.

Once lane B's `task::Pages` lands, `Pos` will also hold a `Weak<Pages>` link, set by core 0 the first time it reads or writes the file through the cache. The file table mirror has a `Quick::File(File)` entry for every open file. Polls answer "ready" from it, as before.

Implemented so far:
- `lseek` with `SEEK_SET`/`SEEK_CUR` on the calling core;
- `read`, `write`, `pread64` and `pwrite64` of up to 64 KiB through `files::quick_file_io`. Core 0 links the open file to its `Pages` (`File::relink`, a `Weak` from `task::file_pages`) every time it handles one of these calls, so a retired or replaced `Pages` is picked up again on the next call that falls back. On cores 1–3:
  - a read copies to user memory page by page under the `Pages` lock; a failed copy leaves the position unchanged and goes to core 0;
  - a write first copies the user's bytes into a kernel buffer, then hands them to `Pages::quick_write`. Writes that extend the file, the first write that dirties a clean file, `O_APPEND`, `O_DSYNC`/`O_SYNC`, and writes while the card is short of room go to core 0;
  - `/proc/bramble/speed` counts them as `file_reads_on_cores` and `file_writes_on_cores`;
  - `make test-smpstress BOARD=pi3` checks them on a RAM file (core 0 only). With `SMPSTRESS_CARD=1` it boots with a 1 GiB scratch card, so the file lands in the card store (with enough room for quick writes). It fails unless cores 1–3 answered some of the reads;
- the notify queue: `IN_ACCESS`/`IN_MODIFY` from cores 1–3, drained on core 0 by every loop pass and before every shell call, so one thread's events keep their order.

### Entry points lane B provides for cores 1–3

`Object` stays `Rc` and core-0 only. Its page state moves into `task::Pages`, an `Arc` with one spin lock around slots, size, dirty time, sums, pending pages, the resident count and the retired flag. Dropping the last `Arc<Pages>` must be safe on any core, because a calling core can be left holding it.

All of the entry points take only their own lock and the heap lock. They never call `vfs::with`, a filesystem, the block layer, the card driver or `println!`. They copy at most 64 KiB under the lock, and return `None` instead of waiting.

- `Pages::quick_read(offset, len, copy) -> Option<usize>`. `copy` is `FnMut(&[u8]) -> bool`, called once per page piece, in order, under the lock. It answers only when the pages are live and not retired, and every page in the range is resident and not swapped. It does not touch the LRU. If `copy` fails, the result is `None`, and the caller has changed nothing it keeps.
- `Pages::quick_write(offset, data) -> Option<usize>`. The calling core first copies at most 64 KiB from user memory into a kernel buffer, outside every lock, so a user fault cannot leave stray bytes in shared pages. It answers when the file takes buffered writes (card store; not ramfs, remote, swap or retired), the range lies inside the size, all pages are resident and there are no seals. It marks the pages dirty and sets mtime and ctime in the name entry.
- `names::attrs(id) -> Option<Attrs>`, for `fstat` as well as path walks, and `names::lookup(dir, name) -> Option<Entry>`, where `Entry` is `Found(Attrs)` or `Missing`. `Attrs` holds id, kind, mode, uid, gid, nlink, size, mtime, ctime and a mount-crossing flag. Every namespace or attribute change updates or drops entries under the name lock before the change is visible.

Invariants lane B keeps:

- While pages exist for a cacheable id, their size is the file's size. Every change to the file's bytes or size, on any path, goes through the object under its lock, or retires the object first.
- `forget_files` and volume removal mark the pages retired under the lock.
- Trimming and eviction use `try_lock` and skip busy pages, so core 0 never spins on a copy, and frames are never freed under a reader.
- `close` no longer commits the card store. `fsync`, `fdatasync`, `sync` and eject commit; dirty pages go out after 5 s, and BFS commits every 2 s. Removable FAT and network volumes keep sync on close.

### What the calling core does

1. `pread64`, `pwrite64`, `read`, `write`, `lseek` and `fstat` on a `Quick::File` descriptor:
   - clone the mirror entry under the mirror lock, then drop that lock;
   - check the flags and the 64 KiB limit;
   - `read`/`write` try to claim the position, call `Pages`, and advance the position only on success.
   - `O_APPEND`, `O_SYNC`/`O_DSYNC`, writes that extend the file, and every error go to core 0.
   - The IN_ACCESS/IN_MODIFY event is pushed on the notify queue, which core 0 drains after `smp::note()`. A full queue means: go to core 0.
2. `newfstatat`, `faccessat` and `statx`: walk the name cache with a snapshot of the process's path context. The snapshot holds root, cwd id, user and group ids, groups and the app permission set, and core 0 republishes it as an `Arc` on every change. Symbolic links, mount points the cache does not mark, `/proc`, `/dev`, layered or remote volumes, and any miss go to core 0.
3. `openat` and `close`:
   - The mirror becomes the authority for fd numbers. Core 0 allocates under the mirror lock too, and adopts records opened elsewhere before it touches the table.
   - `openat` without `O_CREAT`/`O_TRUNC`, on a name-cache hit for a regular file, makes the `Open`, takes the VFS hold (`HELD` is already a spin lock) and inserts the entry.
   - `close` of a `Quick::File` removes the entry and queues the record for core 0 to drop. Core 0 then releases the hold, records IN_CLOSE and syncs if it must.
   - A `close` by a process that holds any `fcntl` lock goes to core 0.

Whether `close` needs to sync the volume at all is lane B's call. Most of its cost on the Pi is that sync, not the trip to core 0.

### Lock order with file calls

1. futex bucket locks;
2. a file table mirror lock;
3. a pipe lock, or an open-file position claim (never both);
4. a `Pages` lock;
5. the name cache lock;
6. `HELD`, then the notify queue;
7. `seccomp` log lock;
8. the heap lock.

Core 0 takes the same locks in the same order. It holds no object lock while it waits for the card: it reads into a buffer, then locks to install pages, as `fill` does today.

### What still goes to core 0

Card I/O and every cache miss; write-back, `fsync`/`fdatasync`/`sync`; `ftruncate`, `fallocate`, extending writes; creating, renaming, linking and removing; `getdents64`; files on ramfs, layered, remote or swap volumes; `/proc` and devices; `O_APPEND` and synchronous writes; file locks; and errors.

## Stages

1. This note, the ticket lock.
2. Fast calls: `getpid`, `gettid`, `getuid`, `geteuid`, `getgid`, `getegid`, `getcpu`, `clock_gettime`, `clock_getres`, `gettimeofday`, `sched_yield`, private `futex` wait and wake (with bitsets), `nanosleep` and `clock_nanosleep`; all of them for compat and seccomp threads too.
3. Pipes, eventfds, sockets and `ppoll`/`epoll` readiness on the calling core: their objects become `Arc` with a lock each, the file table gets a lock-protected shadow of the descriptors that have fast objects, and a blocked reader or poller waits on a sleeper woken by the writer, replacing the 10 ms retry for those objects.
4. Anonymous page faults and `mmap`/`munmap`/`mprotect` on the calling core under a per-address-space lock (`Mm` becomes `Arc` with a ticket lock; core 0 takes the same lock). TLB maintenance is already broadcast (`tlbi ...is`). File-backed faults stay on core 0 until lane B's cache can be read under a lock.
5. File calls on the calling core, as planned above: pread/pwrite/read/write/lseek/fstat first, then path lookups, then openat/close.

## The x86 (Wyse) shell session, stage 2

The real shell builds for the Wyse (feature `wyse`); the stage-1 placeholder
(`arch/x86_64/shell_early.rs`) is retired. After `entry_main` prints the
ready line and runs `devices::after_ready`, it enters
`crate::shell::wyse::ready(ok, map.total_usable, t_entry)` and never
returns: the shared post-`ready` init runs in the Pi's order with the
Pi-only steps out, then the console session runs on the 16550 UART plus
the USB/keyboard input queue, sleeping on `wfi` with the shared wake
deadline. Pi-only commands answer "not available on this machine yet"
through `src/shell/unavail.rs`. Build and boot:
`make BOARD=wyse usbstick && python3 scripts/wyse-boot-test.py build/wyse/stick.img --timeout 120`.
