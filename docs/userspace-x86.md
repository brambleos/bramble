# User-space programs for Intel (x86_64)

Stage-3 item 4: make every Bramble user-space program build for x86_64-unknown-linux-musl /
x86_64-linux-musl in addition to the existing aarch64 builds, without editing the Makefile.
Every change is `#[cfg(target_arch = "...")]` or `#if defined(__aarch64__)` gated; aarch64
behaviour is untouched. Private syscall numbers (BRAMBLE_RUN 1024, WIN_* >= 1025, WS_* >= 1050,
DEC_* >= 1040, DESK_CTL 1039) keep the same value on both arches.

## 1. Inventory (file:line, what it was, the fix)

### Rust

| File:line | aarch64-specific thing | Fix |
|---|---|---|
| user/rt/src/lib.rs:26-110 | `SYS_*` = arm64 numbers (SYS_openat 56, SYS_clock_gettime 113, ...) | paired `#[cfg(target_arch)]` blocks: x86_64 numbers (openat 257, clock_gettime 228, ...); private numbers shared |
| user/rt/src/lib.rs:223-245 | `syscall6`: number in x8, `svc #0` | x86_64: number in rax, args rdi rsi rdx r10 r8 r9, `syscall`, out(rcx) out(r11), `options(nostack)` |
| user/rt/src/lib.rs:505-535 | `syscall`: 3-arg `svc #0` | same x86_64 pattern, 3 args |
| user/rt/src/lib.rs:315-350 | `get_tpidr`/`set_tpidr`: `mrs/msr tpidr_el0` | x86_64: `rdfsbase`/`wrfsbase` inline asm (`options(nomem, nostack, preserves_flags)`); the kernel sets CR4.FSGSBASE on every core and save/restores the FS base on context switch; no syscall on the hot path |
| user/rt/src/lib.rs:350-375 | `_start` global_asm!: `mov x0, INIT_SP` + branch to main | x86_64: `xor ebp,ebp; mov [rip+INIT_SP],rsp; call main; call rt_exit` |
| user/apps/fp/src/main.rs:3-24 | `use core::arch::aarch64::*`, FPCR/FPSR constants | x86_64: MXCSR constants (default 0x1F80, toward-zero 0x3000, bits 13:12) |
| user/apps/fp/src/main.rs:30-115 | `registers()`: ldp/stp of 32 q-regs + `msr fpcr`/`mrs fpsr` around `svc #0` | x86_64: `movups` over 16 xmm regs, MXCSR saved to a stack slot (not a clobberable reg) across the `syscall` pair, restored after |
| user/apps/fp/src/main.rs:195-215 | `maths()`: NEON `vfmaq_f32`/`vaddvq_f32`/`vdupq_n_f32` | x86_64: scalar f32 loop, identical expected values (half 250250.0, sum 4004.0) |
| user/apps/udf/src/main.rs:8-14 | `udf #0` | x86_64: `ud2` |
| user/apps/null/src/main.rs:8-15 | `mov {v}, {a}` + `ldr {v}, [{a}]` | x86_64: `mov {v}, [{a}]` |
| user/apps/kread/src/main.rs:10-18, src/bin/kread-virt.rs:10-20 | `ldr` of kernel addresses | x86_64: `mov {v}, [{a}]` |
| user/apps/kexec/src/main.rs:10-16, src/bin/kexec-virt.rs:10-17 | `blr` to the kernel | x86_64: transmute kernel address to `extern "C" fn()` and call (`call *%rax`) |
| user/.cargo/config.toml:1-15 | `[target.aarch64-unknown-none]` only, default aarch64 | added `[target.x86_64-unknown-none]` with identical PIE rustflags; default unchanged |
| sdk/crates/bramble-gui/src/sys.rs:5-70 | own arm64 `SYS_*` set | paired x86_64 numbers (read 0, write 1, openat 257, newfstatat 262, getdents64 217, ppoll 271, ...); O_DIRECTORY 0o40000 vs 0x10000 |
| sdk/crates/bramble-gui/src/sys.rs:250-330 | own `syscall`/`syscall6` (`svc #0`) | x86_64 `syscall` forms; SYS_BRAMBLE_RUN 1024 shared |
| sdk/crates/bramble-gui/src/fs.rs:11-15 | stat buffer `[0u8; 128]` (arm64 struct stat) | `STAT_SIZE` = 128 (arm64) / 144 (x86_64); st_size is at offset 48 on both, so no offset changes |
| system/wayland/src/sys.rs:3-40 | own arm64 `SYS_*` set (CLOSE 57, READ 63, MMAP 222, ...) | paired x86_64 numbers (3, 0, 9, ...) |
| system/windowserver/src/sys.rs:13-20 | SYS_FUTEX 98, SYS_MUNMAP 215 | x86_64: 202, 11 |
| system/windowserver/src/desktop/display.rs:105-131 | cache maintenance: `mrs ctr_el0`, `dc cvac`, `dsb sy` | x86_64: no-op (hardware-coherent caches) |
| system/decode/src/main.rs:108-111 | `udf #0` | x86_64: `ud2` |
| sdk/crates/glance-data/src/system.rs:7-45 | `svc #0` for DESK_CTL 1039, gated `all(linux, aarch64)` | second gate `all(linux, x86_64)`: `syscall`, number in rax; fallback now `not(aarch64 or x86_64)` |

