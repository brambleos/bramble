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

## 5. Stage-3 re-check (14 Dec): the Pi 5 image vs the wyse archive

Every fix in sections 1-2 was verified still in place (re-read, rebuilt); nothing
was assumed. The arch-paired `#[cfg(target_arch)]` blocks are all landed in
user/rt, the apps, system/ and sdk/crates, and both triples build clean.

### What the Pi 5 image contains (build/sdcard/bramble-firmware.cpio, CARD_CPIO)

| Part | Contents |
|---|---|
| apps/ (card-apps) | calculator textedit preview sketch mines notes console characters grapher clock diskmap player, dropbear, nano, zsh, awk toybox less bc bzip2 xz mandoc, vim lua sqlite jq make |
| system/ | decode, wayland, windowserver, glancehat, launchd, launchctl, log, logger, sshd, plutil |
| sysapps/ | about activity calendar files glance packages settings sysinfo terminal |
| daemons/ | com.bramble.windowserver / glance-hat / sshd (Disabled) / nginx plists |
| usr/ | the ports' /usr tree (PORTS_USR) |
| other | docs, boot/firmware, ld-musl-aarch64.so.1 (BASE_LIB) |

### What BOARD=wyse builds and packs today

`make BOARD=wyse usbstick` builds the kernel, the UEFI loader, and the firmware
cpio with four directories: apps/ (the 30 user/ + user/linux programs),
system/ (10), sysapps/ (9), daemons/ (4 plists) - 49 binaries, every one
verified `x86-64` with `file`/ELF-header scan after packing. sysapps are the
SDK apps (Settings, Files, Glance, Terminal, and the rest); system/ carries the
window server, the Wayland bridge, decode and the launchd tools.

Gaps closed this round (Makefile):

- the `apps` rule built and packed the bare-metal user apps as aarch64 on every
  board (hard-coded `user/target/aarch64-unknown-none/release` and
  `PACK_ARCH=aarch64`), so the wyse cpio carried aarch64 ELFs; it now uses
  `NONE_TRIPLE_$(BOARD)` (aarch64-unknown-none on the Pis - identical paths and
  bytes, x86_64-unknown-none on wyse) and the board's PACK_ARCH;
- the wyse cpio carried only `apps=`; the usbstick recipe now also runs
  BOARD=wyse system-apps and packs system=, sysapps= and daemons=, and pins
  BOARD=wyse on its sub-makes so the archive is always wyse-consistent.

Still open:

- the debian/glibc desktop packages are Pi (aarch64 glibc) artifacts by design.

Closed since the first stage-3 report (same round, on the orchestrator's
follow-up):

- the ports' usr/ tree is NOT in the boot archive. Measured on QEMU (TCG, min
  of three boots each): the loader window (`bramble-uefi: starting` to the
  kernel's first line) was 0.17 s with the 19.9 MiB system archive, 0.37 s with
  the 43 MiB one that carried usr/ - about 190 ms for 25 MiB, over the 100 ms
  the orchestrator set, and worse on the Wyse's real USB 2.0. So the stick now
  carries two archives: bramble-firmware.cpio keeps the system set (apps,
  system, sysapps, daemons; 19 910 656 bytes) and is the only thing the loader
  reads (loader window back to 0.18 s), while the usr tree ships as
  bramble-packages.cpio on the stick's FAT partition (23 744 512 bytes). That
  file is the existing post-ready package path: packs.rs opens it by FAT extent
  (no boot-time copy) and pkg::restore - already called on the wyse boot path
  (src/shell/wyse.rs:49) - lays /usr from the preinstall/wyse-usr-1.0.0.app
  files-tree package (pack --kind files over the usr tree, nginx's staged tree
  merged in; the git-core symlinks and git man pages are deleted exactly as the
  Pi's card-apps rule does, and any symlink escaping the tree fails the build).
  No kernel change was needed beyond the ordering fix the orchestrator landed
  (vfs post_claim calls restore_packages after the stick claim completes; the
  call in shell/wyse.rs:49 stays as a harmless no-op).

  Verified on a clean boot (14 Dec): boot 1 prints "pkg: installing 1 packages"
  -> "installed 1 of 1" -> "1 packages are read in place from the card (2463
  files in /usr, 22.6 MB not copied into memory)" about 130 ms of wall time
  (TCG, loaded host) after the claim; boot 2 of a writable stick repeats only
  the read-in-place line - no reinstall, no extra time. The bulk data is never
  copied on any boot: files are read from the stick by extent, on demand, per
  file. The shell stayed responsive throughout (typed commands echoed with no
  delay). And on that boot the kernel's service loop started launchd from the
  x86_64 archive: `ps ax` shows launchd as pid 4 - the dispatch/exec path
  works; the four daemons are the remaining gap (launchd starts them, but they
  do not stay up yet; their failures land in launchd's own log, not on serial).

### Where the card's programs are

`make BOARD=wyse usbstick` builds the same everyday programs the Pi's card has (`make card-apps`) and
`scripts/wyse-card.py` puts each in one of three places:

| programs | place | cost |
|---|---|---|
| the small desktop apps and the SSH server (`dropbear.app`, which `sshd` starts) | `apps/` of bramble-firmware.cpio, so /Applications | 9.0 MB the loader reads at every start, about 70 ms in the emulator at the rate measured above |
| the command-line tools: awk, bc, less, man, vim, nano, lua, sqlite3, jq, make, xz, the toybox commands | /usr/bin of the wyse-usr package, read in place from the disk | none until one runs; the file keeps the app format, so a tool has the permissions it was packed with |
| Player and Preview, 27 MB | packages of bramble-packages.cpio | copied to the disk once, at the first start |

`scripts/wyse-card-test.py STICK` starts the stick and runs one command of each family;
`scripts/wyse-apps-test.py` opens the desktop apps (its stick needs `console` in cmdline.txt).
`scripts/x86-catalog.py` leaves these programs out of the package catalogue, as the Pi's list does.

### make test-wyse-launchd (new)

New rule plus scripts/wyse-launchd-test.py (no other rule touched): rebuilds
the stick, boots it in QEMU the Stage 2 way (q35, EDK2, snapshot=on so the
stick is never written, -display none, killed in finally), types the login and
`ps ax` one key at a time through the monitor's sendkey (the serial line stays
read-only, exactly as wyse-stage2-test.py drives it), and prints one line per
service. PASS only when boot reached ready, launchd is running and every
daemon not marked Disabled is seen (ps row or a kernel spawn line).

Honest output (14 Dec, 01:05, after the mmu.rs fixes): the boot reaches ready,
the USB keyboard enumerates, the login goes through and `ps ax` runs - it
lists only kernel (pid 1) and sh (pid 3). launchd is not started yet: the
x86_64 system-call dispatch that runs its first exec is still landing. The
test reports `launchd: NOT running` and every service `NOT up`, and exits 1 -
the honest answer until the dispatch works. Everything the test needs is now
proven on the wyse: keyboard, login, shell, ps.
- Stage-4 item 1 (the desktop on the Wyse): the backend/composite analysis and the kernel-needs list are in [wyse-desktop.md](wyse-desktop.md).
