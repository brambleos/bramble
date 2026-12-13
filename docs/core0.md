# Core 0 and the Browser

Bramble's kernel runs on core 0 only: its main loop, every system call, every page fault and the window server's relay. User threads run on cores 1–3 when one is free and on core 0 otherwise; when a thread makes a system call, it stops and waits for core 0 to answer. This note gives the numbers from `make test-browser-speed` (see "Speed" in [browser.md](browser.md)) and what they say about that design. All figures are from QEMU's raspi3b (GPU=sim) and the JIT run unless noted.

## Is core 0 what makes the Browser slow?

It was, but mostly through work that did not need doing:

| | Before | After |
|---|---|---|
| Scroll: core 0 busy | 8.9 s of 12.7 s | 2.8 s of 3.2 s |
| Scroll: system calls / core 0 time in them | 187,887 / 5.9 s | 34,362 / 0.83 s |
| Scroll: user threads waiting for core 0, summed | 12.9 s | 2.5 s |
| Launch to window: core 0 busy | 15.4 s of 21.2 s | 11.6 s of 12.8 s |

Before, 95% of the system calls while scrolling were threads woken for nothing (a wake-up went to every blocked thread in every process), each answered on core 0. The fixes in browser.md (keyed wake-ups, retrying blocked calls in the kernel, keeping user code off core 0, shared window surfaces) removed that work, not the design.

What core 0 still does, from the final run:

| | Launch to window (12.8 s) | Scroll (3.2 s) | Whole run (34.3 s) |
|---|---|---|---|
| Busy | 11.6 s | 2.8 s | 23.0 s |
| Reading file pages on faults | 8.3 s | 0.03 s | 10.9 s |
| System calls | 0.65 s | 0.83 s, of which 0.47 s is the simulated GPU's compositor | 3.0 s |
| User code that ran on core 0 | 0.23 s | 0.70 s | 1.4 s |
| The rest: picking, posting and finishing user runs (35,000 / 15,700 / 107,000 of them), relaying window events, faults | about 2.4 s | about 1.3 s | about 7.7 s |
| Waits for core 0 per user run | 91% under 100 µs, 0.2% over 10 ms | 89% under 100 µs | 92% under 100 µs |

So:

- **Launch is bound by reading the card**, one 4 KB page per fault on core 0, about 0.8 ms each under QEMU. That is the largest single cost and it is I/O, not the single-core kernel: moving it to another core would not make the card faster. What would help is reading less (keeping file pages after a process exits, so a second launch reads nothing) and not blocking core 0 while the card works (DMA with an interrupt in place of the SD host's polled FIFO).
- **While pages run, system calls are a small part of core 0's time.** 3.0 s of 34 s for the whole run. If every call ran on the calling core at no cost, the Browser would save less than a tenth of its time under QEMU.
- **The overhead per user run is the next cost**: posting a thread to a core, waiting for it to finish or block, and switching address spaces, about 70 µs a run under QEMU (much less on hardware, where an address-space switch is not emulated). Fewer, longer runs (a thread that blocks in user space on a futex shared with another core, for example) would cut it.

## Calls that could be answered on the calling core

| Call | Whole run | Core 0 time | Could run on the caller because |
|---|---|---|---|
| `clock_gettime` | 19,674 | 73 ms | a vDSO page with the counter frequency and boot offset makes it a user-space read of `CNTVCT_EL0` |
| `futex` | 7,050 | 34 ms | a wake with no waiters, and a wait whose word has already changed, need only the futex table, not the scheduler |
| `ppoll` readiness | 26,156 | 335 ms | checking readiness without blocking reads pipe and socket queues that live in kernel memory any core can see, given a lock |

Together about 0.45 s of 34 s. A vDSO is the cheapest and safest of the three (no locking: the page is read-only and the counter is per core), and would take 20,000 round trips through core 0 off every Browser run; the futex and `ppoll` fast paths need the kernel's file tables and wait queues to be safe to touch from cores 1–3, which they are not today (they are `Rc`/`RefCell`, single-core by design). None of the three was done: their total is smaller than the run-to-run noise of these measurements.

## What would change the picture

1. Keep file pages cached after the last process using them exits, while memory is free: most of the 8 s of a second launch.
2. SD reads by DMA, so core 0 can answer calls while the card works: the first launch.
3. A vDSO for `clock_gettime`: small, safe, and every program benefits.
4. Only then, answering calls on the calling core, starting with futex wake and non-blocking readiness checks, which needs per-object locks in the file and wait tables.

None of this has been measured on a Pi; QEMU makes address-space switches and self-modifying code (the JIT) far more expensive than hardware does, and the SD card faster or slower depending on the host.
