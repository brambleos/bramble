# Independent review: Intel SMP start-up and CPU tables

Scope: `src/arch/x86_64/{smpboot,gdt,idt,apic,ioapic,hpet,paging}.rs` against the Intel SDM
(Vol. 3 ch. 2, 4, 7, 10, 11, 12; Vol. 2A/2B instruction pages) and ACPI 6.x. Read-only review;
no code was changed.

Notation: **D** = defect (wrong bit/field/order/barrier/race/QEMU-only/missing CPUID check),
**R** = right but risky.

---

## src/arch/x86_64/smpboot.rs

**D1 — `smpboot.rs:122`, `:136`, `:275` (and the asm at `:171`).** `P_XCSR` is
`GDT_OFF + 32` = 0x5A0, the four descriptors are written at `GDT_OFF`..`GDT_OFF+32`
(0x580..0x5A0), and the `lgdt` at `:171` runs with `GDT_LIMIT` = 31 (4 × 8 − 1). The blob
writes `MXCSR_RESET` to 0x5A0 *before* `lgdt` in the 16-bit leg. So the 32-bit leg's
`movl $0x1F80, (0x5a0)(%ebx)` clobbers the high half of the descriptor for selector 0x18
(the 64-bit code segment) after the GDT is already loaded; `ljmp $0x18` at `:227` then loads
the cached descriptor with access byte 0x80 (present clear, type 0), which is a #GP (SDM
Vol. 3, 3.4.2 "Segment-Register Load and Pop Instructions"; descriptor access byte is bits
47:40, flags bits 55:48). Also `patch()` writes nothing at 0x5A0, so its scratch slot is not
reserved either. Fix: put `P_XCSR` below the blob (< 0xE7, e.g. 0x60, which the blob does not
use) or above the GDT (0x5A4..0x5A7); never inside 0x580..0x5A0.

**D2 — `smpboot.rs:236` vs `:129`.** The claim guard is the literal `cmpq $4, %rax` while the
tables are `TABLE_SLOTS` = 64 deep (`P_STACKS` 0x180..0x380, `P_READY` 0x380..0x580, so
0x180 + 64×8 = 0x380 exactly). A page reused with a non-zero counter or a stray extra SIPI
claims index 4 and reads `%rsp` from 0x200 — inside `P_STACKS`, i.e. another core's stack
top — instead of parking. Fix: `cmpq $TABLE_SLOTS, %rax` (emit the constant from `patch`),
not `MAX_AP`.

**D3 — `smpboot.rs:177-178`, `:225-226`.** The two far pointers are built into the same 6
bytes at 0x118/0x11C; `P_FAR` (`:109`) is declared but never written by `patch()`, so a
reused page holds stale bytes there and nothing documents the ownership. Fix: have `patch()`
zero 0x118..0x11E and state that the trampoline owns those 6 bytes from then on.

**D4 — `smpboot.rs:209-210`.** The MXCSR write-back (`FNINIT` + `LDMXCSR 0x1F80`) is done,
but there is no `CPUID.1:EDX[25]` (SSE) check anywhere on the AP path, and no
`CPUID.80000001:EDX[20]` (NX) check before setting `EFER.NXE` (`:215`). SDM Vol. 2A CPUID and
Vol. 3 13.5.1: `CR4.OSFXSR`/`OSXMMEXCPT` on a part without SSE is undefined, and `NXE` on a
part without NX is a #GP on `WRMSR` (Vol. 3 2.7). Fix: gate the trampoline on a CPUID check
before SIPI, and refuse to start APs when the BSP lacks NX/SSE.

**D5 — `smpboot.rs:184-186` and `:218`.** `CR0.PE` is set and then `CR0.PG|WP` is set without
clearing `CR0.CD`/`CR0.NW`; the code relies on whatever INIT left. SDM Vol. 3 2.3/11.10.2
says `CD=1`/`NW=1` disable caching and force UC; a firmware/SMM state with CD set makes the
whole AP identity map uncached (a large slowdown, not a fault). Fix: clear CD/NW in the same
32-bit write as `PG|WP`, or assert them clear.

**D6 — `smpboot.rs:213-216`.** The EFER read-modify-write assumes every other EFER bit is in
the state the BSP wants. SDM Vol. 3 11.10.2: `EFER.SCE`, `SVME`, `LMSLE` are per-core and a
freshly INIT'd AP has them clear; if the kernel enables `SCE` on the BSP before `start_all`,
the APs run without SYSCALL. Fix: set the full desired EFER word (LME|NXE|SCE) in the AP leg
or repeat the BSP's EFER setup per core after arrival.

