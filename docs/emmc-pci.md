# The Wyse 5070's eMMC through the existing SD host driver

Stage 2 item 4 of `PLAN.md`: "Connect the existing SD host controller driver (Pi 5) to the 5070's
PCI SD controller, as a second disk Bramble can read and write." This note says what the driver in
`src/sd/` already does, what the Gemini Lake controller is, what has to change to run eMMC at HS200
and HS400, how the PCI front end should feed it, and how to test it without the machine.

Sources, all public:

- **HC** — SD Association, *SD Host Controller Simplified Specification* **Version 4.20**
  (April 2017, 234 pp). Section numbers below are its own: `§2.2.26` is the Capabilities register,
  `§2.2.25` Host Control 2, `§1.16` tuning, `§1.13` ADMA, `§C.3` the PCI appendix. Saved at
  `/tmp/sdhc/hostspec.pdf` (text at `/tmp/sdhc/full.txt`).
- **JE** — JEDEC, *Embedded MultiMediaCard (e•MMC) Electrical Standard* **JESD84-B51** (eMMC 5.1).
  Section numbers are its own: `§6.6.2.3` HS400 selection, `§6.6.5.1` tuning, `§7.4.65` HS_TIMING,
  `§7.4.67` BUS_WIDTH, `§6.15.9` Enhanced Strobe. At `/tmp/sdhc/jesd84.pdf`.
- Public PCI ID list (`pci-ids.ucw.cz` v2.2) and the vendor-neutral `lspci` dump of a 5070 at
  <https://www.parkytowers.me.uk/thin/wyse/5070/>.
- QEMU 11.1.4 on this machine, probed with `-device help`, `-device …,help` and the HMP `info qtree`.

No Linux `sdhci`, `sdhci-pci` or `mmc` source was consulted, and no reference source folders were opened.

---

## 1. What `src/sd/` does today

Three files, 2,124 lines: `mod.rs` (946) is the card protocol and the `block::Device` queue;
`sdhci.rs` (813) is the Pi 4/5 EMMC2 host controller and the `virt` stand-in; `sdhost.rs` (365) is
the Pi 3's BCM2835 controller. Both implement one trait, `Host` (`mod.rs:118`), so the protocol code
is board-independent by construction.