### C programs (user/linux/)

| File:line | aarch64-specific thing | Fix |
|---|---|---|
| user/linux/cseccomp/main.c:21-56 | asm funcs `mov x8, #176; svc #0` (cs_getgid), `#173` (cs_skip); numbers are already the x86_64 ones (176 = getuid, 173 = getppid) | x86_64: `mov $176, %eax; syscall` (AT&T; `$0x1` where a bare `$1` would be an operand reference); mcontext `.regs[]/.pc` -> `.gregs[REG_RAX/REG_RIP]`, pc += 2; `AUDIT_ARCH_SELF` macro (AARCH64 / X86_64) in the BPF filter and the getppid assertion |
| user/linux/swappress/main.c:18-25, 197-236 | `ADD_IMM`/`RET` arm64 encoding; `sync_code` = `mrs ctr_el0`, `dc cvau`, `ic ivau`, `dsb ish`, `isb` | x86_64: emit `add edi, imm32; mov eax, edi; ret` (9 bytes), `sync_code` = `mfence` (coherent caches); code pools as byte pointers |
| user/linux/webkern/jit.c:3-60, 205-235 | same `ctr_el0()`/`emit`/`sync_code` pattern plus a `CTR_EL0` read check; `zva()` = `dczid_el0` + `dc zva` | x86_64: emit/mfence as in swappress; the CTR check is skipped (no user-readable cache-line register); `zva()` is a `note()` (x86 has no ZVA) |
| user/linux/webkern/misc.c:70-100 | `counter()`: `mrs cntfrq_el0` / `cntvct_el0` | x86_64: `rdtsc` pair (same test: the clock advances while the child sleeps) |
| user/linux/webkern/spawn.c:412-420 | `bad_thread`: `mrs midr_el1` from EL0 (illegal, kills the process with SIGILL) | x86_64: `ud2` (the x86 illegal instruction, same test outcome) |
| user/linux/webkern/suspend.c:8-95 | `wk_spin`/`wk_load` asm: stp/ldp of x19-x23, d8/d9; the ucontext inspect reads `regs[]`, `pc`, `sp`, `pstate`, the FPSIMD record in `__reserved` | x86_64: `wk_spin` in AT&T (push rbx rbp r12-r15, magic in r12/r13, xmm8/xmm9 = magic/magic+1, spin on the stop flag); `wk_load` = `movl (%rdi), %eax` (two bytes); inspect reads `gregs[REG_R12..15/REG_RIP/REG_RSP/REG_RBP]` and cs RPL 3 (no FPSIMD record on x86; xsave is still exercised via xmm8/9) |
| user/linux/webkern/suspend.c:250-300 | `on_segv_skip`: `regs[0] = 1234; pc += 4`; `uc_mcontext.fault_address` (arm-only field) | x86_64: `gregs[REG_RAX] = 1234; gregs[REG_RIP] += 2`; `fault_address` taken from `si_addr` |
| user/linux/webkern/lib/wkbig.c:17-35 | `.fill 2097152,4,0xd503201f` (2 MiB of `ret` words); `wk_far` = `mov x0, #77; ret` | x86_64: `.fill 2097152,1,0xC3` (2 MiB of `ret` bytes); `wk_far` = `mov $0x4d, %eax; ret`; the 60 MiB `.rodata` blob is portable |
| user/linux/glibctest/gtest.c:92, 166, 199, 299-310 | `AT_PLATFORM`/`uname().machine` must be "aarch64"; `/usr/lib/aarch64-linux-gnu`; `mrs tpidr_el0` | x86_64: "x86_64" / `/usr/lib/x86_64-linux-gnu`; thread pointer from `movq %%fs:0, %0`, the pthread_self pointer found by scanning the descriptor (glibc and musl keep it within the first 64 bytes). The .cc files (gexc, gexcept) have no arch code and stay host-native |
| user/linux/cdebug/check.c:55-62, 111-145, 179-186, 316 | `regs.pc`/`regs.sp` (arm64 `user_regs_struct`); `regs[19]` write/read-back; planted `brk #0` (0xd4200000) via POKETEXT; syscall stop checks `regs[8]`/`regs[0]`; `__asm__("brk #0")` | x86_64: `rip`/`rsp`/`r12`/`orig_rax`/`rax`; plant one `0xCC` (int3) byte, keeping the rest of the word; `TRAP_BRKPT` = 0 fallback (the x86 int3 stop has no si_code); `int3` |

