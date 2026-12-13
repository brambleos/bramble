# seccomp-bpf

Bramble filters system calls the way Linux does, so programs that sandbox themselves with seccomp-bpf run
with their sandbox on. Firefox's content sandbox is the main user: Firefox ESR no longer needs
`MOZ_DISABLE_CONTENT_SANDBOX=1` (see [Firefox](#firefox)). It was written from the man pages seccomp(2), prctl(2)
and sigaction(2) and the kernel's userspace seccomp documentation.

## What there is

| Call | State |
|---|---|
| `seccomp(SECCOMP_SET_MODE_FILTER)` (277) | classic BPF over `struct seccomp_data` (`nr`, `arch` = `AUDIT_ARCH_AARCH64`, `instruction_pointer`, `args[6]`); flags `TSYNC`, `TSYNC_ESRCH`, `LOG` and `SPEC_ALLOW` (accepted; nothing to switch off) |
| `seccomp(SECCOMP_SET_MODE_STRICT)` | read, write, exit and rt_sigreturn only; anything else, `exit_group` included, ends the thread with SIGKILL |
| `seccomp(SECCOMP_GET_ACTION_AVAIL)` | 0 for kill_process, kill_thread, trap, errno, trace, log and allow; EOPNOTSUPP for user_notif |
| `seccomp(SECCOMP_GET_NOTIF_SIZES)` | 80, 24 and 64, as Linux |
| `SECCOMP_FILTER_FLAG_NEW_LISTENER` | EINVAL: there is no user notification |
| `prctl` `PR_SET_SECCOMP`, `PR_GET_SECCOMP` | as Linux; `PR_SET_SECCOMP` with a null filter answers EFAULT, which is how Firefox and Chromium probe for seccomp |
| `prctl` `PR_SET_NO_NEW_PRIVS`, `PR_GET_NO_NEW_PRIVS` | per thread, kept across fork, clone and execve |
| `/proc/PID/status` | `NoNewPrivs:`, `Seccomp:` and `Seccomp_filters:` lines |

**Filters.** The validator takes at most 4096 instructions, ending in `RET`; 32-bit loads only, aligned and inside
`seccomp_data`; jumps that land inside the program (classic BPF only jumps forward); no constant division or
modulo by zero, no constant shift of 32 or more; scratch words 0 to 15, each written on every path before it is
read. Every other instruction of classic BPF is there: `LD`/`LDX` immediate, memory and length, `ST`, `STX`,
all ALU operations with K and X, `JA`, `JEQ`, `JGT`, `JGE` and `JSET` with K and X, `TAX`, `TXA`, and `RET` of K
or A. A division by an X of zero at run time returns 0 (kill_thread), as Linux. Filters stack up to 32768
instructions in all, counting 4 more for each filter, as Linux; past that the call answers ENOMEM.

Without no_new_privs a filter needs root with `CAP_SYS_ADMIN` in its capability set (Bramble's equivalent); a
user gets EACCES. Filters are per thread, are inherited by fork and clone and kept across execve, and cannot be
taken away. Every filter runs on every call, newest first, and the most restrictive action wins:
kill_process, kill_thread, trap, errno, user_notif, trace, log, allow. On a tie the newest filter's data is used.

**Actions.**

| Action | What happens |
|---|---|
| `KILL_PROCESS`, or a value Bramble does not know | every thread ends; the parent sees the process killed by SIGSYS; logged |
| `KILL_THREAD` | the thread ends as if killed by SIGSYS (its `CLONE_CHILD_CLEARTID` word is cleared and woken); in the last thread the process is killed by SIGSYS; logged |
| `TRAP` | the call is skipped and SIGSYS is delivered with `si_code` `SYS_SECCOMP`, `si_errno` the action's data, `si_call_addr` the pc after `svc`, `si_syscall` and `si_arch`; x0 still holds the first argument. The handler may change x0 and the pc in its `ucontext`, and `rt_sigreturn` puts them back. With SIGSYS blocked or at its default action the process is killed by SIGSYS |
| `ERRNO` | the call is skipped and returns minus the data, at most 4095 |
| `TRACE` | there is no seccomp tracer, so the call is skipped and returns ENOSYS, as documented when no tracer is attached |
| `USER_NOTIF` | without a listener, ENOSYS |
| `LOG` | the call runs and is logged |
| `ALLOW` | the call runs |

Logged actions go to the kernel log (`dmesg`, the Console app) as `NAME[TID]: seccomp ACTION: system call N at pc
0x...`, at most 20 lines a second. With `SECCOMP_FILTER_FLAG_LOG` the filter's trap, errno and trace results are
logged too.

**TSYNC.** The filter goes on every thread of the process, and no_new_privs with it. If a thread has its own
filters that are not an ancestor of the caller's, or is in strict mode, nothing is attached and the call returns
that thread's id (or ESRCH with `TSYNC_ESRCH`). In a program run from a shell, a thread blocked in a call when
TSYNC arrives finishes that call under its old filters, as on Linux; in a windowed app the call is checked again
under the new ones when it is retried.

**Bramble's own rules.** A filtered process may not start the built-in shell or a windowed app with `execve`
(EACCES) nor run a shell command with `bramble_run` (EPERM): those run inside the kernel without system calls, so
no filter could see them. A process with no_new_privs does not gain an app's permissions or the window server's
rights through `execve`.

## Cost

A process without filters pays one byte compare per call. With filters, the kernel builds the call's
`seccomp_data` and runs each filter. When a filter is installed, it is run once for every call number with only
`nr` and `arch` known; numbers it allows without reading the arguments or the pc are kept in a bitmap, as Linux's
action cache does, and later calls with those numbers skip the filter.

`make test-seccomp` runs `cseccomp.app bench 100000`: 3 rounds of 100,000 `getppid` calls with no filter and
under each filter below, taking the time spent inside the kernel on each call from `/proc/bramble/speed` (the
kernel's own per-call counter, from entry to the result) and the wall time of the best round. On QEMU virt
(cortex-a72, TCG on an Apple M-series Mac):

| | in the kernel, ns per call | added by seccomp |
|---|---|---|
| no filter | 851 (809 measured again at the end) | |
| a 50-instruction filter whose path for getppid runs 49 instructions and reads an argument | 2048 | +1197 |
| the same filter deciding on the number alone (allowed from the bitmap) | 1075 | +224 |
| 4 stacked 50-instruction filters reading an argument | 4103 | +3252 |

So a 50-instruction filter costs about 24 ns an instruction under TCG, about 1.2 us a call, and a call the bitmap
allows costs about 0.2 us. The wall time of a `getppid` round trip from a program run from a shell is about 45 us
on virt (most of it leaving and re-entering the program), so the filter is 3% of it and the bitmap case is lost
in the noise. TCG makes every instruction several times slower than a Cortex-A72; the figures compare, they do
not predict a Pi. On QEMU's raspi3b (`make test-seccomp BOARD=pi3`, 20,000 calls a round) the same four
figures are 639, 1555 (+916), 891 (+252) and 3169 (+2530) ns.

## Firefox

`make test-seccomp-firefox BOARD=virt` is `make test-glibc-firefox` with the content sandbox on: no
`MOZ_DISABLE_CONTENT_SANDBOX`, and `MOZ_SANDBOX_LOGGING=1`. While Firefox takes its headless screenshot, a zsh
loop reads `/proc/*/status` every second and records each process with `Seccomp: 2`. The test passes when the
content process shows up there and the screenshot is right (the page's teal with its white heading).

It passes. Firefox finds seccomp and TSYNC by its probes, and four child processes install their filter with
TSYNC ("Sandbox: using seccomp tsync" in its log): Web Content, the Socket process, the RDD process and
WebExtensions, each showing `NoNewPrivs: 1`, `Seccomp: 2` and `Seccomp_filters: 1`. With `MOZ_SANDBOX_LOGGING=1`
Firefox prints its filters: 534 to 581 instructions each. The parent runs a file broker for each sandboxed
process (it logs "EOF from pid N" as each one ends). The screenshot is the same as without the sandbox: 1366 by
768, 97% the page's teal, the heading in white. The kernel logged no seccomp kill.

Firefox also uses user namespaces when it finds them, to put the content process in its own empty root and
network. Bramble has no namespaces and no `/proc/PID/ns`, so Firefox does not try them: nothing fails, and it
runs with seccomp and the broker alone, as on a Linux system with unprivileged user namespaces switched off.

## Tests

`make test-seccomp BOARD=virt` (and `BOARD=pi3`) runs `user/linux/cseccomp`, a musl C program with 43 checks, then
its benchmark, and checks the kernel log:

- probes and errors: EFAULT for a null filter, `GET_ACTION_AVAIL`, `GET_NOTIF_SIZES`, EINVAL for unknown flags,
  operations, listeners and prctl arguments;
- the validator: 20 bad programs refused, 4096 instructions accepted, 7 filters of 4096 stacked and the 8th refused
  with ENOMEM;
- no_new_privs: EACCES for a user without it, a filter with it, root without it;
- each action: allow, errno (data, clamp, 0), trap (every SIGSYS field; a handler faking x0, and one moving the pc
  past an instruction), trap with SIGSYS at its default or blocked, kill_process from a second thread,
  kill_thread in a second thread and in the only one, an unknown action, log, trace and user_notif;
- what a filter sees: arch, `BPF_LEN`, the number, all six arguments in both halves, and the pc after `svc`;
- one filter using every instruction, scratch memory and both registers, checked against the same arithmetic
  done in C; a division by a zero X;
- stacking: 7 filters, each action beating the weaker ones, the newest winning a tie;
- inheritance by a forked child (also read from the parent through `/proc/PID/status`), a new thread, and
  `execve`;
- TSYNC onto 3 running threads with no_new_privs; against a thread with its own filter (its tid, or ESRCH);
  with an ancestor filter; against a strict-mode thread;
- strict mode by prctl and by seccomp: write works, getppid and exit_group end it with SIGKILL, exit works, a
  signal handler returns through rt_sigreturn, and strict mode after a filter answers EINVAL;
- the kernel log has lines for log, a `FLAG_LOG` errno, kill_process, kill_thread and the strict kills, and none for
  a plain errno.

`make test-seccomp-firefox BOARD=virt` is above.

## Not done

- User notification (`SECCOMP_FILTER_FLAG_NEW_LISTENER`, `SECCOMP_IOCTL_NOTIF_*`): EINVAL, and
  `GET_ACTION_AVAIL` says EOPNOTSUPP for it.
- `SECCOMP_RET_TRACE` never stops for a tracer: `PTRACE_O_TRACESECCOMP` is not there, so trace always means
  ENOSYS.
- `SECCOMP_GET_METADATA` and `PTRACE_SECCOMP_GET_FILTER` (for checkpointing tools) are not there.
- Windowed apps (started from the desktop) take the same filters through the same code, but only programs run
  from a shell are tested.

## On hardware

Not run on a Pi yet: `make test-seccomp` passes on QEMU's virt and raspi3b, and nothing here depends on the
board. On a Pi 3, 4 or 5 with the test program copied over (`make test-seccomp`
leaves it in `build/seccomp-apps/cseccomp.app`; put it in `/Applications` on the card):

1. In Terminal, as root, run `cseccomp.app`. Expect 43 lines ending `: ok`, then `cseccomp: 43 checks, 0
   failed` and `cseccomp: all ok`. The kernel log (`dmesg`) shows lines such as
   `cseccomp.app[57]: seccomp kill_process: system call 173 at pc 0x40000...`.
2. Run `cseccomp.app bench 100000` for the cost on that board.
3. With Firefox on the card (by hand for now, see [glibc](glibc.md#firefox)), start it, then
   `grep Seccomp /proc/*/status`: Web Content and the other child processes show `Seccomp: 2`.
