# Bramble processor layer - the `crate::arch` contract

Stage 1 of the Wyse 5070 port moved everything instruction-set specific under
`src/arch/<arch>`. This document is the interface: a new processor layer is
accepted when the shared kernel links against it unchanged and every item
below exists with the stated semantics. The Arm implementation is
`src/arch/aarch64/` (see it for reference); the Intel layer will live in
`src/arch/x86_64/` and implements exactly this.

## Shape

- `src/arch/mod.rs` selects the layer with `#[cfg(target_arch = ...)]` and
  re-exports it. The crate root does `mod arch; pub use arch::*;` so shared
  code keeps writing `crate::cpu`, `crate::mmu`, ... and never names the
  processor. A new layer must therefore expose modules with exactly these
  names:

  `cpu`, `cache`, `mmu`, `exception`, `timer`, `fiber`, `start`, `firmware`,
  and additionally `semihost` when the `qemu-exit` or `sim` feature is on.

- Shared code may only use the items listed here. Anything else a layer keeps
  private to itself: the vectors, the boot trampoline, the secondary-core ABI
  and the entry assembly are internal to the layer.
- The entry point stays `kernel_main(boot_el: u64, dtb: u64) -> !` (extern C,
  called by the layer's start code). `boot_el` is printed on the banner; pass
  0 where it has no meaning. `dtb` is a firmware table pointer the board code
  interprets (x86_64: whatever the UEFI step hands over; pass 0 until then).
- A layer must not allocate, must not print, and may call only:
  `crate::irq::handle()` from its interrupt entry (the board's interrupt
  controller dispatcher), `crate::smp::core_id`-level state it owns itself,
  and `crate::sync::mmu_on()` from `mmu::init` (see below). Panic and console
  output on the boot path belong to shared code (`src/power.rs`,
  `src/console.rs`); the arch layer never prints early - the first thing
  shared code does after the stack is up is `exception::init()` then
  `uart::init()`, so the layer must survive taking a fault with no console by
  panicking (the shared panic handler prints and reboots).

## cpu - interrupt masking, fences, idle

All per-core. None may sleep.

| item | semantics |
|---|---|
| `pub fn irq_save() -> u64` | mask the async interrupt class on this core, return an opaque token restoring the previous state. Used as the lock primitive under `SpinLock`. |
| `pub fn irq_restore(t: u64)` | restore the mask from a token. Never widen masking outside a token pair. |
| `pub fn irq_enable()` / `pub fn irq_disable()` | unmask / mask the interrupt class on this core. |
| `pub fn mask_all()` | mask every asynchronous class (debug, SError, IRQ, FIQ on Arm; `cli` plus whatever else the platform can take, e.g. Machine-Check, on x86). Used on a core before its scheduler loop begins. |
| `pub fn irq_pending() -> bool` | an IRQ is pending for this core while masked. Non-destructive. Arm: `ISR_EL1` bit 7; x86: a pending vector in the local APIC (IRR) at or below the deliverable class. |
| `pub fn irq_take() -> bool` | if an IRQ is pending, arrange for it to be delivered now (the trap runs with the handler it would normally run) and mask again; true if one was pending. Arm: brief `DAIF` unmask; x86: this has no direct equivalent - the honest approximation is to check pending, then `sti; cli` behind a guard that routes the resulting trap through the normal path, or report false and rely on the servicing core. |
| `pub fn wait_event_irqs()` | halt this core until an event with IRQs unmasked; mask again on wake. Used by cores that service IRQs. |
| `pub fn wfi()` | halt until the next interrupt; callers hold IRQs unmasked when they can be taken. |
| `pub fn wfe()` | halt until an event: `send_event()`, the event stream (see `timer::event_stream`) or an interrupt that becomes taken. Callers may hold IRQs masked, so the core must still wake - on Arm the 20 kHz event stream covers this; x86 has no global event: implement with a per-core wake flag plus `MONITOR`/`MWAIT` (Goldmont supports them) or `sti; hlt; cli` when pending-checked, and make `send_event` and timer expiry land on that flag. Deadlock here stalls the scheduler, so waking is mandatory, prompt wake is not. |
| `pub fn sevl()` | set the local event register so the next `wfe()` falls through (Arm). x86: set the per-core wake flag. Used after handling an IRQ so a wake-up event does not consume a park cycle. |
| `pub fn sev()` | signal all cores' event registers (Arm; x86: raise the equivalent of `send_event` on every core). |
| `pub fn send_event()` | order this core's preceding stores, then wake cores parked in `wfe()`. Arm: `DSB ISH; SEV`. This is the only inter-core signal the shared scheduler uses (`smp::signal`). x86: a store barrier plus an IPI to a harmless vector, or a wake-flag store if `wfe()` monitors one; it must not block and must be cheap (it runs on every scheduler hand-off). |
| `pub fn isb()` | complete the effects of preceding instructions before fetching on. x86: no-op is fine wherever the preceding fence already serialises (the kernel uses it after mask and MMU-register changes). |
| `pub fn dsb_sy()` | full system barrier, incl. devices. x86: `mfence` (device memory is already coherent). dma::publish and the display list use it. |
| `pub fn dmb_ish()` | ordering barrier, inner shareable (the scheduler's kick check). x86: `mfence`. |
| `pub fn core_id() -> usize` | this core's index, `0..crate::smp::MAX_CORES`; core 0 is the boot core and the one that owns the session. x86: LAPIC id mapped to the kernel's core index (the MADT order is the natural map). |
| `pub fn model() -> &'static str`, `pub fn part() -> Option<u32>`, `pub fn stepping() -> Option<(u32, u32)>` | CPU identification for `/proc` and sysinfo. `part`/`stepping` return None where the notions do not apply. |
| `pub fn hwcap() -> (u64, u64)` | the two HWCAP words advertised to new aarch64 processes (AT_HWCAP/AT_HWCAP2). x86_64 has no aarch64 processes; return `(0, 0)` and let the x86 personality (a later stage) supply its own via a different path. |
| `pub fn thread_pointer() -> u64`, `pub unsafe fn set_thread_pointer(v: u64)` | the EL0/user thread pointer (TPIDR_EL0; x86: the FS base MSR). Saved and restored by the task switch path in `src/task.rs`. |
| `pub fn breakpoint()` | raise a synchronous breakpoint the vector layer counts and steps over; only the self-test uses it. x86: `int3`, counted as EC 0x3c. |
| `macro sysreg! / set_sysreg!` | `pub(crate)`, Arm-only. Shared code must stop using them as the port progresses (see Leaks below); x86_64 does not export them. |

## exception - vectors, trap frame, user copy

- `pub fn init()` install the vector table / IDT and per-core trap state.
  Called by shared code on core 0 before devices are on; secondaries install
  their own copy inside the layer's start-up.
- The entry contract: asynchronous device interrupts taken at any exception
  level call `crate::irq::handle()` (which dispatches to the board driver and
  acks the controller); timer expiry reaches `crate::timer::on_irq()` through
  it. Interrupts are only ever enabled on cores the scheduler allows to
  service them. Synchronous traps from EL0/user mode do not call panic: they
  save the frame and return to the scheduler (see `enter`), with two
  exceptions handled silently (breakpoints counted; the recoverable stores
  below). SError/uncontainable faults may panic.
- `pub struct Regs` - the user-visible trap frame. Public fields shared code
  reads and writes, in this exact role:
  - `x: [u64; 31]` - general registers. On x86_64 map them: `x[0..6]` to the
    six syscall argument registers (RDI, RSI, RDX, R10, R8, R9), `x[8]` to
    the syscall number (RAX on entry, kept out of the argument slots),
    `x[0]` doubles as the return value on exit. The remaining `x[9..31]` only
    need to exist for `prstatus`/coredumps; zeroes are acceptable.
  - `sp` - user stack pointer; `pc` - program counter at the trap or of the
    resume point; `spsr` - flags. Shared code treats `spsr` as an ARM SPSR:
    it masks with `0xF << 28` (NZCV) and sets bit 21 (SS, single-step) - the
    x86 layer must translate RFLAGS to NZCV-in-31..28 (N=SF, Z=ZF, C=CF,
    V=OF) and SS to TF, on entry to and exit from user mode.
  - `fpcr`, `fpsr` - FP control/status (x86: MXCSR split, or keep them
    synthetic and save the real state in the switch path).
  - `esr`, `far` - fault syndrome and faulting address, in the ARM encoding.
    The shared fault decoder (`src/task.rs`, `src/shell/app.rs`,
    `src/shell/faultcode.rs`) reads `esr >> 26` as EC and `esr & 0x3f` as
    DFSC/FSC, and `esr & (1 << 6)` as write, `& (1 << 8)` as cache-maintain.
    An x86 layer must synthesise these words from exceptions: instruction
    fetch fault -> EC 0x21 (or 0x20), data fault -> EC 0x24 or 0x25 with FSC
    0x04..0x07/0x0a..0x0d for translation/permission per the page-table state,
    a guard-page stack growth as a write permission fault, #DE -> EC 0x00,
    #GP/#UD on MSR/SYS instruction -> EC 0x18, #AC misaligned -> EC 0x21 or
    data abort with DFSC 0x21, #NM -> EC 0x07, SError equivalent -> EC 0x2f,
    #PF at a not-present page for WFE/PAUSE-like traps is not needed (PAUSE
    exits do not trap; report EC 0x01 only if you emulate it). SVC from user
    mode -> EC 0x15 in the range reported by `kind_name`.
  - `q: [u128; 32]` - vector registers, only used by signal frames and
    coredumps; on x86_64 keep them as a storage slot for XMM0-15 pairs or
    zeroes.
  - `Regs::new(pc, sp) -> Regs` - a zeroed frame entering at `pc` with stack
    `sp`, ready for `enter`.
- `pub unsafe fn enter(&mut Regs) -> u64` - run until this task traps,
  saving the kernel context; returns one of the `KIND_*` codes. Called only
  from the scheduler loop (`Task::resume`).
- `pub const KIND_SYNC_EL0: u64 = 8`, `KIND_IRQ_EL0: u64 = 9`; `pub fn
  kind_name(kind: u64) -> &'static str` - the trap kinds `enter` returns and
  their names (the values are ARM vector indexes; x86 must deliver the same
  numbers for the same situations: synchronous-from-user = 8, asynchronous
  device interrupt = 9). The scheduler matches on them.
- `pub fn init_user()` - permit and configure user mode (EL0/RING3): flags,
  access to the time counter from ring 3, thread-pointer read-only zeroing.
  Called before the first entry into a task after this core's user window
  changed.
- `pub unsafe fn set_single_step(on: bool)` - arm/disarm hardware
  single-stepping for ptrace (x86: TF or debug-control equivalent; the caller
  keeps the per-core cache and the SPSR.SS bit).
- Recoverable user access - these never fault the kernel: they return
  false/None and leave the task's state untouched on failure. They are the
  only safe way to touch user memory:
  `store_user(u64, u64) -> bool`, `store_user32`, `store_user8`,
  `copy_to_user(addr, &[u8]) -> bool`, `load_user(u64) -> Option<u64>`,
  `load_user32`, `load_user8`, `copy_from_user(addr, &mut [u8]) -> bool`
  (all or nothing, checked bounds). They must not fault on valid-but-unmapped
  user pages any more than on invalid ones: they report failure, not signals;
  the caller decides. x86: SMAP/PAN must be honoured - the reference
  behaviour is a fault-suppressed access with fixup.
- `pub fn probe_faults(addr: u64, write: bool) -> bool` - try a read (and for
  `write` also a write) at `addr` and report whether it faulted; used by
  driver probes (PCI, DTB, SD). Must work on kernel addresses and must not
  crash on fault. On x86_64 the equivalent is a faultfixup-wrapped access.
- `pub fn breakpoints() -> u64` - count of breakpoint exceptions taken and
  stepped over (self-test checks it grows after `cpu::breakpoint()`).
- Fault bookkeeping the vector layer owns: `stack_guard`-relative kernel
  stack overflow panics on the emergency stack; an EL0 trap with no task
  loaded panics. These are policy sentences inside `exception.rs` - the x86
  layer keeps the same behaviour.

## timer - counter, tick, one-shot

Per-core deadline timer and one shared monotonic counter.

| item | semantics |
|---|---|
| `pub fn freq() -> u64` | counter ticks per second (x86_64: the invariant TSC rate from CPUID.15h/20h, never the bus clock). |
| `pub fn now() -> u64` | counter value; must be identical across cores and not run while a core is halted (both true of the ARM virtual counter and the invariant TSC). |
| `pub fn us_to_ticks(us) / ticks_to_us(t)` | conversions, saturating. |
| `pub fn deadline_us(us) -> u64` | `now() + us_to_ticks(us)`, saturating; the currency every timeout in the kernel uses. |
| `pub fn delay_us(us)` / `delay_ms(ms)` | bounded busy-wait for driver settling; never a sleep. |
| `pub fn start_periodic(hz)` | core 0 only: begin a periodic IRQ source at `hz`, rescheduling itself after each `on_irq`. |
| `pub fn on_irq()` | called from `crate::irq::handle()` on timer expiry: bump `ticks`, reschedule or stop. |
| `pub fn ticks() -> u64` | periodic tick count (uptime estimate for `timer_interrupts` self-test and `/proc`). |
| `pub fn wake_at(deadline)` | one-shot IRQ on this core at/after `deadline`, cancelling any periodic schedule on this core. |
| `pub fn stop()` | disable this core's timer IRQ, cancelling the periodic schedule. |
| `pub fn arm_deadline(t)` / `pub fn disarm()` | one-shot IRQ start/stop that does not touch the periodic state (the scheduler arms task slices with these). x86: TSC-deadline mode (MSR 0x6E0) or one-shot APIC timer. |
| `pub fn suspend_state() -> (u64, u64)` / `resume_state(s)` | save/restore this core's timer (control, comparator) so a driver can park it on a deadline (`sleep_until` in the SD driver) and put back exactly what it found; on x86 save the deadline MSR, timer-initial-count and LVT timer. |
| `pub fn event_stream(on: bool)` | ARM-only: feed WFE waiters a ~20 kHz event stream (and show CNTVCT to EL0) while a core parks with IRQs masked, so parked cores poll at 20 kHz. On x86_64 this is a no-op **only if** `wfe()` is implemented with a mechanism that also wakes on `send_event` and on timer expiry; a `wfe` that can only wake on an interrupt must make park-deliverable IRQs actually land (the scheduler parks runner cores here). |
| `pub fn irq_works() -> bool` | self-test: arm the per-core timer now and confirm the IRQ line goes pending and clears (a core is not allowed to run apps until this passes). x86: same via the local APIC's in-service/pending registers. |
| `pub fn add_idle(ticks)` / `idle_ticks()` | idle-time accounting (bookkeeping only). |

## cache - maintenance

Device-coherency helpers. On x86_64, main memory is cache-coherent and these
are no-ops (a compiler `fence(MemoryOrder::SeqCst)` at most); keep the
signatures.

| item | semantics |
|---|---|
| `pub fn dcache_line() -> usize` | clean/invalidate granularity (64 on x86). |
| `pub fn clean_invalidate(va, len)`, `clean(va, len)`, `invalidate(va, len)` | by-VA maintenance before/after DMA on non-coherent bus-master devices (UART, SD, USB on the Pi). The Wyse's PCIe devices are coherent, so no-ops are correct there. |
| `pub fn invalidate_icache()` | whole-ICU invalidate (used after loading kernel modules and re-entry into freshly written code). x86: no-op (processors snoop stores into their own icache; `isb`-like serialisation is done by callers). |
| `pub fn sync_code(va, len)` | publish freshly written code for execution (JIT): clean data lines, invalidate the icache for that range. x86: no-op. |

## mmu - page tables

The kernel is direct-mapped at boot identity for the low window; apps live in
a fixed user window. Everything below is used outside the arch layer (mostly
`src/task.rs`, `src/board.rs`, `src/main.rs`, the page cache, `src/swap`).

Types and constants:

| item | semantics |
|---|---|
| `pub enum Memory { Normal, NonCacheable, Device, Unmapped }`, `pub struct Region { start, end, kind }` (+ `Region::EMPTY`) | what the board's memory map says about a range; handed to `init`. |
| `pub const USER_BASE: u64`, `USER_SIZE: u64`, `USER_SLOTS: usize`, `USER_SPAN: u64` | the app address window: `USER_SLOTS` slots of `USER_SIZE` (1 GiB) each starting at `USER_BASE` (0x40_0000_0000). The x86_64 layer keeps these exact values - task code treats the window as slot-addressed, and 0x40_0000_0000 is canonical and free. |
| `pub const KERNEL_SPAN: u64` | size of the identity window the kernel image is mapped into. |
| `pub const SW_OWNED, SW_SHARED, SW_COW, SW_SWAP: u64` | software bits in a page-table entry (one per bit); the paging engine's state. On x86_64 use the same bit positions (55-58) - they are ignored by hardware (available bits 52-62 of an x86 PTE... verify AVL availability at the top level; PML4/PDPE have bits 52-63 available, and PDE/PTE use 52-62 as AVL - the Wyse step must confirm and, if the positions clash with hardware, re-pick and update only this line). |

Functions:

| item | semantics |
|---|---|
| `pub fn init(regions: &[Region])` | build the kernel tables from the board map, turn the MMU and caches on, then call `crate::sync::mmu_on()`. Runs on core 0 before the console is on. |
| `pub fn enabled() -> bool`, `kernel_size()`, `kernel_block()`, `text_range()`, `stack_guard()` | kernel layout queries (memory info, self-test, the vector's overflow panic). |
| `pub fn map_ram(start, end) -> u64` | add mapped normal memory (returns the end actually mapped); used at boot when the firmware reports more RAM than the image window covers. |
| entry builders: `user_page(va, writable, executable) -> u64`, `user_none(va) -> u64`, `table_entry(t) -> u64`, `uncached(e) -> u64`, `is_uncached(e) -> bool`, `with_frame(e, frame) -> u64` | produce/modify entries for the user window; `user_none` is a present-but-denied page (permission fault, not a hole). |
| entry readers: `page_frame`, `page_readable`, `page_writable`, `page_executable`, `page_young`, `young`, `old`, `read_only`, `next_table`, `user_frame(e, write)` | interpret entries for the paging, swap and COW machinery; `user_frame` returns the frame if the entry permits this access from EL0. |
| `pub fn make_core_table(core) -> u64` / `pub fn use_core_table(t: u64)` / `pub fn set_user_window(dir: u64) -> bool` | per-core top-level tables (core 0 keeps the boot table, secondaries get copies with the user window cleared); switch this core's table; copy the current task's user-window directory in (the paging root, `dir == 0` clears), returning whether anything changed - the caller then calls `init_user`. |
| `pub fn flush_tlb()` / `flush_tlb_range(va, len)` | drop shared translations system-wide after a change that other cores may have cached; range form takes a byte VA and length. |
| `pub fn store_barrier()` | page-table stores by this core are ordered and this core's own fetches/loads cannot use a stale TLB entry afterwards (used by every page-table update path before `set_user_window`/fault return). |
| `pub fn flush_tlb_local(va)` | drop one page from this core's TLB only, after `store_barrier` (used when a live page went read-only and this core must stop using the writable mapping). x86: `invlpg (va)`. |

## fiber - kernel threads and context switch

`Fiber::new(Box<dyn FnOnce()>) -> Option<Self>`, `resume(&mut self) -> bool`,
`done`, `ready(now)`, `wake()`, `pub fn wait(until: u64) -> bool`,
`rest(until: u64) -> bool`, `due() -> bool`, `share()`, `NEVER: u64`.

A fiber is a scheduler stack on core 0 (the shared scheduler only migrates
tasks, not fibers). The switch saves/restores the callee-saved set, the FP
control and the interrupt mask, so masked state travels with the fiber - on
x86_64 save RBX, RBP, R12-R15, the x87/SSE state the ABI requires and RFLAGS
(carrying the IF bit across, matching the Arm DAIF behaviour). Stacks are
256 KiB with a canary word at the base and a guard below; allocation layout
is internal. `wait`/`rest` return false when called outside a fiber (the
caller then busy-blocks).

## start - bringing up the other cores

| item | semantics |
|---|---|
| `pub fn snapshot()` | capture whatever a cold core needs from core 0's live state (Arm: MAIR/TCR/TTBR0/SCTLR, cleaned to RAM). Called by core 0 once, before waking anyone. |
| `pub fn wake(core: usize) -> bool` | start kernel core `core` (indices match `cpu::core_id`); true when the wake call was accepted (not proof it came up). Arm: PSCI `CPU_ON` or the Pi3/4 mailbox; x86_64: INIT-SIPI-SIPI to the LAPIC from the MADT. |

The woken core ends up calling the shared `#[no_mangle] extern "C"
secondary_main(core: u64) -> !` (in `src/smp.rs`, private symbol) with all
interrupts masked and paging (or its no-MMU stage) set up by the layer's own
trampoline; `secondary_main` then loads the core table and the controller.
Any ABI the trampoline needs (spin address, boot block, 16-bit shim, page
tables for early identity) is internal to the layer; only `snapshot`, `wake`
and `secondary_main` cross the boundary.

## firmware - reset and power off

| item | semantics |
|---|---|
| `pub fn system_reset()` | ask the platform firmware to reboot. May return if there is no way - shared `src/power.rs` then uses the board fallback (Pi watchdog) and finally halts with a message. |
| `pub fn system_off()` | ask the firmware to remove power. May return. x86_64: ACPI PM or QEMU `isa-debug-exit` style port if the platform has one; on real UEFI hardware without an ACPI power button protocol this may legitimately do nothing and let the board path halt the CPU. |

## semihost - emulator exit (`qemu-exit` / `sim` only)

`pub fn exit(code: u32) -> !` - end the emulator run with a status the test
scripts can read (Arm: semihosting SYS_EXIT; x86_64 QEMU: `isa-debug-exit`
with the `(code << 1) | 1` inversion handled here so the scripts see the
same codes). Gated on the same features; absent otherwise.

## Deliberately not in the processor layer

- `src/irq/` (GIC-400, BCM2836) stays where it is. An interrupt controller is
  a memory-mapped device driver, not instruction state: it is chosen by board
  feature (Pi3's SoC has the BCM2836 controller, every other Arm board here a
  GIC-400), and the Wyse's local APIC + IO/APIC will join it as another
  controller selected by board feature. The arch vector table keeps one call
  into it (`crate::irq::handle()` on every device interrupt), and controller
  drivers keep one call back (`timer::on_irq()` for the timer source,
  `cpu::sevl()` at the end). Moving the GIC under `arch/aarch64` would
  suggest x86 cannot reuse `src/irq` as its dispatch point, which it must.
- `src/power.rs` stays: it is policy (panic reboot loop, watchdog arming)
  plus the Pi's PM block registers. It calls the arch through
  `arch::firmware::{system_reset, system_off}` and `cpu::{irq_disable, wfe}`.
- `src/smp.rs` stays: slots, affinity, LAP accounting and park/hand-off are
  scheduler policy. Its only processor calls are the `cpu` and `timer`
  primitives above plus `arch::start::{snapshot, wake}`.
- Board/SoC drivers (`uart`, `mailbox`, `board`, `sd`, `usb`, ...) call the
  arch layer through the same primitives; they compile out per board feature.

## Known ARM-visible spots in shared code (not moved in this step)

These still name AArch64 encodings or system registers; the x86_64 build must
reconcile them, and they are each handled by a later stage, not by the arch
layer's API:

- `src/task.rs` / `src/shell/app.rs` / `src/shell/faultcode.rs`: decode
  `regs.esr` (EC/DFSC/WnR) and mask `regs.spsr` with the NZCV/SS bits -
  satisfied by the synthesis rules in the `exception` section above.
- `src/task.rs` EC_WFX: an EL0 WFE/WFI trap advances `pc` by 4. x86 has no
  trapping PAUSE; the code path stays unreachable if no such fault is ever
  reported.
- `src/compat.rs` (`hwcap` for 32-bit compat binaries) reads ID_AA64
  registers directly - AArch32-only; a wyse build without a compat ABI should
  `cfg` the module out or return no-compat.
- `src/shell/group.rs` signal frames and `prstatus` use the aarch64 ABI
  layout - a user-ABI question, not a processor-layer one.
- `src/fs/*`, `src/random/chacha.rs` already branch on `target_arch`
  (NEON/CRC paths) and stay as they are.

## Boot file

`src/arch/aarch64/boot.s` (entered at `_start`, EL3/EL2 drop, BSS clear,
stack, `kernel_main`; `_secondary` restoring the `start::snapshot` state) is
internal to the Arm layer; `build.rs` watches it. The x86_64 layer owns its
own entry file and must keep `rerun-if-changed` honest if it adds one (the
Makefile/wyse board step will pass the right link flags at a later stage).