All other C programs (cadmin, cconc, cfiles, cgrow, chello, cipc, ckgaps, clatency, cnet6,
cpath, cposix, cpty, cread, csigchld, csock, cstore, czsh, fileio, fwatch, fwtest, manpty,
netstall, ostone, pcache, swaptest, termfile, tzc, and glibctest's gtls/gdyn/mrelay) are
arch-neutral: they use only libc/syscall-API code, and the kernel's x86_64 Linux ABI layer
translates the numbers.

## 2. Build results

Method: Rust via `~/.cargo/bin/cargo build --release --target ...` (rustup), C via
`zig cc -target ... -fPIE -pie -O2` (the Makefile's exact flags). Bare-metal Rust is
`*-unknown-none`; std-based Rust is `x86_64-unknown-linux-musl`; C is `x86_64-linux-musl`.
The aarch64 columns are the same commands with the aarch64 targets.

| Crate / program | aarch64 | x86_64 |
|---|---|---|
| user workspace (rt + 20 apps, incl. kread/kread-virt, kexec/kexec-virt) | PASS | PASS |
| system/launchd | PASS | PASS |
| system/decode | PASS | PASS |
| system/wayland | PASS | PASS |
| system/windowserver | PASS | PASS |
| sdk/crates/bramble-gui | PASS | PASS |
| sdk/crates/bramble-draw | PASS | PASS |
| sdk/crates/bramble-tz | PASS | PASS |
| sdk/crates/glance-data | PASS | PASS |
| user/linux/rhello, rpanic, rfiles (rustc one-shot) | PASS | PASS |
| user/linux: cadmin cconc cfiles cgrow chello cipc ckgaps clatency cnet6 cpath cposix cpty cread cseccomp csigchld csock cstore czsh fileio fwatch fwtest manpty netstall ostone pcache swaptest swappress termfile tzc (30, `zig cc -fPIE -pie -O2`) | PASS | PASS |
| user/linux/cdebug (9 programs + libscale.so, per debug-test.py) | PASS | PASS |
| user/linux/webkern (main `-dynamic` + jitnote.S + libwkbig.so `-shared`) | PASS | PASS |
| user/linux/glibctest gtest.c + gtls.c + gdyn.c (zig `-target x86_64-linux-gnu`, glibc) | PASS (compile) | PASS (compile) |
| user/linux/glibctest mrelay.c (`zig cc -dynamic`) | PASS | PASS |
| user/linux/glibctest gexc.cc / gexcept.cc (host g++, native build by design) | n/a | n/a |
| user/linux/nodetest | raw copy, not compiled | raw copy, not compiled |

One benign warning remains on both arches: an unused `mut` in user/apps/sys (pre-existing).
## 3. Makefile changes (applied)

Added after the `TRIPLE_wyse := targets/x86_64-bramble.json` line (line 25):

```make
# User-space target per board: Rust std crates and the zig-compiled C programs.
# The kernel target is TRIPLE_$(BOARD) above; the user-space triple follows the
# board's architecture but is a Linux/musl triple, not the bare-metal one.
USER_TRIPLE_pi3  := aarch64-unknown-linux-musl
USER_TRIPLE_pi4  := aarch64-unknown-linux-musl
USER_TRIPLE_pi5  := aarch64-unknown-linux-musl
USER_TRIPLE_virt := aarch64-unknown-linux-musl
USER_TRIPLE_wyse := x86_64-unknown-linux-musl
ZIG_TRIPLE_pi3  := aarch64-linux-musl
ZIG_TRIPLE_pi4  := aarch64-linux-musl
ZIG_TRIPLE_pi5  := aarch64-linux-musl
ZIG_TRIPLE_virt := aarch64-linux-musl
ZIG_TRIPLE_wyse := x86_64-linux-musl
```

Then two global substitutions (34 `zig cc` lines, 3 rustc one-shot lines; the
line numbers below are from before the variable block was inserted):

- `zig cc -target aarch64-linux-musl`  ->  `zig cc -target $(ZIG_TRIPLE_$(BOARD))`
- `rustc --target aarch64-unknown-linux-musl`  ->  `rustc --target $(USER_TRIPLE_$(BOARD))`

Done: the daemons (system/launchd, decode, wayland, windowserver), the nine SDK apps
and wstest build through packapp (`bramble-app build`), which now takes
`--target aarch64-unknown-linux-musl|x86_64-unknown-linux-musl`; the Makefile feeds it
`$(APP_BUILD)` (an ifeq on BOARD, so the Pi recipe text is byte-identical) and each
workspace's `.cargo/config.toml` carries the PIE rustflags for both triples. The
three hard-coded cargo output paths (LAUNCHD_BIN, WS_TEST_ELF, the glance pack line)
use `$(USER_TRIPLE_$(BOARD))`. `pack` accepts both machines (tools/pack/src/elf.rs)
and enforces the board's architecture: `--arch aarch64|x86_64`, defaulting to the
`PACK_ARCH` environment variable, which the Makefile exports per board
(`PACK_ARCH_$(BOARD)`); a mismatch is rejected with a message, never silently
accepted. bramble-app runs the `$CARGO` cargo when set (the Makefile exports the
rustup one; the default PATH cargo may lack the musl target).
Verified: `make BOARD=wyse apps` packs every user program, `make BOARD=wyse
system-apps` packs the daemons, the SDK apps and the launchd tools as x86_64, and
`make BOARD=wyse usbstick` assembles the 512 MiB stick with the firmware cpio;
`make BOARD=pi5 launchd` still builds and packs the aarch64 daemon unchanged.

For BOARD=wyse the outputs land where they already do: the C programs in
`build/linux/`, the daemons in `build/wyse/...` via the stick assembly
(scripts/mkstick.py), and the user/ apps in `user/*/target/$(USER_TRIPLE_wyse)/release`.
No new directory is needed because only one board builds at a time. The one exception
is glibctest, whose .cc files are built by the host g++ (build.sh) and therefore must
run on a x86_64 glibc host, not cross-compiled; everything else in that directory is
portable and cross-builds as shown in section 2.

## 4. What needs kernel support (named)

Nothing in the code above is blocked: every build passes. These tests, however, only
pass end-to-end if the x86_64 kernel layer provides the matching feature:

- seccomp BPF with `si_arch == AUDIT_ARCH_X86_64` (cseccomp).
- ptrace NT_PRSTATUS/NT_FPREGSET regsets with the x86 layouts and the `0xCC`/int3
  trap path (cdebug).
- SIGUSR1 suspend with a x86 ucontext (gregs, xsave) in webkern's suspend test.
- JIT: PROT_EXEC mmap/mprotect and, for the unmarked-process refusal, the JIT mark
  check must inspect the x86 ELF note (webkern; the note itself is portable data).
- glibc's `__rseq` registration (glibctest links it) — the kernel's rseq must accept
  the x86 layout.
- rseq/rseq-size and the fs base (fs:0) the kernel must set per thread for glibc
  pthreads (glibctest's thread-pointer check).
- CR4.FSGSBASE (bit 16) set on every core before user code runs, and each
  thread's FS base saved/restored on every context switch (user/rt's
  `get_tpidr`/`set_tpidr` use `rdfsbase`/`wrfsbase`, and the kernel advertises
  it as AT_HWCAP2 bit 1, like Linux).

Everything else runs on the existing `src/arch/x86_64/linux_abi.rs` translation layer.
