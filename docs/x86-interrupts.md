# Interrupts on the Wyse 5070

`src/irq/x86.rs`. No GIC on this board: every interrupt is an IDT vector from
the local APIC - MSI or MSI-X from a PCIe function, one I/O APIC redirection
entry for a legacy line, an IPI between cores, or the core's own LAPIC timer.
What `src/irq` does on a Pi - ask the distributor what arrived - becomes, here,
a per-core table from vector to handler.

## Vector map

| Vector | Owner | Notes |
| --- | --- | --- |
| 0x00-0x1F | exceptions | the trap path; `irq::x86::handle` refuses them and does not EOI |
| 0x20-0xEF | `irq::x86::alloc` | 208 device vectors per core, allocated, freed, never shared |
| 0xF0 | LAPIC timer | `Source::Timer`, installed per core by `irq::init_core` |
| 0xF1 | wake, reschedule | `Source::Wake`; `irq::wake_main`, `irq::wake(core)`, `irq::x86::ipi_to` |
| 0xF2 | TLB shootdown | `irq::x86::shootdown`, installed by the SMP layer |
| 0xF3 | call function | installed by the SMP layer |
| 0xF4-0xFD | reserved | free for the next inter-core signals |
| 0xFE | APIC error | its LVT entry stays masked; an arrival counts as an unknown vector |
| 0xFF | spurious | the SVR byte. Counted, **never** EOI'd (Intel SDM vol. 3) |

Fixed vectors are installed (`irq::x86::install`), not allocated, so a device
can never be handed one; `free` and `alloc` both refuse the range.

## Allocation and dispatch

`alloc(core, handler)` claims a bit in that core's 208-bit map with a
compare-and-swap and publishes the handler - a `Source`, or a `fn(usize)` with
a cookie - into the slot. No lock is taken anywhere, so a handler may allocate,
free, route and mask; the interrupt path is two atomic loads and one indirect
call. `free(core, vector)` returns the bit to the pool, and the next `alloc` on
that core hands the same number out again. Cost: one load and one CAS to
allocate, and the EOI, which on x2APIC is one MSR write.

`pick_core()` returns the quietest core by allocated device vectors, with core
0 counted two vectors in because it is still the driver core
(`docs/smp-kernel.md`). Nothing defaults to core 0: every route and every
message names a core, and the bias is a head start rather than a ban - once the
other three are busier, core 0 is picked. `msi_any` is the call for a driver
with one interrupt and no opinion.

`handle(vector)` looks the slot up for *this* core and the vector, runs it, and
ends the interrupt exactly once, after the handler: a level line still asserted
must not be re-delivered before its device has been serviced. A vector with
nothing installed is counted and ended - leaving one in service would keep that
core masked above its priority for good.

## Wiring the kernel to it

The backend never touches an APIC register itself; the boot code installs the
hardware once, per boot, and per core:

```rust
irq::x86::set_hardware(&irq::x86::Hardware {
    eoi: apic::eoi,                                  // MSR 0x80B or MMIO 0xB0
    ipi: |id, v| apic::send_ipi(id as u32, v),        // fixed delivery
    id_of: |core| apic_ids[core],                     // the MADT's table
    self_core: cpu::core_id,                          // RDTSCP, one instruction
    ipi_others: apic::send_ipi_others,                // shorthand, excluding self
    irr: |out| apic::irr(out),                        // until apic.rs names them
});
irq::init();                                         // once, on the boot core
for core in 0..4 { irq::init_core(core); }             // every core, before sti
```

Until `set_hardware` runs, the stand-in seam refuses and counts
(`irq::x86::unwired()`), so an interrupt on a half-built machine is a line in
the boot report rather than a wedge. The IDT needs gates for 0x20 to 0xFF, the
SVR must carry 0xFF as its spurious byte with the global enable set, and the
timer vector passed to `apic::init_core` must be 0xF0. The I/O APIC chips come
from the MADT scan through `irq::x86::add_ioapic`; the boot core masks every
redirection entry before it turns the APIC on, which `ioapic.rs` already does.

## MSI and legacy lines

`irq::msi(core, handler)` allocates the vector and returns the `pci::Message`
from `pci::msi_message(apic_id_of(core), vector)` - fixed delivery, physical
destination, edge, no redirection hint - so the message and the table cannot
disagree. `irq::free_msi(core, message)` gives it back from the message alone.

`irq::route_gsi(gsi, polarity, trigger, core, handler)` is for the lines that
have no MSI: COM1 (IRQ 4), the ACPI SCI, an HPET left in legacy mode. It
allocates the vector, then programs the redirection entry through `ioapic.rs` -
fixed delivery (bits 10:8 clear), physical mode (bit 11 clear), destination
63:56 the core's APIC id, mask-change-mask sequencing - and leaves the line
unmasked. `irq::x86::plan_route` shows the entry a route will ask for, and
`irq::x86::redirect_entry` builds it, because `ioapic::entry` currently ORs a
stray `1 << 12` (the read-only delivery-status bit) that is being fixed where it
lives; that bit is the only difference between the two builders.

## Mapping from the GIC path

| `gic400.rs` | `x86.rs` |
| --- | --- |
| `init` | no distributor to bring up; the LAPIC and the chips belong to boot |
| `init_core(core)` | install 0xF0 and 0xF1 for that core |
| `enable` / `disable(Source)` | no-ops: a vector is live once it exists; hold a device down with its own mask or `mask_gsi` |
| `wake_main()` | IPI 0xF1 to core 0's APIC id; `wake(core)` for any other |
| `handle(dispatch)` | one vector per call, then EOI |
| `LINES` | 256, the IDT, not 1024 |
| `pending` | the remote-IRR read; zeroes until `apic.rs` names those registers |
| `set_sd_line` | a no-op: an Intel SD host takes an MSI, not a named line |

Host checks: `tools/x86irq-host` (`cargo test` there) - allocation under four
concurrent threads, exhaustion and reuse, the spread, the MSI pair against
`pci::msi_message`, dispatch and EOI accounting, and the redirection entry.