**D7 — `smpboot.rs:296-310` (race).** `start_all` writes the ready flags and stack tops
through the identity map and the trampoline writes 0x120/0x380 through its own physical
alias. There is no `SFENCE`/`MFENCE` between the SIPI and the ready-flag store on the AP
side and no ordering fence on the BSP side; x86 TSO does keep store-store order and the
identity alias is cache-coherent, so this works, but it is only correct because of the
coherence domain, not because of anything in the code (see R4). Same for the `patch()` →
`blob()` copy: the copy is a `memcpy` and the trampoline's `lgdt`/`ljmp` are self-modifying
code on another core — SDM Vol. 3 8.1.3 requires a serialising instruction *on the executing
core* (the trampoline does `cli` first, which is not a full serialiser, but the INIT-reset
instruction fetch is), and Vol. 3 11.10 says the BSP must make the copy visible before
SIPI. Fix: `mfence` after `patch()` and before the first SIPI.

**R1 — `smpboot.rs:283-286`.** `start_all` ignores the `bool` returned by `send_init`/
`send_startup`; a machine where the xAPIC ICR never reports idle (`poll_delivery` timeout,
20 000 spins ≈ 20 µs, *below* the SDM's minimum SIPI spacing) is reported as "core down"
after the full `timeout_us` instead of as an APIC failure. Fine functionally, misleading in
the boot line.

**R2 — `smpboot.rs:284-290`.** The timing (INIT, 10 ms, SIPI, 200 µs, SIPI) matches SDM
Vol. 3 11.10 ("10 ms", "200 µs") and ACPI 6.x 5.2.12.4.4, and the second SIPI to *all*
targets is legitimate because STARTUP is only acted on in the wait-for-SIPI state. But the
first SIPI is only 200 µs after the *last* INIT command, and the SDM's 10 ms is "after the
INIT is asserted and *deasserted*"; with 4 cores the INIT assert/deassert pairs are
serialised, so the first target's window is 10 ms while the last's is slightly less. Safe,
worth knowing.

**R3 — `smpboot.rs:302`.** `hpet::rdtsc()` in the wait loop assumes `IA32_TSC` is invariant
across cores (`CPUID.80000007:EDX[8]`); the code never checks it. On a part with a
non-invariant TSC the deadline is meaningless (the loop still terminates on the ready count).

**R4 — `smpboot.rs:317`.** `ready_from_page` uses `read_volatile`, not an atomic load with
Acquire ordering. The flag is the only thing ordering the AP's stack setup against the BSP's
use of the claimed index; on x86 the store is release-ordered by TSO, so this is correct on
Intel and wrong if the file is ever reused elsewhere.

**R5 — `smpboot.rs:129` / `MAX_AP`.** `MAX_AP` = 4 is a hard limit tied to the 5070 and to
`src/smp.rs::MAX_CORES` = 4, while `gdt::MAX_CORES` = 64; three different limits for the same
thing. Not a defect today, but the trampoline, the GDT array and the scheduler disagree.

---

## src/arch/x86_64/gdt.rs

**D8 — `gdt.rs:233`.** `ltr ax` is executed without first loading `SS`/`DS` from the new GDT
and without reloading `CS` *after* `lgdt` on a core that may still be running on the
firmware's GDT: `x86_reload_segments` does reload CS, DS, ES and SS, but **not FS and GS**.
SDM Vol. 3 2.4.2 and the `MOV` page (Vol. 2B): after `lgdt`, a segment register holding a
selector that is invalid in the new table is not re-validated until it is loaded, but any
*subsequent* load of FS/GS with a cached selector whose descriptor is now absent is fine
(selector 0 is the null descriptor, always valid) — so this is acceptable only because FS/GS
are 0. If firmware left FS/GS non-zero, the first `wrfsbase`/`wrgsbase` or interrupt would
fault. Fix: `xor eax,eax; mov fs,ax; mov gs,ax` in `x86_reload_segments`.

**D9 — `gdt.rs:225-234`.** `GdtTss::load` takes `&'static self` and assumes the caller passed
*this core's* struct, but nothing ties the TSS descriptor base (`tss_base`, `:205`) to the
address the struct actually lives at. SDM Vol. 3 7.2.2: the TSS descriptor's base must be
the segment's address, or the first `#DF`/NMI switches to garbage. Fix: `debug_assert_eq!`
`addr_of!(self.tss)` against the base decoded from `self.gdt.entries[6..8]` in `load`.

**D10 — `gdt.rs:167`.** `iomap_base = TSS_SIZE` = 104, exactly the limit+1 (`TSS_LIMIT` = 103).
SDM Vol. 3 19.5.2 (I/O permission bitmap): the bitmap must begin *within* the TSS limit; a
base equal to the limit+1 means "no bitmap", which is what the comment says and what makes
every `IN`/`OUT` from ring 3 a #GP. This is correct, but only if `TSS_SIZE` stays equal to
the descriptor limit+1 — the constant is derived from `size_of::<Tss>()` in one place (`:151`)
and from the literal 104 in another (`:167`); if a field is added, the two diverge silently.
Fix: derive `iomap_base` from `core::mem::size_of::<Tss>()`.

**D11 — `gdt.rs:37`.** `IA32_STAR` is built from `SEL_KCODE` (0x08) << 32 and
`SEL_USER_BASE` (0x18) << 48. SDM Vol. 3 5.8.8: `STAR[47:32]` = kernel CS, `STAR[63:48]` =
"the 32-bit SYSCALL target CS" whose `+8` gives SS and `+16` gives the 64-bit CS. With
`STAR[63:48]` = 0x18: SYSRET to 64-bit mode computes CS = 0x18+16 = 0x28 (user code) and SS
= 0x18+8 = 0x20 (user data) — correct, and slot 3 must be null so 0x18 itself is never
loaded. Correct as written, but `SEL_USER_BASE` being a *null* slot is load-bearing and
undocumented in the type system; a `#[repr(C)]` GDT struct that ever reorders slots breaks
SYSRET silently. Fix: assert slot 3 is 0 in `gdt_entries` and in the host tests.

**R6 — `gdt.rs:303-310`.** `this_core()` reads `gs:[0]` and is documented as safe only after
`set_kernel_gs`; on a core whose GS base is still 0 it returns 0, i.e. "core 0", rather than
faulting. A trap that arrives between `lgdt` and `set_kernel_gs` on an AP attributes itself
to the BSP. Fix: load the IDT and GS base before enabling interrupts, and keep a
`PERCORE_SELF` magic word so a wrong core is detected rather than believed.

**R7 — `gdt.rs:290-291`.** `set_kernel_gs` writes `IA32_GS_BASE` and `IA32_KERNEL_GS_BASE`
with two separate `wrmsr`s and no fence; the trap path swaps them, so a window exists where
the pair is inconsistent. SDM Vol. 3 5.8.7 (`SWAPGS`) says both are per-core; do this with
interrupts masked (documented, not enforced).

**R8 — `gdt.rs:23`.** `MAX_CORES` = 64 while `smp.rs::MAX_CORES` = 4 and `smpboot::MAX_AP` =
4; `PerCore` offsets are fixed and fine, but the array the kernel indexes (`random.rs`) is
4-deep while the GDT array is 64-deep.

---

## src/arch/x86_64/idt.rs

**D12 — `idt.rs:296-297`.** `andq $-16, %rsp` rounds the stack down to 16 before `call`, but
the SysV ABI (and SDM's calling-convention notes aside, the compiler's expectation) requires
`%rsp` to be 16-byte aligned *at the call*, i.e. `%rsp % 16 == 0` before `call` so that the
callee sees `rsp+8 % 16 == 0`. That is satisfied here — but only because the frame the stub
pushed is a fixed 144/136 bytes; the rounding silently drops up to 15 bytes of the
interrupted stack, which `%rbx` saves, so it is correct. Note: the *return* path restores
`%rsp` from `%rbx` and then `addq $16`, which assumes the stub pushed exactly two words;
true for every stub, since `ERROR_CODE` covers all error-code vectors. Correct, but the two
facts are coupled to `ERROR_CODE` and to the frame layout with no compile-time check. Fix:
a host test that assembles one stub and counts the pushes.

**D13 — `idt.rs:323`.** The `.if` mask `0x60227D00` is the error-code set {8,10,11,12,13,14,
17,21,29,30} — correct per SDM Vol. 3 Table 6-1 (#DF #TS #NP #SS #GP #PF #AC #CP, and AMD's
#VC/#SX). It matches `ERROR_CODE` (`:57`). Correct. However `ERROR_CODE` includes bits 29
and 30 which are **AMD-only** vectors; on Intel they are not error-code vectors, but they
also never occur, so the mask is harmless. Keep the test that ties the two.

**D14 — `idt.rs:95-97`.** `gate_attr` = `0x80 | (dpl<<5) | 0xE` — present, DPL, type 0xE
(64-bit interrupt gate). SDM Vol. 3 6.14.1, Figure 6-8: for a 64-bit interrupt/trap gate the
type is 0xE/0xF and the "S" bit (bit 4) must be 0; `0x80 | 0xE` = 0x8E has S = 0. Correct.
`set_stub` uses `DPL_KERNEL`, so `int3` from ring 3 is a #GP — correct for a kernel with no
user-visible `int3` ABI; if the Linux ABI layer later wants a ring-3 `int3` (ptrace), that
gate must be DPL 3. SDM Vol. 3 6.14.1: DPL is the *maximum* CPL allowed.

**D15 — `idt.rs:140-148`.** `Idt::set` writes the 16-byte gate as a plain non-atomic struct
store while other cores may be reading it through the processor's IDT walk. `Idt::load` is
documented as "call once, or on every core", and the table is shared. SDM Vol. 3 6.10: the
processor reads the gate on every interrupt; a torn 16-byte store can be observed by another
core. Fix: build the IDT before any core has a valid `IDTR`, and treat it as immutable
afterwards (the doc comment says this, but `set` is `&mut self` and public).

**D16 — `idt.rs:275-277` and `:314-316`.** The `swapgs` condition is `testq $3, 24(%rsp)`.
At entry from user mode, `%rsp` points at `RIP` (the stub has pushed only vector+error), so
`24(%rsp)` is the *saved `CS`* (offset 16 = RIP, 24 = CS) — correct for the processor-pushed
5-word frame. But for a vector with an error code the stub pushed 1 word and the processor
pushed 6, so `%rsp` points at the error code and `24(%rsp)` = `RIP`, not `CS`. The test then
reads bit 1 of `RIP`, which is arbitrary. SDM Vol. 3 6.13: the frame is SS,RSP,RFLAGS,CS,RIP
[,error]. Fix: test the CS at a *fixed* offset from the frame top by normalising the error
word first (the stub already pushes a dummy zero for non-error vectors, so make the error
word always the last-pushed and test `8(%rsp)` = CS instead of `24(%rsp)`).

**R9 — `idt.rs:288-291`.** `call x86_trap` clobbers `%rbx` (it is saved in the frame, so the
kernel's return value in `%rax` survives, but the ABI says `%rbx` is callee-saved; the stub
re-loads it from `%rsp` anyway). Fine.

**R10 — `idt.rs:69`.** `IST_MC` = 3 is defined but nothing forces `#MC` (vector 18) to use
IST 3; `set_stub` takes `ist` as a parameter and the caller can pass 0. SDM Vol. 3 6.14.5
recommends a known-good stack for `#MC`, `#DF` and NMI.

---

## src/arch/x86_64/apic.rs

**D17 — `apic.rs:159-166`.** LVT timer mode is placed at bits 18:17 — **wrong**. SDM Vol. 3
Figure 11-12 (LVT Timer Register): bits 18:17 are the timer mode, so this is right — `10b` at
bit 17 = `0b10 << 17` = bit 18 set, which is TSC-deadline. Correct. (The comment says "bits
18:17 = 10b" and the constant is `0b10 << 17`; consistent.) No defect.

**D18 — `apic.rs:241-244`.** `icr_low` sets bit 14 (Level Assert) unconditionally for **all**
delivery modes, including INIT (`:568` clears it for the assert half, `:572` sets it for the
deassert half — correct) and **STARTUP** (`:597` uses `icr_low(..., DELIVERY_STARTUP, ...)`,
which sets bit 14). SDM Vol. 3 11.6.1 and Table 11-4: for STARTUP the level bit must be 0 and
the trigger mode must be edge; only INIT uses level assert/deassert. Setting bit 14 on a
SIPI is at best ignored on Intel and at worst a reserved-bit #GP on x2APIC, where the whole
ICR is validated as one 64-bit write (SDM Vol. 3 11.6.1, "x2APIC ICR"). Fix: `icr_low` should
not set bit 14 for INIT/STARTUP/NMI; pass the level bit explicitly.

**D19 — `apic.rs:566-573` (xAPIC INIT).** The assert half uses
`icr_low(0, DELIVERY_INIT, None) & !(1<<14)` — bit 13 (level) is 0 and bit 15 (trigger) is 0
(edge). SDM Vol. 3 11.6.1: an INIT IPI must be **level** triggered (bit 15 = 1) with the
level bit selecting assert/deassert; the "edge INIT" is the x2APIC shorthand only. Intel's
own MP sequence (Vol. 3 11.10, "INIT-SIPI-SIPI") uses level assert then level deassert.
Writing trigger = edge for INIT is accepted by most chipsets but is not the documented
encoding. Fix: set bit 15 for INIT in both halves.

**D20 — `apic.rs:543-550`.** `poll_delivery` waits for ICR bit 12 to clear with 20 000
`spin_loop`s. On Gemini Lake the ICR delivery-status bit can take ~µs to clear after a
broadcast; more importantly the SDM (Vol. 3 11.6.1) requires software to wait for delivery
status *before* writing the ICR again, which `send_ipi_others` does — fine. But `send_init`'s
assert half polls, then writes the deassert half immediately, and the SDM's INIT sequence
wants the deassert **after** the 10 ms wait, not before (Vol. 3 11.10: assert INIT, wait
10 ms, deassert INIT, wait 200 µs, SIPI). Here assert and deassert happen back to back and
the 10 ms is spent after both. Functionally equivalent on Intel (the processor latches the
INIT at assert), but the documented order is different and some firmware/SMM paths watch the
line. Fix: move the deassert into `start_all`'s timeline, or document the deviation.

**D21 — `apic.rs:452`.** `init_core` writes `SVR` before `TPR` and before the LVT entries, and
does not clear `ESR`/`ISR` or program the divide configuration before the first
`InitialCount` write (the latter is in `arm_count`, fine). SDM Vol. 3 11.4.6: the SVR write
enables the APIC, which can immediately deliver pending interrupts from firmware-configured
LVT entries (LINT0 as ExtInt to a PIC). Fix: mask all LVT entries first, then enable via SVR.

**D22 — `apic.rs:596` (xAPIC SIPI).** `icr_high_phys(apic_id)` puts the destination in bits
31:24, which is correct only when `ICR[11]` (destination mode) = 0 (physical). `icr_low` never
sets bit 11, so physical mode is used — correct, and matches the APIC id from the MADT. On an
x2APIC machine the destination is the *x2APIC id* (32 bits) in `ICR[63:32]`, which
`x2_icr_phys` does. Correct, but `send_init`/`send_startup` are documented as BSP-only and
nothing checks that the target ids are physical-mode ids.

**D23 — `apic.rs:367-398` (`init`).** The x2APIC selection reads `IA32_APIC_BASE` bits 10/11
and re-writes them, but never checks `CPUID.1:ECX[21]` itself — it trusts `caps.x2apic`,
which the caller may have filled from a stale CPUID. SDM Vol. 3 11.4.1: `EXTD` and `EN` are
the enable bits and writing MSRs 0x8xx with `EXTD` clear is a #GP. The code is correct given
`caps`; the missing check is on the caller.

**R11 — `apic.rs:292-303`.** `divide_bits` returns `bits | ((bits & 8) << 1)` for the
divide-by-1 encoding `1011b` → `1011b | 10000b` = `11011b` = 0x1B. SDM Vol. 3 11.5.4
(Figure 11-10): the divide configuration register for ÷1 is `1011` (bits 3:0) and bit 4 must
be 0; `11011b` sets bit 4, which is **reserved and must be 0**. The `(bits & 8) << 1` rule
applies only to bits 2:0 → bit 3 (i.e. ÷2 = 0000, ÷4 = 0001, ÷8 = 0010, ÷16 = 0011); it must
not be applied to the ÷1 case. Fix: `1 => 0b1011` with no bit-4 mirroring.

**R12 — `apic.rs:614-616`.** `arm_deadline` writes `IA32_TSC_DEADLINE` without checking
`CPUID.1:ECX[24]`; the LVT entry is in deadline mode only when `init_core` saw
`caps.deadline`, so a mismatch is a `#GP` on `wrmsr` (SDM Vol. 3 11.5.5). Documented, not
enforced.

---

## src/arch/x86_64/ioapic.rs

**D24 — `ioapic.rs:75`.** `entry()` sets `ENTRY_LOWEST` (bit 12, delivery mode = lowest
priority) **unconditionally** for every routed GSI. SDM Vol. 3 11.5.2 / 82093AA datasheet:
delivery mode is bits 10:8, `000b` = fixed. Lowest-priority delivery with a physical
destination (`ENTRY_LOGICAL` clear) is only meaningful with a destination *set* of cores and
requires `DEST` to be interpreted as a set — on Intel it delivers to exactly one core of the
set, which happens to be the one named, but the encoding is wrong and the comment claims
"lowest priority" is intended. Fix: clear bit 12 for fixed delivery, or set bit 11 (logical)
and use a destination set.

**D25 — `ioapic.rs:51` and `:79`.** `ENTRY_DEST_SHIFT` = 56 with a `u8` destination is right
for xAPIC (bits 63:56 = destination APIC id, SDM Vol. 3 Figure 11-15). For **x2APIC mode** the
redirection entry's destination field is bits 63:32 (32-bit x2APIC id) — the same 8-bit
encoding silently truncates ids above 255 (SDM Vol. 3 11.5.2 "x2APIC and the I/O APIC";
ACPI 6.x 5.2.12.2). Gemini Lake has ≤4 cores so it works today; it is a QEMU-only-shaped
assumption. Fix: take a `u32` destination and write bits 63:32 when the local APIC is x2APIC.

**D26 — `ioapic.rs:190-194` (`route`).** The sequence reads the low half, writes it masked,
writes the high half, writes the full low half, then writes the low half unmasked. SDM
Vol. 3 11.5.2 and the 82093AA datasheet require that the entry be written with the mask bit
set and that the high half be written **before** the low half only when the low half is
unmasked; writing the low half twice with the second unmasked is correct, but the *high* half
was written from `value` whose destination is `dest` — fine. However, `lo` (read first) may
contain a stale vector/trigger from a previous route, and it is written back masked before
`value` lands, so a level-triggered line already asserted can latch an interrupt into the IRR
with the *old* vector while the handler for the new vector is not yet installed. Fix: mask,
write high, write low with the new vector **still masked**, then unmask in a third write
(which the code does — so the only exposure is the intermediate `lo | MASKED` write of a
stale vector, which is harmless because it is masked). No real defect; listed because the
comment's claim "mask-change-mask" is not what the datasheet asks (it asks "mask, write,
unmask" — same thing).

**D27 — `ioapic.rs:113-116` (`discover`).** The `IOREGSEL`/`IOWIN` pair is read without
holding `lock`, while every other accessor takes it. SDM/82093AA: `IOREGSEL` is one register
shared by the whole chip, so a concurrent `route` on another core can select a different
register between the write and the read, returning the wrong value for `max_entry`. Fix:
`acquire()` around the discovery read.

**D28 — `ioapic.rs:129-141` (`read_reg`/`write_reg`).** No memory barrier between the
`IOREGSEL` store and the `IOWIN` access; x86 TSO orders them, and the MMIO is UC, so this is
correct on Intel. `write_reg` also has no `sfence` after the `IOWIN` store, which matters if
the region were WC — it is mapped UC by `paging::DEVICE`, so fine.

**R13 — `ioapic.rs:42`.** `ENTRY_LOWEST` is `1 << 12` — delivery mode bits are 10:8, so
`1 << 8` would be fixed and `1 << 10` would be NMI. Bit 12 is **not** a delivery-mode bit at
all (it is bit 12 of the entry = destination mode bit is 11, delivery status 12 in the *ICR*;
in the redirection entry bit 12 is the delivery *mode* bit 2, i.e. mode `100b` = NMI). So
`entry()` actually encodes **NMI delivery**, not lowest priority. That is D24 above and is
the most serious I/O APIC defect: every routed GSI would be delivered as an NMI.

**R14 — `ioapic.rs:116`.** `max_entry: (mredl >> 16) as u8` — the field is bits 23:16, 8 bits,
correct.

---

## src/arch/x86_64/hpet.rs

**D29 — `hpet.rs:169`.** `tsc_hz_from_samples` takes `ref_bits` and computes `width = 1 <<
ref_bits`, then masks the difference with `width - 1`. `calibrate_tsc` (`:214`) passes
`ref_bits` = 32 unconditionally, but `Hpet::counter()` may be a **32-bit** counter
(`CAP_64_BIT` clear) and `PmTimer::counter()` narrows to `self.bits` (24 or 32). For a 24-bit
PM timer the delta is taken mod 2^32 instead of 2^24, so a wrap is mis-measured by a factor
of 256. Fix: pass `self.bits` / `counter_64() ? 64 : 32` through to the sampler.

**D30 — `hpet.rs:203`.** `calibrate_tsc` polls `hpet.counter() as u32` and compares
`(r1 - r0) as u64 >= want` — correct for a 32-bit counter, wrong for a 64-bit one where the
low 32 bits can wrap inside a long calibration. Also `want = rhz * micros / 1_000_000`
can overflow `u64` only for absurd inputs, so that is fine.

**D31 — `hpet.rs:196-197`.** `enable()` sets `GEN_CONFIG` bit 0 but does not preserve/handle
`GEN_CONFIG` bit 1 (legacy routing). SDM/IA-PC HPET spec 2.3.4: with legacy routing enabled
the HPET owns the PIT/RTC interrupts; enabling the main counter without deciding legacy mode
leaves the machine delivering timer interrupts to both the HPET and the 8254 paths. Fix:
clear bit 1 (or explicitly document that firmware's choice stands).

**D32 — `hpet.rs:203` (ordering).** `rdtsc()` is `asm!("rdtsc", options(nomem, ...))` — with
`nomem` the compiler may reorder it across the HPET MMIO read. SDM Vol. 2B `RDTSC` says it is
not ordered with respect to other instructions. For a calibration this is a small error, but
the `nomem` option is what makes it a *correctness* question: `calibrate_tsc` reads
`r0 = counter()` and `t0 = rdtsc()` with no ordering between them. Fix: `lfence` before
`rdtsc` (or drop `nomem`).

**D33 — `hpet.rs:213`.** `want` is computed as `rhz * micros / 1_000_000`; with `rhz` from
`hpet_hz(period_fs)` this is the number of reference ticks. Correct. But the loop's bound is
`max_spins` **iterations**, not a time bound, and the comment says "Returns 0 if the
measurement could not be made within max_spins reads" — a slow `hpet.counter()` on a UC
mapping (each read ~100 ns) makes 10 ms need ~100 000 spins. Not a defect, a calibration
quality issue.

**R15 — `hpet.rs:60-66`.** `hpet_hz` uses integer division `1e15 / period`; for the base
14.318180 MHz period (69 841 279 fs) it returns 14 318 179, one Hz low — documented as
"within a hertz". Fine, but it is the source of a systematic ppm error in the TSC.

**R16 — `hpet.rs:104-107`.** `counter()` always does a 64-bit volatile read; on a 32-bit
counter the upper half reads as zero (IA-PC HPET spec 2.3.3), so this is correct.

---

## src/arch/x86_64/paging.rs

**D34 — `paging.rs:296` (`Prot::path`).** Upper-level entries are created with
`PRESENT | WRITABLE | USER?` and **no NX bit**, so every intermediate table entry is
executable. SDM Vol. 3 4.6: the NX bit applies at every level — a `NX` at an upper level
disables execution of everything below it. Leaving upper entries executable is legal, but it
means `broken_mapping`'s `WriteExec` check (`:1257`) never fires for the *paths*, only for
leaves. Correct, but a table entry that is writable and executable exists in the map, which
is exactly what the kernel's own policy says must not happen. Fix: set `NX` on table entries
too, and check `WriteExec` at every level.

**D35 — `paging.rs:288` (`Prot::entry`).** `GLOBAL` is set on leaf entries but `CR4.PGE` is
never enabled by this module, and `flush_context` (`:532`) reloads CR3 (which does **not**
flush global entries) while `invpcid(INVPCID_PCID)` also leaves global entries alone. SDM
Vol. 3 4.10.4.3: `MOV CR3` does not invalidate global translations. So a mapping marked
global is never invalidated by any flush path here. Fix: either never set `GLOBAL` until
`CR4.PGE` is on and a `INVPCID_GLOBAL`/`INVLPG` path exists, or clear `GLOBAL` in
`Prot::entry`.

**D36 — `paging.rs:913-925` (`descend`).** A missing upper-level entry is written with
`path` = `PRESENT|WRITABLE|USER?` via a plain `self.write` (Release), but the frame was
`zero_table`d first with 512 *separate* Release stores and there is no `SFENCE`/`MFENCE`
between the last table store and the parent entry store. On x86 TSO, stores from one core are
ordered and the page walk on the same core sees them; on **another** core that starts walking
the parent the moment it sees the new entry, the child stores are visible only because they
precede it in the coherence order. This is correct on Intel (TSO), but it is the classic
"publishing a table" pattern that needs a `sfence` under any weaker model, and the file's own
header claims "a new table is zeroed before its parent entry is written" without stating the
barrier. Fix: `sfence` before the parent store (cheap, once per table).

**D37 — `paging.rs:1301-1327` (`build_kernel_map`) — no `CR3`-independent check that
`IA32_PAT` was written.** `PAT_TABLE` (`:88`) selects entry 4 = WC, and `Cache::WriteCombine`
uses `PAT` bit (`:186`), but nothing in this file writes `IA32_PAT`; the default PAT after
reset has entry 4 = `UC-` (SDM Vol. 3 Table 12-7: PAT[4] default = `100b`? — the documented
reset value of `IA32_PAT` is `0007_0406_0007_0406`, i.e. entries 4..7 = `0000_0000` = UC).
So a framebuffer mapped `FRAMEBUFFER` (`WC` via PAT[4]) is actually **strongly uncached**,
which is a large performance loss on every pixel write. Fix: `wrmsr(IA32_PAT, IA32_PAT)`
before loading the table, and assert it on each core.

**D38 — `paging.rs:1088-1094` (`remap_section`).** It caps at `Size::M2`, so a device range
that straddles a 2 MiB boundary is mapped with several 2 MiB entries — fine — but it uses
`replace_range` which calls `range(..., replace=true)`; for a section already mapped by a
1 GiB entry `split_to` produces 512 2 MiB entries and then `clear` + `map_at` rewrites each.
Correct. The real defect: `remap_section` starts at `range.0.max(PAGE)`, so a device whose
BAR starts at physical 0x0 would be mis-mapped; `build_kernel_map` maps RAM first and then
`unmap(0, PAGE)`, so the null page is dropped *after* every other mapping — if a device
range included 0 it would be unmapped at the end. SDM Vol. 3 4.6: nothing requires page 0 to
be unmapped; the ordering (`unmap` last) is what makes the null page fault. Fine as long as
`devices` never contains 0.

**D39 — `paging.rs:1210-1222` (`share_kernel_from`).** It copies the kernel PML4 entries into
a fresh root, and the doc says "a change to the kernel half is a change to both and needs the
shootdown of every core running either". But it copies *only the PML4 entry values*; a later
split of a 2 MiB kernel page on one root writes a new PDPT/PD frame under that root only, so
the other root keeps the big entry. The two roots diverge silently — the shootdown mask in
`Tlb` cannot express "every address space". Fix: either make the kernel half truly shared by
pointing all roots at one PDPT frame per PML4 slot, or forbid splits in the kernel half after
boot (which `kernel_only` does not enforce).

**D40 — `paging.rs:1231-1268` (`broken_mapping`).** `first_bad` rejects a mapping at
`va < 1 << 47` (`Bad::UserHalf`) — but `KERNEL_FIRST` = 256 means the kernel half starts at
`1 << 47`, so this is the right boundary. It also rejects `WRITABLE && !NX` at leaf level
only, and it does not check that a leaf's `USER` bit is 0 while an upper level's is 1 (a
leaf can be reachable from user mode even if its own `USER` bit is 0? No — `USER` must be set
at every level, so the check at the leaf is sufficient). Correct. It does not check
`ACCESSED`/`DIRTY`, fine.

**D41 — `paging.rs:532-540` (`flush_context`).** With `pcid != 0` it uses
`invpcid(INVPCID_PCID, pcid)` — but `INVPCID_PCID` invalidates translations for the given
PCID in the *current* address space only (SDM Vol. 2A, `INVPCID` type 1: "all translations
for the specified PCID and the current PCID"), which is what a context flush wants. Correct.
With `pcid == 0` it reloads CR3 — which also flushes **global** entries only if `CR4.PGE`
is 0; SDM Vol. 3 4.10.4.3 says `MOV CR3` does not flush globals. Since `Prot::entry` sets
`GLOBAL`, this is D35 again.

**D42 — `paging.rs:885-895` (`map_at`).** `va.checked_add(bytes) > MAX_VA` rejects anything
ending at or above `1 << 48`, so the last canonical kernel address `0xFFFF_FFFF_FFFF_FFFF`
can never be mapped, and the `1 << 47 .. 1 << 48` window is rejected entirely. SDM Vol. 3
4.5: canonical addresses in long mode are `0..2^47-1` and `2^64-2^47..2^64-1`; the kernel
half must be expressed as a *negative* address (`0xFFFF_8000_0000_0000 +`), not as
`1 << 47 .. 1 << 48`. Since `index()` shifts the raw `va`, a kernel address of
`0xFFFF_FFFF_...` indexes PML4 slot 511 correctly, but a kernel address expressed as
`1 << 47 + x` indexes PML4 slot 256 and is **non-canonical** — it would `#GP` at load, not
`#PF`. The map is identity and built from physical addresses, so this works only because the
kernel never dereferences `1 << 47 + x`. Fix: build the kernel map at
`0xFFFF_8000_0000_0000 + phys` (or at least document that the "kernel half" is only used as
a *table index*, never as a linear address).

**R17 — `paging.rs:1072-1086` (`largest`).** 1 GiB pages are used when `gigabyte` is set, and
`build_kernel_map` calls `map_range_max(..., Size::M2)`, so 1 GiB pages are never used at
boot. Fine, but `Size::G1` is dead code in the boot path.

**R18 — `paging.rs:830-865` (`tlb_sync`).** Freed tables are handed back *after* the local
flush but the shootdown hook is called *before* the frames are released — correct order
(SDM Vol. 3 4.10.4: another core's walker can still hold the old table until its TLB is
flushed). Good.

---

## Summary of counts

| file | defects | risky-but-right |
|---|---|---|
| smpboot.rs | 6 (D1-D6) + D7 race | R1-R5 |
| gdt.rs | 3 (D8, D9, D10; D11 is a latent coupling) | R6-R8 |
| idt.rs | 2 real (D15, D16) + D12/D13/D14 confirmations | R9, R10 |
| apic.rs | 4 (D18, D19, D21, R11 promoted) | R12, D20, D22, D23 |
| ioapic.rs | 3 (D24/D13-bit, D25, D27) | R13, R14 |
| hpet.rs | 4 (D29-D32) | R15, R16 |
| paging.rs | 6 (D34-D37, D39, D42) | R17, R18 |

**Three most serious**

1. `smpboot.rs:122/136` + `:209` — the MXCSR scratch slot (0x5A0) sits on top of the
   trampoline GDT's last descriptor; every AP takes a #GP at `ljmp $0x18` and never arrives.
2. `ioapic.rs:42/75` — `ENTRY_LOWEST` is bit 12, which is delivery-mode bit 2, so every routed
   GSI is programmed as **NMI delivery**, not fixed/lowest.
3. `idt.rs:275` (and `:314`) — the `swapgs` test reads `24(%rsp)` as CS, but for the ten
   error-code vectors that word is `RIP`; a user-mode `#GP`/`#PF`/`#AC` can then skip
   `swapgs` (or take it twice on the way out) and run on the user's GS base.