| Question | What the code does | Spec section |
|---|---|---|
| Host version assumed | Reads `VERSION` (0xFC), takes `v3 = ((VERSION >> 16) & 0xFF) >= 2` and branches the divider on it: a 10-bit divider for v3 and later, an 8-bit power-of-two divider for v2 | HC §2.2.19 (Host Controller Version) |
| Register width | Dword only. `Mmio::read/write` in `src/mmio.rs` are `read_volatile::<u32>`; `dma::read32/write32` likewise. Nothing anywhere does a byte or word access | HC §1.2, §C.1 |
| Clock and power | `reset()` (sdhci.rs:606): software reset of CMD and DAT lines, `POWER_ON | POWER_33V` in HC1, `IRPT_MASK = 0x03FF0033`, 10 ms power-up pause, then `clock(400 kHz)`. `clock()` (sdhci.rs:624) stops the clock, sets High Speed in HC1, writes Control2, computes the divider from `base_hz`, polls `Internal Clock Stable`, then enables | HC §3.2.1, §3.2.2, §3.2.3, §3.3 |
| Bus widths | 1 bit and 4 bit only: `wide(on)` toggles `Data Transfer Width` (HC1 bit 1). 8 bit is never attempted | HC §3.4, §2.2.11 |
| Speed modes | Default Speed (25 MHz) and High Speed (50 MHz) with a CMD6 switch on the SD function group (`SWITCH_CHECK 0x00FFFFF1`, `SWITCH_SET 0x80FFFFF1`, `high_speed()` at mod.rs:545). Control2 already knows about `UHS_SDR25`, `SIGNAL_18V`, `TUNING`, `PRESET` and `HOST_V4`, but it only ever sets 1.8 V when the controller already reports it (the Pi's v18 latch), never switches it, and never sets a UHS timing | HC §3.9, §2.2.25 |
| Tuning | None. No CMD19, no `Execute Tuning`, no `Sampling Clock Select`, no re-tuning timer | HC §1.16, §2.2.25; JE §6.6.5 |
| DMA | ADMA2 only, 32-bit descriptors, 8 bytes each: `describe()` (sdhci.rs:230) walks the buffer one page at a time and writes `len<<16 | TRAN|VALID|END`. `DMA Select = 10b`. Table is 64 descriptors, 64-byte aligned; buffers must be below 4 GiB (`DMA_LIMIT`). Falls back to PIO after three strikes | HC §1.13.3, §2.2.31 |
| Interrupts | Two paths. The queued path (`begin_read`/`check_read`) enables only `Transfer Complete` in `IRPT_EN`, then `nap()` writes `IRPT_EN` with IRQs masked, parks the core in `wfi`, and re-reads status - a bounded poll, not an interrupt. The synchronous path (`settle`, sdhci.rs:265) spins on `spin_loop()` until `Transfer Complete` or an error. The line itself is found by probing the GIC (`interrupts()`, sdhci.rs:781) | HC §1.8, §2.2.21 |
| Card type | SD only. CMD0, CMD8 (IF_COND `0x1AA`), **ACMD41** in a loop, CMD2/3/9, CMD7, ACMD51 (SCR), ACMD6 (bus width), CMD6 (SWITCH). No CMD1, no CMD21, no EXT_CSD, no CMD39/CMD35/CMD36/CMD38 | SD Part 1 §4.2; JE §6.6 |
| Data commands | CMD17/18 for reads, CMD24/25 for writes, Auto CMD12 for multi-block (`TM_AUTO_CMD12`). Writes poll CMD13 in `ready()` until `TRAN` with `READY` set | HC §1.11; `docs/performance.md` line 20 |

`docs/performance.md` is accurate: on the Pi 5 the card is 4-bit 50 MHz and moves data a word at a
time by polling on core 0 whenever the buffer is not page-aligned or the card is small; ADMA2 is the
proven path but its completion is still polled, not interrupt-driven.

## 2. The Gemini Lake eMMC controller

What public sources establish:

- The 5070's `lspci` shows `00:1c.0 SD Host controller: Intel Corporation Device 31cc (rev 03)`.
  The public PCI ID list names `8086:31cc` "Pentium Silver/Celeron Processors eMMC". The 5070 ships
  with 16 or 32 GB of soldered eMMC on that function (parkytowers, Dell user guide).
- Class code is **0x08 / 0x05**, and the interface code is **0x01** ("Standard Host supported DMA",
  HC §C.3.1 Table C-2). Linux-hardware probes of other GLK machines report `08-05-01`.
- The same chip exposes `8086:31d0` "Celeron/Pentium Silver SD Host Controller", the removable card
  reader; on the 5070 there is no such function in the lspci dump, so only the eMMC is present.
- GLK is the same SD/eMMC IP block as Apollo Lake (OpenBSD's driver prints "SDHC 3.0, 200 MHz base
  clock" for both APL `eMMC` and `SD/MMC` functions, and "8-bit … dma" on the eMMC one). So expect:
  **SDHCI 3.00** (`VERSION` 0x0003_xxxx), **200 MHz** base clock (Capabilities bits 15:8 = 200),
  **ADMA2**, **8-bit Support for Embedded Device** (Capabilities bit 18), **Voltage Support 1.8 V**
  and 3.3 V (bits 26, 24), **Slot Type 01b** "Embedded Slot for One Device" (bits 31:30), and
  **64-bit System Address Support for V3** (bit 28), which gives 96-bit descriptors.
- The device sits on the PCH root complex: bus 0, dev 0x1c, func 0. It has MSI (and the PCH offers
  MSI-X), so a message can be aimed at any core (HC §1.8; `src/pci.rs` MSI code already supports it).

What is **not** established from public documents and must be probed on the machine before any code
is committed to it:

1. `VERSION`, `CAPABILITIES`, `CAPABILITIES_1` (0x044), `MAX_CURRENT` (0x048) and `HC2` reset values.
   In particular whether Capabilities bit 33 (SDR104) or 34 (DDR50) is set - the eMMC is on a
   non-removable slot so UHS-I bits are about the SD interface and are irrelevant, but they still
   tell us how new the IP is.
2. Whether `Host Version 4 Enable` (HC2 bit 12) can be set, i.e. whether the block implements the
   4.x register set (`CAPABILITIES_1`, 128-bit descriptors). A 3.00 controller must stay in V3 mode.
3. BAR0 size and alignment: HC §C.3.2 allows 256 or 512 bytes; Intel parts are usually 4 KiB. Firmware
   may or may not have assigned it - `src/pci.rs::size_bars` can size it either way.
4. `Preset Value` registers (0x60-0x74): whether the controller carries the 8 default-mode presets,
   which would save the divider arithmetic.
5. Whether the BIOS leaves the function in D0 with memory decode and bus-master on, or whether it must
   be woken (`PMCSR`) and enabled (`COMMAND`). Also whether it is hidden behind the PCH's function
   visibility registers.
6. The eMMC chip itself: `CID`, `CSD`, `EXT_CSD` (DEVICE_TYPE, HS_TIMING, BUS_WIDTH, STROBE_SUPPORT),
   so whether it is 5.0/5.1, HS200-capable, HS400-capable, and what driver strength it wants.
7. Which IO voltage the board wires for VCCQ: 3.3 V or 1.8 V. If it is 3.3 V, HS200 and HS400 are
   impossible (JE §6.6.2.2 requires VCCQ 1.8 V or 1.2 V) and the ceiling is DDR52.

## 3. The gap list

Each row: what is missing, the spec section, the file, and a rough line count. "new" means a new file.
The counts are for the change itself plus its tests, not counting refactors that move existing code.

### 3.1 Card protocol (`src/sd/mod.rs`)

| # | Gap | Spec | Where | Lines |
|---|---|---|---|---|
| C1 | **CMD1 instead of ACMD41.** CMD1 is the MMC op-condition command with the same 32-bit OCR; `busy` is signalled by no response, and it must be repeated until `OCR[31]`. CMD0 goes first, CMD8 is skipped (an MMC does not answer it, and the current code treats a silent CMD8 as "retry with ACMD41"). Card type is decided by whether ACMD41 got a response at all - today `Fault::NoCard` on a silent ACMD41 already means "not an SD card", which is exactly the hook | JE §6.4 (CMD1), SD Part 1 §4.2 | `start()` at mod.rs:463, split into `start_sd()` and `start_mmc()` behind a `Card::kind` enum | 80–120 |
| C2 | **CID/CSD decoding for MMC.** MMC CSD is 128 bits but `CSD_STRUCTURE` 0..3 have different layouts; the eMMC's capacity comes from `EXT_CSD[212..215]` (SEC_COUNT, 512-byte units), not from CSD. `capacity()` at mod.rs:785 returns `None` for MMC | JE §7.4.2 (SEC_COUNT), §5.3 | new `capacity_mmc()` beside `capacity()`; `blocks`, `read_only`, `kind` filled from EXT_CSD | 60–90 |
| C3 | **EXT_CSD read (CMD8).** 512 bytes, one block, and only in TRAN state after CMD7. The `register()` helper already does a block read; only the argument (0) and length differ | JE §6.10 (CMD8) | new `fn ext_csd(&mut self) -> Result<[u8; 512], Failure>` | 20–30 |
| C4 | **CMD6 SWITCH for MMC.** Different argument encoding: `[31:26]` = 0b11, `[25:24]` access (1 = write byte, 3 = write bits), `[23:16]` index, `[15:8]` value, `[7:0]` mask; R1b, and a CMD13 poll for `READY_FOR_DATA`. Used for HS_TIMING[185] and BUS_WIDTH[183] | JE §6.6.2, §7.4.65, §7.4.67 | new `fn switch_mmc(&mut self, index: u8, value: u8, mask: u8)` | 40–60 |
| C5 | **HS200 sequence.** Set BUS_WIDTH[183]=2 (8-bit), then HS_TIMING[185]=2, then tune, then raise the clock to 200 MHz. Order matters: bus width before timing before tuning | JE §6.6.2.2 | `start_mmc()` | 50–70 |
| C6 | **HS400 sequence.** From HS200 at the target frequency: HS_TIMING=1 (HS), clock ≤ 52 MHz, BUS_WIDTH=6 (DDR x8), HS_TIMING=3 (HS400). Enhanced Strobe is BUS_WIDTH bit 7, optional | JE §6.6.2.3, §6.15.9 | `start_mmc()`, plus a `ddr` flag on the host | 60–90 |
| C7 | **DDR data path.** DDR52 and HS400 are dual-edge; the host must be told (`Data Transfer Width` 8-bit plus a DDR flag on the controller, and on Intel blocks the "DDR" enable in the private register area). Data CRC and Auto CMD12 behaviour are unchanged | JE §6.15.7, HC §3.9 | `Host::ddr(on)` new trait method, implemented per controller | 40–60 |
| C8 | **Write-busy handling.** eMMC R1b busy starts 2–4 clocks after the end bit in HS200/HS400 instead of 2; the existing `waits_for_busy` path polls CMD13, which is correct for eMMC too but should not poll after every 512-byte write once the card is queued | JE §6.15.8.5 | `ready()` at mod.rs:563 | 20 |
| C9 | **Card identity and the block device's label.** `model()` reads CID bytes; MMC CID is laid out differently (PNM in different bits). Also `block::add_system` needs a second name (`mmc1`) so both disks coexist | JE §5.2 | `model()` at mod.rs:296, `init()` at mod.rs:900 | 40 |
| C10 | **Boot and RPMB partitions.** Out of scope for stage 2, but PARTITION_CONFIG must not be disturbed: the boot partition the BIOS may have left selected is a trap. Reading PARTITION_CONFIG[179] and refusing to touch it is enough | JE §7.4.69 | `start_mmc()` | 10 |

### 3.2 Host controller (`src/sd/sdhci.rs`)

| # | Gap | Spec | Where | Lines |
|---|---|---|---|---|
| H1 | **Register access by BAR, not by constant.** `base()` is a compile-time address; `Sdhci::open()` builds `Mmio::new(base())`. Needs `Sdhci::new(bar: usize)` and the `reachable()`/`board_clock()` board hooks replaced by a `Board` trait (see §4) | HC §C.3.2 | `open()`, `reachable()`, `board_clock()` | 60 |
| H2 | **Byte and word access.** Intel's SDHCI has byte-wide registers that the driver currently reaches only through dword read-modify-write. Some blocks are documented as sensitive to a dword write touching adjacent registers (Host Control 1 vs Power, HC2 vs reserved). Add `read8/write8/read16/write16` to `Mmio` and use them for HC1, Power, HC2, Clock Control | HC §1.2, §C.1 | `src/mmio.rs` + call sites | 40 + 40 |
| H3 | **Divider for a 200 MHz base.** The existing formula (`base_hz.div_ceil(2*hz)`) works for 3.00, but at 200 MHz the slowest is 781 kHz, not 400 kHz: for init the driver must use a larger `SDCLK Frequency Select` value (bit 6 of Control1 is the 2 LSBs of the 10-bit field in 3.00 - the current code gets this right) and confirm the resulting clock is ≤ 400 kHz | HC §2.2.15 | `clock()` | 15 |
| H4 | **1.8 V signalling switch.** Today `v18` is read once from Control2 and never written. For an embedded slot the switch is: set `Voltage 1.8V` (bit 3 of Power Control) and clear `Voltage 3.3V`, then set `Signaling Voltage 1.8V` (HC2 bit 3). No CMD11 - that is the SD removable-card procedure (HC §3.6.1) and must **not** be run against an eMMC | HC §3.3, §2.2.25 | `Host::voltage(1.8)` new method | 40 |
| H5 | **UHS/HS200 timing fields in HC2.** `UHS Mode Select` (bits 2:0): 0 SDR12, 1 SDR25, 2 SDR50, 3 SDR104, 4 DDR50. HS200 has no UHS-I encoding; on Intel SDHCI 3.00 the HS200/DDR selection lives in the vendor register area (see H10). For a generic 4.x controller it is `UHS Mode Select = 3` + `Signaling Voltage 1.8V` | HC §2.2.25, §3.9 | `clock()` | 30 |
| H6 | **Tuning.** `Execute Tuning` (HC2 bit 6) and `Sampling Clock Select` (bit 7). Procedure: clear Sampling Clock Select, set Execute Tuning, issue CMD21 (eMMC) or CMD19 (SD) until Execute Tuning clears or 150 ms pass, then read Sampling Clock Select | HC §1.16, §2.2.25 Fig 2-29 | new `fn tune(&mut self, cmd: u8)` in `Sdhci`, driven from the card layer | 80–110 |
| H7 | **Tuning block comparison.** The host does not compare; the *driver* must. eMMC returns 128 bits per data line from a fixed pattern (0xFF, 0x00, 0xFF, 0xFF, 0x00, 0xFF, 0x00, 0x00 …) in an 8- or 4-byte block. SD returns 64 bytes. A `tuning_block_ok(buf, width)` helper, host-tested | JE §6.6.5.1 Fig 32; HC §1.16 | `src/sd/mod.rs` free function | 40 + tests |
| H8 | **Re-tuning.** `Re-Tuning Request` (Present State bit 24) and the `Re-Tuning Timer` (Capabilities bits 39:32, HC2 nothing). A timer expiry must re-tune before the next command; a request during a transfer must be honoured before the next block | HC §2.2.26, §2.2.9 | `Sdhci` + `Card` | 60 |
| H9 | **64-bit ADMA2 descriptors.** `describe()` writes 8-byte 32-bit descriptors and sets `DMA Select = 10b`. For 96-bit descriptors: 16 bytes each, address in bytes 0-7, length/attribute in 8-15, `DMA Select = 11b`, `ADMA System Address` 64-bit, table 8-byte aligned. This removes `DMA_LIMIT` and the bounce buffer. For a 4.x controller, 128-bit descriptors + `Host Version 4 Enable` + `64-bit Addressing` | HC §1.13.2 Table 1-11, §2.2.31, §2.2.11 | `describe()`, `Dma::new()`, `path()` | 120–160 |
| H10 | **Intel vendor registers.** GLK's eMMC block exposes the HS200/DDR and "internal clock gating" controls in a private 0x800-0xFFF region and the "DLL"/tuning controls in an Intel-specific set. Which registers and what values they take is exactly what cannot be established from public documents; this is the single largest unknown | none public | new `src/sd/intel.rs` behind a `#[cfg]` on the board hook | 80–200, unknown |
| H11 | **Interrupt-driven completion.** `settle()` spins; `nap()` enables `IRPT_EN` only for the queued path and still polls. The change is: keep `Normal Interrupt Signal Enable` and `Error Interrupt Signal Enable` programmed, take the interrupt on the core that issued the command, and wake the waiting thread (`smp` wake) instead of spinning | HC §1.8, §2.2.21-2.2.25 | `settle_by()`, `landed()`, `src/sd/mod.rs` `on_irq` | 100–140 |
| H12 | **MSI instead of the GIC probe.** `interrupts()` scans the GIC for a line that fires on CMD13. On x86 there is no such scan: the vector comes from MSI (see §4) | HC §1.8 | `interrupts()` replaced by a PCI/MSI hook | 30 |
| H13 | **Error recovery for the new paths.** `Error Interrupt Recovery` (HC §3.10.1) already largely exists in `lines()` + `abort()`. What is missing is recovery from a tuning error and from an ADMA descriptor error (`ADMA Error Status` 0x54) | HC §3.10, §2.2.30 | `lines()`, `abort()` | 40 |

### 3.3 Block layer

| # | Gap | Where | Lines |
|---|---|---|---|
| B1 | A second `block::Device` registered under a different name, sharing `Card` but with its own queue and its own `Host`. Today `ID` is a single static and `NAME` is `mmc0` | `mod.rs` `init()` | 40 |
| B2 | Partition table on the eMMC (MBR/GPT) - the block layer already has the parsers used for USB drives | `src/block.rs` (no change) | 0 |

### 3.4 Rough totals

- Card protocol (C1–C10): **420–640** lines.
- Host controller (H1–H13, excluding the unknown Intel block): **720–940** lines.
- Intel vendor block (H10): **80–200** lines, contents unknown until probed.
- PCI front end (§4): **300–400** lines.
- Tests: host-side unit tests for the tuning pattern, the descriptor builder, the divider arithmetic
  and EXT_CSD decoding; QEMU integration for the rest.

So HS200 on the 5070 is about **1,500–2,000 lines** including tests, of which roughly 150 lines cannot
be written until the machine is probed.

## 4. A PCI front end

### 4.1 What already exists

`src/pci.rs` (1,217 lines) is complete and unwired (`#![allow(dead_code)] // not wired into the kernel
until the Wyse drivers arrive`). It provides:

- `Ecam` (ECAM config window, `src/pci.rs:178`) and `Config` with `acquire`/`release` bracketing.
- `Function` (`:409`) with vendor, device, class/subclass/prog, BARs (`Bar`/`BarKind`, 64-bit aware),
  `Caps { msi, msix, pci_express, power }`, and `enable(memory, io, bus_master)`.
- `Function::find(class, subclass, prog)` (`:797`) - one line finds `08/05/01`.
- `Function::memory_bar(slot)` (`:465`), and `Bar::span()` (BAR size, minimum one page).
- `Reg(pub usize)` implements `Mmio` (`:164`): a mapped BAR read straight by the CPU.
- `Message::to_core(apic_id, vector)` (`:362`), `Function::program_msi(cfg, message, count)` (`:545`),
  `program_msix` / `program_msix_entries`, `set_msi_mask`, `msi_pending`.

`src/arch/x86_64/apic.rs` has `id()` (`:470`), `eoi()` and the IDT stub table (`idt.rs:351`), so a
vector can be allocated and its message aimed at the core that will run the driver.

### 4.2 The shape

```
main / board bring-up
  └─ pci::scan(cfg)                     → Function for 8086:31cc, class 08/05/01
     ├─ f.enable(cfg, memory=true, io=false, bus_master=true)
     ├─ bar = f.memory_bar(0)           → BAR0 (512 B or 4 KiB)
     ├─ map(bar, bar.span(), uncached)  → CPU window  (x86: mmu::uncached, PAT WB→UC)
     └─ Sdhci::new(board: &dyn Board)   → the existing driver, now over that window
```

The `Board` hook is the only new abstraction the driver needs. Today `sdhci.rs` has three `#[cfg]`
funnels - `base()`, `reachable()`, `board_clock()` - and one board-specific side effect (the Pi 5's
`CFG_PIN_SEL` GPIO function select, sdhci.rs:206). Those become:

```rust
pub trait Board {
    /// The BAR window, already mapped uncached.
    fn regs(&self) -> usize;
    /// Is the controller there and powered? (Pi 4/5: probe faults + GPIO; PCI: always true)
    fn present(&self) -> bool;
    /// The clock feeding the controller, in Hz. Pi: firmware mailbox or a constant.
    /// PCI/eMMC: Capabilities bits 15:8, times 1 MHz, unless the vendor block overrides it.
    fn base_hz(&self, caps_hz: u32) -> u32;
    /// Can the host switch the bus to 1.8 V, and how? Pi: no (fixed 3.3 V, GPIO 2/3 unused).
    /// eMMC: Power Control Voltage 1.8V + HC2 Signaling Voltage 1.8V.
    fn set_18v(&self, regs: &Mmio, on: bool) -> bool;
    /// Intel-only register pokes for HS200/HS400/tuning. No-op on every other board.
    fn vendor_setup(&self, _regs: &Mmio, _mode: Mode) {}
}
```

Everything Pi-specific in `src/sd/` is exactly these five items:

- **Clock source** - `board_clock()` calls `crate::mailbox::clock_rate(CLOCK_EMMC2)` on the Pi 4
  (`sdhci.rs:170`) and returns `BASE_HZ = 200 MHz` on the Pi 5. The mailbox is a firmware call; the
  5070 has none. It becomes `Board::base_hz`.
- **GPIO voltage switching** - there is none in `sdhci.rs`; the Pi 5 only selects the EMMC2 pin
  function (`CFG_PIN_SEL`, `reachable()`), and the 1.8 V latch is read, never written. The Pi 3's
  `sdhost.rs` does call the firmware clock (`firmware_clock(hz)`, sdhost.rs:298). Both are board
  hooks.
- **Line discovery** - `interrupts()` walks the GIC for a line that fires on CMD13. The 5070 has MSI.
- **DMA address limit** - `DMA_LIMIT` is 4 GiB on 32-bit ARM and 64 GiB on the Pi 5; with 96-bit
  descriptors it disappears.
- **`reachable()`** - the Pi 4/5 probe-fault trick and the pin-function write; PCI has neither.

### 4.3 MSI

1. Pick a vector (e.g. 0x40) from the kernel's free-vector pool and an IDT stub for it.
2. `let msg = Message::to_core(apic::id() as u8, VECTOR);` - aim it at the core that runs the SD
   queue, not necessarily core 0.
3. `f.program_msi(&mut cfg, msg, 1)` and `f.disable_intx(&mut cfg)` so only the message can arrive.
4. In the stub: `apic::eoi()`, then `crate::sd::on_irq()` - which today only counts IRQs
   (`IRQS.fetch_add`) and does nothing else. That is the hook for H11.

The MSI vector is what makes the performance rule satisfiable: a transfer completes on the core that
issued it, and that core wakes the waiting thread rather than spinning.

### 4.4 Unknowns the front end has to survive

- BAR unassigned: `size_bars` already reads the size with decoders off; the kernel must then assign
  it inside the PCH's memory window before enabling decode.
- Function in D3: read `caps.power` and write `PMCSR` to D0 first (HC §C.5 shows PME for wakeup; the
  same PMCSR is the D-state control).
- `Slot Information Register` at config offset 0x40 (HC §C.3.3) says which BAR is slot 1 and how many
  slots there are. For a single-function part it is BAR0 with 1 slot; reading it costs nothing and
  removes an assumption.

## 5. Test plan without the hardware

### 5.1 QEMU

`qemu-system-x86_64` here is **11.1.4**, and both devices exist:

```
$ qemu-system-x86_64 -device help | grep -i -E "sdhci|emmc|sd-card"
name "emmc", bus sd-bus, desc "eMMC"
name "sd-card", bus sd-bus
name "sd-card-spi", bus sd-spi, desc "SD SPI"
name "sdhci-pci", bus PCI
```

`sdhci-pci` options (from `-device sdhci-pci,help`): `sd-spec-version` (default 2), `uhs` (default 0),
`capareg` (default `0x57834b4`), `maxcurr`, `addr`. `emmc` options: `drive`, `boot-config`,
`boot-partition-size`, `rpmb-partition-size`, `auth-key`.

The default `capareg = 0x057834b4` decodes to: base clock **52 MHz** (bits 15:8 = 0x34), **ADMA2**
(bit 19), **High Speed** (bit 21), **Voltage 3.3 V and 1.8 V** (bits 24, 26), **64-bit V3 not set**
(bit 28 = 0), **Slot Type 00b** removable (bits 31:30), **no 8-bit embedded** (bit 18 = 0), and
**SDMA/block-length** bits. So QEMU's controller is a 3.00-class block that can do ADMA2 and 1.8 V
but reports neither 8-bit nor 64-bit descriptors.

That is the honest limit of QEMU testing:

- **Testable in QEMU**: PCI discovery of a `08/05/01` function, BAR mapping, byte/word register
  access, the reset/clock/power sequence, the eMMC CMD1/CID/CSD/EXT_CSD path (QEMU's `emmc` is a
  real eMMC model with an EXT_CSD), CMD6 SWITCH, 4-bit and 1-bit transfers, ADMA2 32-bit, Auto
  CMD12, the queued block path, and error paths. `capareg=` can be set to anything, so a run with
  `capareg=0x...` forcing bit 28 (64-bit V3) and bit 18 (8-bit embedded) exercises the new
  descriptor builder and the 8-bit path.
- **Not testable in QEMU**: the real Intel vendor registers, real HS200 at 200 MHz, real tuning
  (QEMU has no tuning circuit and no `Execute Tuning` completion), HS400, and the 5070's actual
  capabilities. These stay on the "probe the machine" list.

The existing test harness is already wired for this shape: `scripts/sd-test.py:214` and
`scripts/pcache-test.py:115` pass `-device sdhci-pci,sd-spec-version=3` on the `virt` board and
`src/sd/sdhci.rs` has a `#[cfg(feature = "virt")]` path (`reachable()`, `board_clock()`, `VERSION`)
that finds the device by class on the ECAM and maps `VIRT_BAR`. An eMMC variant is:

```
-device sdhci-pci,sd-spec-version=3,addr=0x10 \
-drive if=none,id=emmc,format=raw,file=build/emmc.img \
-device emmc,drive=emmc
```

(QEMU places `sdhci-pci` at the first free slot unless `addr=` says otherwise; with `emmc` attached
it appears as `Class 0805, pci id 1b36:0007`.)

For the x86 side, `-M q35` gives a real PCIe root complex and ECAM, so the PCI front end can be
exercised on the same machine the 5070 is, minus the Intel device ID: a small shim matching
`1b36:0007` as well as `8086:31cc` makes the same code run under QEMU and on the box.

### 5.2 Host tests

These run on the development machine with `cargo test`, no kernel and no hardware:

| What | Why it can be host-tested | Where |
|---|---|---|
| ADMA2 descriptor builder (32-bit, 96-bit, 128-bit) | pure function of (address, length, page size) → descriptor bytes | new `src/sd/desc.rs` |
| Tuning block comparison | the 128-bit pattern is fixed by JE §6.6.5.1 Fig 32; a synthetic bit-shifted buffer must be accepted/rejected | `src/sd/mod.rs` |
| Divider arithmetic (v2, v3, 200 MHz base, 400 kHz floor) | pure arithmetic | `sdhci.rs` |
| EXT_CSD decoding (SEC_COUNT, DEVICE_TYPE, STROBE_SUPPORT, HS_TIMING/BUS_WIDTH) | 512-byte array in, fields out | `src/sd/mod.rs` |
| MMC CSD/CID decoding for all four CSD_STRUCTURE values | byte arrays in | `mod.rs` |
| PCI BAR sizing and MSI message encoding | already unit-testable; `pci.rs` has no hardware dependency | `src/pci.rs` |

## 6. Recommended order

1. **Probe the machine** (no code): read `VERSION`, `CAPABILITIES`, `CAPABILITIES_1`, `HC2`,
   BAR0 size, the eMMC's EXT_CSD, and VCCQ. Everything below is sized by those answers; in
   particular H10 cannot be written before this step.
2. **PCI front end** (§4): scan, enable, map, MSI, plus the `Board` trait refactor of `sdhci.rs`.
   ~300–400 lines. Testable under QEMU `-M q35` and on the box.
3. **Byte/word register access** (H2) and the divider fix (H3). Small, and everything after depends
   on the register layer being right.
4. **eMMC protocol**: CMD1, EXT_CSD, CMD6, capacity, 8-bit (C1–C5, C9). Testable in QEMU with
   `-device emmc`.
5. **64-bit ADMA2** (H9) with the host-tested descriptor builder. Removes the bounce buffer and
   `DMA_LIMIT`; testable in QEMU with a raised `capareg`.
6. **Interrupt-driven completion** (H11, H12). This is the item the performance rule in `CLAUDE.md`
   actually requires: no polled waits on the core that issued the transfer.
7. **1.8 V, HS200, tuning** (H4–H8, H10). The last step, and the only one that cannot be tested
   without the machine. Expect a period of trial on the real vendor registers.
8. **HS400** (C6, C7) only after HS200 is proven stable; it doubles the risk for a 2x gain that the
   eMMC on a thin client rarely needs.

The 5070's eMMC is a second disk next to the M.2 SATA SSD (AHCI, `src/ahci.rs`). At HS200 it is
~200 MB/s raw, ~100 MB/s sustained; at DDR52 ~50 MB/s. Either is far above what the current Pi 5 card
path delivers (6.2–6.5 MB/s under QEMU, 25 MB/s ceiling on hardware), so even step 4 alone is a large
win and step 6 is what makes it not cost core 0 time.

## AHCI as a PCI function: `src/ahci_pci.rs`

`src/ahci.rs` takes a `Regs` and a `Dma` and knows nothing about PCI.
`src/ahci_pci.rs` is the front end that finds the SATA controller (class
0x01/0x06/0x01), enables BAR5 as the ABAR with memory decode and bus mastering
on, I/O decode off and INTx disabled, programs MSI-X or MSI from the caller's
`pci::Message`, and hands the driver a register window and a DMA pool.

`Window` is `Regs` over the ABAR: dword volatile accesses, which is the width
every AHCI register has (AHCI 1.3.1 section 3.1). `PoolDma` is `Dma` over the
caller's page allocator: `alloc_pages` returns the same address as virtual and
physical on the identity map, `map` is the identity, and `clean` and
`invalidate` stay the trait's no-ops because Intel DMA is coherent.

BAR5 is the last slot of a type 0 header, so a 64-bit BAR there is sized as a
32-bit window by `src/pci.rs`; the ABAR is a 32-bit memory BAR on this part
anyway. `attach` refuses a function whose BAR5 is absent, I/O or unassigned, and
one with neither MSI-X nor MSI, rather than falling back to an INTx the kernel
does not route on x86.

`tools/pcifront-host` checks the front end against a fake config space: the
match against a bus that also holds an IDE-mode SATA function, the ABAR read,
the refusal of an unassigned BAR, the command register, and MSI-X preferred over
MSI. `Ahci::new` runs the controller's whole bring-up, so the tests do not drive
it over a fake register block; that belongs to a fake-controller test.
