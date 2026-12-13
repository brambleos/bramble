# Verdicts on `docs/review-x86-smp.md`

Checked read-only against `src/arch/x86_64/{smpboot,gdt,idt,apic,ioapic,hpet,paging}.rs`, the
host suites in `tools/{x86,x86apic,x86trap,x86paging}-host`, Intel SDM Vol. 3A ch. 9/10/11/12
(reset and INIT state, APIC, paging, PAT), the 82093AA I/O APIC datasheet and the IA-PC HPET
spec 1.0a. Row order follows the review. `[given]` = settled by the orchestrator, recorded
unchanged.

**Scope note that changes the urgency of every row:** none of this code runs yet.
`src/arch/x86_64/mod.rs` declares `gdt`, `idt`, `paging` but not `apic`, `ioapic`, `hpet`,
`smpboot` — those four are compiled only into `tools/x86apic-host` (by `#[path]`). Nothing in
`src/` calls `build_kernel_map`, `GdtTss::load`, `Idt::set_stub`, `apic::init`,
`smpboot::start_all` or `hpet::calibrate_tsc`; `entry_main` (`src/arch/x86_64/entry.rs:104`)
prints "waiting for stage 1 … halting". So no row below can be observed on the 5070 or in
QEMU today. The CONFIRMED rows are defects in the code as written, due the moment step 4/8/9
wires them; they are not live regressions.

Spec points the review got wrong, all checked in the SDM text:

- **CR0 after INIT is `60000010H`** — Vol. 3A §9.1.1, Table 9-1 ("IA-32 and Intel 64 Processor
  States Following Power-up, Reset, or INIT"): CR0 is `60000010H` in the Power-up, Reset **and
  INIT** columns; Figure 9-1 labels bits 29/30 "Caching disabled: 1 / Not write-through
  disabled: 1". So the AP really does start with `CD|NW` set (this is D5).
- **ICR bit 15 (Trigger Mode) is ignored for INIT** — Vol. 3A §10.11, ICR-low field
  descriptions: *"Level: For the INIT level de-assert delivery mode this flag must be set to 0;
  for all other delivery modes it must be set to 1"*, *"Trigger Mode: … It is ignored for all
  other delivery modes. (This flag has no meaning in Pentium 4 and Intel Xeon processors, and
  will always be issued as a 0.)"*. So D19's "must set bit 15 for INIT" is not the documented
  rule, and on Gemini Lake both bits 14/15 are don't-care to the hardware.
- **HPET `Gen_Cfg[1]` (`LEG_RT_CNF`) replaces, it does not duplicate** — IA-PC HPET spec 1.0a
  §1.1.1/§2.3.4: with the bit set, comparator 0/1 outputs take over the 8254/RTC IRQs. There is
  no "interrupts delivered on both the HPET and the 8254 paths" state (D31).
- **IA32_PAT reset value is `0007_0406_0007_0406`** — Vol. 3A §12.1.2/Table 12-2, i.e. PAT[4] =
  WB, so the un-programmed MSR turns `Prot::FRAMEBUFFER`'s requested WC into WB (D37, given).

## Verdicts

| D# | file:line | verdict | one-line reason | minimal fix |
|---|---|---|---|---|
| D1 | smpboot.rs:122,199 | REJECTED [given] | `GDT_LIMIT`=31, so the blob GDT is 0x580..0x59F and `P_XCSR`=0x5A0 is one past it; `patch` requires `len >= P_XCSR+4` and the test pins the layout (tools/x86apic-host/src/tests.rs:259,411). | none |
| D2 | smpboot.rs:236 | REJECTED | Guard `cmpq $4` is *below* the 64-deep tables (`TABLE_SLOTS`=64, smpboot.rs:129), so index ≥ 4 takes `jae .Ldead` and parks — it never reads 0x200 (index 4 would be 0x1A0 anyway); the literal is `TRAMP_MAX`, tied by test at tools/x86apic-host/src/tests.rs:254-255,381. | none |
| D3 | smpboot.rs:109,183-186 | REJECTED | The blob writes 0x118/0x1C itself in both legs before every `ljmp`, and the constant's own doc says "written by the code itself" — the ownership the review asks to be documented is documented. | none |
| D4 | smpboot.rs:193-196,215 | CONFIRMED-MINOR | No CPUID gate on SSE/NX on the AP leg, but the target (Gemini Lake) has both and a kernel that is hard-float and uses NX cannot run at all without them, so no reachable part faults. | In the caller: check `CPUID.1:EDX[25]`/`.NX` (leaf 0x80000001:EDX[20]) once on the BSP before `start_all` and refuse to start APs without them. |
| D5 | smpboot.rs:181-183,197-199,217-218 | **CONFIRMED** | INIT leaves CR0=`60000010H` (SDM Vol. 3A §9.1.1 Table 9-1), and the two CR0 writes only OR bits, so the AP turns paging on with `CD=1,NW=1` → every AP reference is forced UC: kernel RAM, code and the "WC" framebuffer, on 3 of 4 cores. | Widen the existing mask at smpboot.rs:199 from `0xFFFFFFFB` to `0x9FFFFFFB` (clears EM **and** CD/NW in the same write, size unchanged), rename `CR0_AP_EM_OFF` accordingly, and update tools/x86apic-host/src/tests.rs:263,404 which read the constant. |
| D6 | smpboot.rs:213-216 | CONFIRMED-MINOR | The EFER read-modify-write does start from 0 on a fresh AP, so per-core bits the BSP may later set (SCE) are lost — but nothing anywhere writes `IA32_EFER` or `IA32_STAR` on the BSP today (`syscall` is not implemented), so nothing is missing today. | Have the AP leg write the full desired EFER word, or (better) repeat the BSP's per-core MSR setup in the secondary entry so EFER/STAR/TSC_AUX come from one function. |
| D7 | smpboot.rs:296-310,333-347 | CONFIRMED-MINOR | The review's own text says it works: TSO plus a coherent identity alias orders the stores, and the AP's first fetch is post-INIT (a serialising event) and ≥10 ms later; the missing `mfence` is hygiene, not a live hole. | `core::sync::atomic::fence(Ordering::SeqCst)` (or `mfence`) in `start_all` after the blob/`patch` writes and before the first `send_init`. |
| D8 | gdt.rs:264-275 | CONFIRMED-MINOR | `x86_reload_segments` reloads CS/DS/ES/SS only, so the header claim "FS and GS are loaded with 0 selectors" (gdt.rs:16) and `set_kernel_gs`'s safety precondition (gdt.rs:285) are unenforced — harmless today because nothing loads FS/GS, bases come from the MSRs, and `CR4.FSGSBASE` is never set (cr.rs:76, no writer). | Add `xor eax,eax; mov fs,ax; mov gs,ax` to `x86_reload_segments` (gdt.rs:273, before `ret`). |
| D9 | gdt.rs:205-210,225-234 | CONFIRMED-MINOR | `load` derives the GDT base from `addr_of!(self.gdt.entries)` but never checks the TSS descriptor's base against `addr_of!(self.tss)`, so a caller passing the wrong `tss_base` to `GdtTss::new` yields a live TSS pointing at a neighbour's struct; no caller exists yet, and the test (tools/x86trap-host/src/tests.rs:117) only checks the descriptor echoes its argument. | In `GdtTss::load`: `debug_assert_eq!(addr_of!(self.tss) as u64, decode_base(self.gdt.entries[6], self.gdt.entries[7]))` (decode = the inverse of `tss_desc`). |
| D10 | gdt.rs:99,167 | REJECTED | `iomap_base = TSS_SIZE` = `TSS_LIMIT+1` is the documented "no bitmap" encoding (SDM Vol. 3A §10.5.2, 82093AA-style I/O-permission rule) and the divergence the review fears is already asserted: `size_of::<Tss>() == 104`, `TSS_SIZE == 104`, `offset_of!(iomap_base) == 102`, bytes 102:104 == `TSS_SIZE` (tools/x86trap-host/src/tests.rs:48-49,57,72). A field added to `Tss` breaks the suite at line 48. | none |
| D11 | gdt.rs:37 | REJECTED | Correct as the review says, and the "load-bearing null slot" is already asserted: `gdt_entries([0,0])[3] == 0` (tools/x86trap-host/src/tests.rs:21) and STAR's `+8`/`+16` landing on DPL-3 user data/code (tests.rs:29-42). | none |
| D12 | idt.rs:296-297,318 | REJECTED | Frame size, push/pop order, the `andq $-16`/`call` alignment, `movq %rbx,%rsp` + `addq $16` coupling and the 246 dummy pushes are all asserted by the host suite (tools/x86trap-host/src/tests.rs:273-296,319). | none |
| D13 | idt.rs:57,323 | REJECTED | The review concludes "correct"; the `.if` mask and `ERROR_CODE` are tied by test (tools/x86trap-host/src/tests.rs:306) and vectors 29/30 are reserved-on-Intel, so pushing a dummy for them costs nothing. | none |
| D14 | idt.rs:95-97,146 | REJECTED | Gate type/DPL are right per Vol. 3A §6.14.1 (S=0, type 0xE) and the review itself calls it correct; the ring-3 `int3` need is a future decision for the Linux ABI layer (`src/arch/x86_64/linux_abi.rs` is not compiled in either), not a defect now. | When ptrace/`int3` ABI lands: `set(3, …, DPL_USER)` for vector 3 only. |
| D15 | idt.rs:140-148 | CONFIRMED-MINOR | `set` is a public `&mut self` 16-byte struct store (two independent 8-byte stores) on the one table every core walks; nothing calls it after `load` today because nothing calls `load` at all. | Rename to `set_gate` on a builder, or gate it: keep `set` pub but add `Idt::bake()`/make `load` consume the table, and document "no `set` once any core has an IDTR". |
| D16 | idt.rs:275,314 | REJECTED [given] | `STUB` pushes a dummy 0 for every vector without a CPU error code, so 24(%rsp) is CS for all 256 vectors. | none |
| D17 | apic.rs:159-166 | REJECTED | The review states "No defect"; the mode field position is asserted at tools/x86apic-host/src/tests.rs:83-88. | none |
| D18 | apic.rs:241-244,597 | REJECTED [given] | SDM Vol. 3A §10.11: Level must be 0 only for INIT level de-assert, 1 for every other delivery mode — so bit 14 on a SIPI is required, not forbidden. | none |
| D19 | apic.rs:566-573 | REJECTED | "INIT must be level triggered (bit 15)" is not the documented rule: Vol. 3A §10.11 says Trigger Mode "is ignored for all other delivery modes" and "has no meaning in Pentium 4 and Intel Xeon processors". (The inverted *comments* are a real but cosmetic problem — see NEW-1.) | none (see NEW-1) |
| D20 | apic.rs:566-573 + smpboot.rs:337-341 | REJECTED | The two writes are de-assert (Level=0) then assert (Level=1), so the premise "assert and deassert back to back, 10 ms after both" misreads which write is which; the INIT pulse is generated by the local APIC on modern parts (same SDM note) and the 10 ms still precedes both SIPIs. | none (see NEW-1) |
| D21 | apic.rs:450-463 | CONFIRMED-MINOR | `SVR` enable is the first write, before any LVT is masked, and the thermal LVT (0x837) is never masked and `ESR` never cleared — with `IF`=0 across init (as the callers must have it) no firmware-configured LINT/timer entry can be delivered in the gap. | In `init_core`, before the `SVR` write: mask `LvtTimer`, `LvtLint0/1`, `LvtError`, `LvtThermal` (add the constant) and write `ESR`=0; then enable. |
| D22 | apic.rs:596 | REJECTED | The review's own conclusion is "Correct"; physical-mode destination is what `icr_low` leaves selected (bit 11 never set), asserted at tools/x86apic-host/src/tests.rs:57-58. | none |
| D23 | apic.rs:367-398 | REJECTED | `init` does not trust `caps` on its own — it reads `IA32_APIC_BASE` and requires `EXTD` **and** `EN` before touching any 0x8xx MSR, falling back to xAPIC otherwise, which is exactly the #GP guard the review asks for. | none |
| R11 | apic.rs:292-304 | **CONFIRMED** [given] | `Some(bits \| ((bits & 8) << 1))` mirrors bit 3 into bit 4, and only ÷1 (`1011b`) has bit 3 set, so ÷1 is written as `0b11011`; the Divide Configuration Register's divide field is bits 3:0 with 31:4 reserved (SDM Vol. 3A §10.5.4, Figure 10-10), and an x2APIC WRMSR with a reserved bit set raises #GP. The review listed it under "risky"; it is a defect. | Delete the mirroring: `Some(bits)` — every other encoding is ≤ `0110b`, so bit 4 stays 0 for them anyway. Only tools/x86apic-host/src/tests.rs:107 needs changing; the loop at 112-117 still passes, because bit 3 is 0 for ÷2…÷128. |
| D24 / R13 | ioapic.rs:42,75 | **CONFIRMED** [given, misdescribed] | Delivery mode is bits **10:8** (82093AA ch. 3, Redirection Table Entries; SDM Vol. 3A §10.5 restates it), so `1 << 12` is not a delivery-mode bit at all — bit 12 of a redirection entry is the read-only Delivery-Status/Remote-IRR bit, the write is dropped, and every routed GSI goes out as Fixed (000) as though the constant were absent. The name and comment are wrong, the review's "delivered as NMI" is wrong, and the host test asserts the wrong bit. | Delete `ENTRY_LOWEST`, encode nothing for Fixed with `ENTRY_LOGICAL` clear, fix the comment at ioapic.rs:41 and the `entry()` doc, and change tools/x86apic-host/src/tests.rs:167-170 to assert bits 10:8 == 0 and bit 11 == 0. |
| D25 | ioapic.rs:51,73-79 | CONFIRMED-MINOR | A `u8` destination in bits 63:56 reaches only 8-bit xAPIC ids (ids >255 need interrupt remapping, and the entry has no 32-bit destination field in an 82093AA-compatible chip); on a 4-core Gemini Lake every id is 0..3, so nothing is wrong today — the comment at ioapic.rs:52 already flags the x2APIC caveat. | Take `dest: u32` and, when the LAPIC is x2APIC and remapping is absent, refuse ids >255 explicitly rather than truncating. |
| D26 | ioapic.rs:181-196 | REJECTED | The review concludes "No real defect": the sequence is mask → high → low(masked) → low(unmasked), which is the datasheet's mask-write-unmask rule; the stale masked `lo` write cannot latch anything because bit 16 is set in it. | none |
| D27 | ioapic.rs:110-116 | REJECTED | `discover` is the constructor: `lock` is a field of the value it returns, so no other core can hold a reference to the chip and no concurrent `route` exists; the suggested `acquire()` is not even expressible there. | none |
| D28 | ioapic.rs:129-141 | REJECTED | Review's own conclusion — TSO orders the select/window pair and the region is UC (`Prot::DEVICE`), so no fence is needed (Vol. 3A §11.3, §11.10). | none |
| D29 | hpet.rs:160-163,209 | CONFIRMED-MINOR | `calibrate_tsc` is the only caller and the only reference it uses is the HPET, for which 32 is right; the 24-bit PM-timer case has no caller (`PmTimer::from_samples`, cited at hpet.rs:125, does not exist). | Pass `pm.bits` from whichever PM-timer sampler gets written, and fix the dangling doc reference at hpet.rs:125. |
| D30 | hpet.rs:196-200 | REJECTED | `u32` truncation plus `wrapping_sub` is exactly the mod-2^32 arithmetic the function documents: for a 64-bit counter the low-32 delta is still correct for any window under 2^32 ticks (~300 s), and the window is 10 ms. | none |
| D31 | hpet.rs:85-93 | REJECTED | Wrong mechanism: `LEG_RT_CNF` replaces the 8254/RTC routing (HPET spec 1.0a §1.1.1, §2.3.4), it never makes both paths deliver, and the code's comment states the choice ("leaving legacy routing as the firmware left it"). Bramble uses the TSC-deadline LAPIC timer, not the PIT. | none |
| D32 | hpet.rs:189-208,221 | CONFIRMED-MINOR | `rdtsc` is `options(nomem, …)`, so it has no ordering against the volatile MMIO reads and Vol. 2A `RDTSC` says the instruction itself is unordered — a bounded measurement bias (tens of ns against a 10 ms window), not a fault. | `lfence` before the start `rdtsc` and after the stop one (or drop `nomem` and mark it `reads-only`-free), or use `RDTSCP`+`lfence`. |
| D33 | hpet.rs:182,196 | REJECTED | Review says "Not a defect, a calibration quality issue"; the spin bound is documented at hpet.rs:180 and `max_spins` is the caller's. | none |
| D34 | paging.rs:295-297,1235-1263 | REJECTED | Upper entries need `WRITABLE` (Vol. 3A §4.6: write permission is the AND of all levels) and must leave NX clear for the path to kernel text; the review's own fix ("set NX on table entries too") would make all kernel text non-executable. `first_bad` checking leaves only is the correct place for a W^X rule. | none |
| D35 | paging.rs:288,532-540 | CONFIRMED-MINOR | No `Prot` constant sets `global` (paging.rs:257-269 are all `global: false`) and nothing enables `CR4.PGE` (cr.rs:64 has no writer), and with PGE=0 the CPU ignores the entry's global bit, so today `flush_context`'s CR3 reload does flush everything (Vol. 3A §4.11; Intel app note 317080). The trap is live for the first caller of `.global()`. | Either clear `GLOBAL` in `Prot::entry` until this module also turns on `CR4.PGE`, or keep it and make `flush_context` use `INVPCID_GLOBAL`/full reload when a global mapping changes. |
| D36 | paging.rs:913-925,784-806 | REJECTED | The publish is not a plain store: `zero_table`/`write` are `store(Release)` and every read is `load(Acquire)` (paging.rs:797-806), which is the barrier the review says is missing; the review also agrees it is correct on Intel. | none |
| D37 | paging.rs:88-91,1301+ | **CONFIRMED** [given] | `IA32_PAT` is declared and never written anywhere in the tree (`grep wrmsr src/`), and the reset value `0007_0406_0007_0406` has PAT[4] = WB (Vol. 3A §12.1.2, Table 12-2), so `Prot::FRAMEBUFFER` is mapped write-back, not WC — every pixel write costs full cache coherence. | `wrmsr(MSR_PAT, paging::IA32_PAT)` on **every** core before it touches those mappings: BSP in the step-4 bring-up, APs in the trampoline's 64-bit leg or at the top of the secondary entry, next to the TSC_AUX write. |
| D38 | paging.rs:1088-1095,1325 | REJECTED | Review's own end: "Fine as long as `devices` never contains 0" — and page 0 staying unmapped is the documented intent (paging.rs:1299-1300), which `remap_section`'s `.max(PAGE)` already guarantees; a BAR at physical 0 is not something UEFI hands out. | none (optionally assert the device list is non-zero and page-covered) |
| D39 | paging.rs:1210-1222 | REJECTED | The copied PML4 entries point at the *same* intermediate frames, so a split below them rewrites a shared table and is seen by every root — the divergence described does not exist (the doc comment at paging.rs:1207-1209 says exactly this). | none |
| D40 | paging.rs:1235-1263 | REJECTED | The boundary is right and `USER` at the leaf is sufficient (Vol. 3A §4.5: user access needs the bit at every level, so a cleared leaf bit blocks it); the review concludes "Correct". But see NEW-2 for the policy conflict around `Bad::UserHalf`. | none |
| D41 | paging.rs:532-540 | REJECTED | Review concludes "Correct", and the `pcid != 0` branch is unreachable: `Mapper::pcid` is 0 everywhere, `set_pcid` has no callers outside the host test, and `INVPCID` would fault without `CR4.PCIDE`, which nothing enables. | none |
| D42 | paging.rs:893,437,37 | CONFIRMED-MINOR | The bounds reject nothing between `1<<47` and `1<<48`, i.e. they accept the *non-canonical hole* and put entries in PML4 slots 256..511 that no linear address can reach (Vol. 3A §4.5: canonical is `<1<<47` or `≥0xFFFF_8000_0000_0000`); no caller maps there (the boot map is identity, low half), and the host suite maps at `1<<47` for exactly this reason. | In `map_at`/`range`/`unmap_range`, reject `1<<47 <= va < (1u64<<64 - (1<<47))` as `Error::OutOfRange`, and reword the `KERNEL_FIRST` comment (paging.rs:36-37) to say the kernel half is *negative* addresses; do **not** move the identity map. |
| NEW-1 | apic.rs:565-573 | CONFIRMED-MINOR | Not in the review, found while checking D19/D20: the two comments around the INIT pair disagree with each other and with Figure 10-12 about which write is which. ICR low bit 14 is Level (0 = de-assert, 1 = assert), bit 15 Trigger Mode, bit 13 reserved - the first draft of this row had 13 and 14 swapped and so read both writes as de-asserts. `0x4500` is the second write and *is* the assert; `0x500` is an edge-triggered INIT with the level bit clear, which is neither a reset nor a valid de-assert (that is `0x8500`, level triggered). | Send only the assert, as the SDM's MP-init sequence does; fix both comments. Landed: `send_init` writes `0x4500` alone, and the encoding is pinned by a host test. |
| NEW-2 | paging.rs:1253-1255 vs 1301-1327 | CONFIRMED-MINOR | `first_bad` calls every mapping below `1<<47` `Bad::UserHalf`, but `build_kernel_map` deliberately produces an identity map below 1 MiB..RAM-top, so the documented boot check (`kernel_only`, "call it on the kernel map at the end of boot") can never pass on the map the boot builder makes; the host suite dodges it by testing the policy at `1<<47` and testing `build_kernel_map` without `kernel_only` (tools/x86paging-host/src/tests.rs:461 vs 886-891). | Give the policy the kernel's real window (identity low half plus, later, the negative half), e.g. take the accepted base/range as an argument, and add one test that runs `kernel_only` over `build_kernel_map`'s result. |

## Fix order (CONFIRMED first, then CONFIRMED-MINOR by what they cost)

1. **D5** — smpboot.rs:199: clear `CR0.CD|CR0.NW` on the AP before `CR0.PG`. INIT leaves
   CR0=`60000010H`, so without this every AP runs *all* memory uncached — code, RAM and the
   framebuffer — on 3 of 4 cores. The one row that directly breaks the performance rule in
   CLAUDE.md, and the only one of the four that is both wrong and consequential.
2. **D37** — write `IA32_PAT` on every core before its first use of the FB mapping, or drop the
   WC pretence; today the framebuffer is WB and every pixel write pays full cache coherence.
3. **R11** — apic.rs:304: `divide_bits(1)` must return `0b1011` (bit 4 is reserved; in x2APIC
   mode a WRMSR with a reserved bit set raises #GP). Reachable only on the no-deadline
   fallback, so it ranks below the two memory-type rows, but it is a #GP. Fix
   tools/x86apic-host/src/tests.rs:107 with it; the loop at 112-117 keeps passing unchanged.
4. **D24 / R13** — ioapic.rs:42,75: `ENTRY_LOWEST` is not a delivery-mode bit, so the constant
   does nothing and its comment and test (tools/x86apic-host/src/tests.rs:167-170) assert a
   falsehood. Functionally inert — the entries come out Fixed, which is what is wanted — but it
   is a lie in the file that names the chip's most important field, and the suite would keep it
   broken green.
5. **D15** — make the IDT unmutable after `load`.
6. **D9** — `debug_assert` the TSS base in `GdtTss::load`.
7. **D8** — zero FS/GS selectors in `x86_reload_segments`.
8. **NEW-2** — reconcile `kernel_only`/`broken_mapping` with the identity kernel map before
   step 4 calls it.
9. **D35** — do not emit `GLOBAL` until this module turns on `CR4.PGE`.
10. **D42** — reject the non-canonical hole in the mapper.
11. **D6** — one per-core MSR setup used by BSP and APs alike (EFER, STAR, TSC_AUX).
12. **D4** — CPUID NX/SSE gate in the caller, before the first SIPI.
13. **D7** — fence between `patch`/blob copy and the first INIT.
14. **D32** — `lfence` around the two `rdtsc` in `calibrate_tsc`.
15. **D21** — mask all LVT entries (thermal included) and clear ESR before the SVR enable.
16. **D25** — 32-bit destination, refuse ids the entry cannot carry.
17. **D29** — pass the PM timer's real width when that sampler lands; fix the hpet.rs:125 doc.
18. **NEW-1** — send the INIT assert alone, and correct the comments about which write is which.

## Counts

| verdict | count |
|---|---|
| CONFIRMED | 4 — D5, D24/R13, D37, R11 (the last three are the given ones) |
| CONFIRMED-MINOR | 14 — D4, D6, D7, D8, D9, D15, D21, D25, D29, D32, D35, D42 + NEW-1, NEW-2 |
| REJECTED | 27 — D1, D2, D3, D10, D11, D12, D13, D14, D16, D17, D18, D19, D20, D22, D23, D26, D27, D28, D30, D31, D33, D34, D36, D38, D39, D40, D41 |

Of the review's "three most serious", two are rejected outright (the 0x5A0 GDT clobber, and the
`swapgs` test at 24(%rsp)), and the third (I/O APIC bit 12) is confirmed only as a wrong
constant plus wrong comment and wrong test — not as NMI delivery, because bit 12 is not a
delivery-mode bit. The review's own summary table also miscounts: paging has one confirmed
defect (D37) and nothing confirmed-and-serious, and its biggest paging finding — that
`kernel_only` cannot pass on the map `build_kernel_map` builds (NEW-2) — is not in it.

## Found during the fixes, and what landed

Three items the review did not have, found while implementing; each is in the
code as of this pass.

**NEW-3 (the review's D21 fix would not have worked).** `x2apic::LVT_LINT0`,
`LVT_LINT1`, `LVT_ERROR`, `LVT_THERMAL` were off by one register, and
`LVT_TIMER` was missing. The interface tables use one array indexed by xAPIC
offset / 16, so a single entry serves both modes: the wrong x2APIC half meant
that the masking `init_core` does, and the spurious-interrupt handler that
reads `LVT_ERROR`, would have programmed `LVT_THERMAL`, `LVT_PMI`, `LVT_LINT0`
and `LVT_THERMAL` respectively. Correct indices per Vol. 4 (x2APIC offsets),
cross-checked by the arithmetic that relates the two tables - xAPIC `0x3X0` /
16 = x2APIC `0x83X` - and pinned by a host test that walks every pair of the
two tables and refuses an interface table that does not address the same
register twice. `Reg::ESR` gained its x2APIC index (`0x828`) so the clear has
an address to write.

**D21, in full.** Beyond the indices: `init_core` masked only the timer and
the two lint entries, so an unmasked `LVT_ERROR` or `LVT_THERMAL` could raise
a spurious vector through a handler that counts and returns. It now masks
every entry the machine reports (`Reg::ALL_LVT`), then clears ESR - write
`bit 28` then all ones for xAPIC, write zero for x2APIC, the two orders the
manual gives - and only then enables the interface.

**D32 lives in `hpet.rs`, not `smpboot.rs`.** The review put the unsynchronised
`tsc` at smpboot's inline-asm sites; there is no bare `tsc` mnemonic in the
file, and every read goes through `hpet::rdtsc` - so the fence went into that
one function and covers both calibration and the AP wait loops.

**D35 and NEW-2 interact, and the host tests proved it.** Gating the global
bit on CR4.PGE and giving the policy walk a window both landed; the paging
suite then found three tests that had to change, and one of them
(`map_and_unmap_4k`) had been asserting the round trip of a bit nothing
honours. The walk's address reconstruction also had to go through a new
`slot_base` helper: multiplying a PML4 slot index by the span reproduces the
hole instead of the negative half, so the kernel-half entries the walk prints
were never the addresses that reach them - the same confusion as D42, on the
other side of the walk. `MAX_VA` stays at `1 << 48` but is no longer the rule;
`canonical_range` is, and the hole is refused in `map`, `map_range`, `unmap`
and the walk alike.
