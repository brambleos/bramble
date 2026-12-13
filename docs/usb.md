# USB root ports and the kernel log

What the xHCI driver (Pi 4, Pi 5 and the virt board) logs about its root ports, what it does when a SuperSpeed link fails or a port reports over-current, and how to check it on a Pi 5. The port logic is in `src/usb/rootwatch.rs` and is tested on the Mac; the hardware paths have only run in QEMU.

## What is logged

Every line names the port the same way as the device lines (`usb1-2` is root port 2 of the second controller) and ends with the port's link state and its PORTSC register.

| Line | Meaning |
|---|---|
| `usb: xHCI at 0x…: 3 ports, USB 2 on 1,2, USB 3 on 3, port power switching no, DWC3 5533330b GCTL … GUCTL1 … PHY2 … PIPE3 …` | Controller found. `port power switching` is HCCPARAMS1.PPC: whether the controller says it can switch VBUS per port. |
| `usb: port 3: U1/U2 link power management was on (portpmsc …); turned it off` | The firmware had left U1/U2 timeouts or Force Link PM Accept set on a USB 3 port. Not printed when they were already off. |
| `usb1-3: connected (U0, portsc 00001203)` | A device appeared on the port. |
| `usb1-3: connection dropped, nothing answers on the port (unplugged or switched off) (RxDetect, portsc 000002a0)` | A working device's connection went. RxDetect means the device's receiver terminations went away: it was unplugged, lost power, or gave up on the link itself. |
| `usb1-3: connection dropped, the SuperSpeed link failed (inactive, portsc …)` | The link went to SS.Inactive or Compliance while the device was still there. A warm reset follows. |
| `usb1-3: SuperSpeed link inactive (portsc …), warm reset 2; again in 2 s if it stays inactive` | Warm reset tries, 1 s apart, then 2, 4, 8 … up to 64 s, for as long as the port stays in SS.Inactive or Compliance. The tries start again from 1 s once the link works or the port has been empty for a while. |
| `usb1-3: the SuperSpeed link could not be configured (…)` | PORTSC.CEC: the link partners did not agree on the port configuration. |
| `usb1-3: over-current (…); the port stays off until it clears` / `over-current cleared` / `port power back on after the over-current` | PORTSC.OCA and OCC. When the over-current clears and the controller has turned the port's power bit off, the driver turns it back on so the port can find the device again. |
| `usb1-3: … did not take an address: … (…); enumeration stopped` / `setting up the device failed: … (…); enumeration stopped` | Why a device was given up on, with the port state at that moment. |
| `usb1-3: the device left before it could be set up (…)` | Connected, then gone before the 100 ms settle time ended. |
| `usb1-3: 154b:f009 disconnected` | The device was removed from the driver (as before). |
| `mount: /Volumes/NAME removed without being ejected` | A mounted volume went with its device. Nothing stays mounted; the desktop shows "Disk not ejected properly" and the window server logs `desktop: disk NAME was not ejected properly`. |

Ports that are empty at start-up are not logged.

## Kernel messages with times

The kernel keeps a second 64 KiB ring of its own messages, apart from what the serial console session prints. Each line starts with the time since the kernel first printed, as `[   12.345678] `. `dmesg` shows this ring. `/proc/bramble/kmsg` gives the same lines numbered, after a first line `now\tSECONDS`, and launchd reads it every 2 seconds and writes new lines to `/var/log/system.log` as `kernel[0]: [   12.345678] …`, stamped with the wall-clock time the line was printed. A line repeated straight after itself is counted and written once as `last kernel message repeated N time(s)`; more than 200 lines in 10 seconds are cut and counted as `N kernel message(s) left out`; lines overwritten in the ring before launchd read them are counted as well. `/proc/kmsg` and the Console app keep the whole console log as before.

## Why the PNY drive dropped: what the specs settle

From the xHCI 1.2b and USB 3.2 specifications and the DWC3 register descriptions in ST's RM0457 (the same DWC3 release, GSNPSID 5533330b); nothing here was tried on hardware.

- **Link power management is not the cause on Bramble.** U1 and U2 need a non-zero U1 or U2 timeout in the port's PORTPMSC register, or the device's U1/U2_ENABLE feature. Bramble never sends SET_FEATURE U1_ENABLE or U2_ENABLE, and at start-up it clears the U1 and U2 timeouts and Force Link PM Accept in every USB 3 port's PORTPMSC, in case the firmware left them set across the controller reset; it logs `usb: port N: U1/U2 link power management was on (portpmsc …); turned it off` when it had to. With both timeouts at 0 the port refuses the device's requests and the link stays in U0. U3 only happens when software asks for it, and Bramble does not.
- **The trace 00001203 → 000002a0 is the device going away**, not the host losing the link: RxDetect means the far-end terminations are gone. A device still present with a failed link shows SS.Inactive instead, which is now warm-reset with backoff.
- **The drive not coming back on the USB 2 half** points to the drive being hung or without power. A real VBUS cycle (port power off on both halves of the socket) would reset it, but that only works if the board switches VBUS per port; the init line now says whether the controller claims it can (`port power switching`).
- **DWC3 settings.** Bramble sets GUSB3PIPECTL.DisRxDetP3 on the Pi 5 (NXP's erratum ERR051126 workaround for unreliable receiver detection in P3). GUSB3PIPECTL.SUSPENDENABLE (bit 17) is also set on the Pi 5; the DWC3 description says a DRD core should have it cleared after power-on and set after core set-up, and TI erratum i824 ties it to a SuperSpeed link not coming up on another chip. Nothing public ties it to RP1, so Bramble does not change it. Bramble sets GUCTL1's three park-mode disable bits (15 to 17) on the Pi 5 at start-up, so park mode is off; the boot log line shows them (GUCTL1 0007998a on the user's board).
- **Power.** Raspberry Pi documents 600 mA in total for USB on a 3 A supply (1.6 A on a 5 A supply); `usb_max_current_enable=1` lifts the limit without making the supply stronger. A clean `get_throttled` does not rule out VBUS dips at the port.

## Testing on a Pi 5

1. Boot with the drive on a blue (USB 3) port and the serial console attached. Expect the controller line, for example `usb: xHCI at 0x1f00300000: 3 ports, USB 2 on 1,2, USB 3 on 3, port power switching …, DWC3 5533330b …`, then `usb1-3: connected (U0, portsc 00001203)` and the drive's `usb1-3: …` line and `mount: … on /Volumes/NAME`. Note what `port power switching` says, and whether a `U1/U2 link power management was on` line came before it.
2. `usb list` shows each root port with its link state and PORTSC.
3. Run `dmesg | tail`: every line starts with `[ seconds.micros]`.
4. Copy a large file to the drive and leave it until it drops. Then:
   - `dmesg | grep usb1-` should show `connection dropped, …` with the reason and PORTSC, any `warm reset N` tries with their spacing, any `over-current` lines, and `154b:f009 disconnected`.
   - `grep 'kernel\[0\]' /var/log/system.log | tail -n 20` should show the same lines with wall-clock times, so the drop can be matched to other events.
   - The desktop shows "Disk not ejected properly", `ls /Volumes` and `mount` no longer list the drive, and no copy hangs: it ends with an error.
5. Unplug and replug the drive by hand: expect `connection dropped, nothing answers on the port (unplugged or switched off) (RxDetect, portsc 000002a0)`, then `connected (U0, …)` and a new mount.
6. If the drive drops while still plugged in and does not come back on its own, plug it into a black (USB 2) port: a `connected` line there says the drive is alive; no line says it is hung or without power. Then try the official 5 A supply, a powered USB 3 hub, or another cable, and compare the time to the first drop.

Not tested on hardware: all of the above. The warm-reset backoff, over-current handling and log rate limits are tested on the Mac (`cd tools/pi5fix-host && cargo test`); the connect, drop and unplug lines, the unmount and the desktop notice are tested in QEMU (`make test-pi5fix`). QEMU's xHCI never reports SS.Inactive, Compliance, CEC or over-current.

## The Wyse 5070: xHCI as a PCI function with MSI-X

Stage 2 item 2 of `PLAN.md`. The 5070's USB 3 controller is not behind a Raspberry Pi bus bridge but
an ordinary PCI function: class 0x0C0330, Gemini Lake `8086:31a8`, reached through the ECAM window the
kernel already has (`src/pci.rs`, `Ecam`). `src/usb/xhci_pci.rs` is the front end that finds it and
hands its BAR0 to the same driver the Pi uses; `src/usb/xhci.rs` grew the interrupter support it
needs. Sources: xHCI 1.2 sections 4.17 (interrupters and event rings), 5.3.2 (HCSPARAMS1.MaxIntrs),
5.5 (runtime register space), 5.5.2 (IMAN, IMOD, ERSTSZ, ERSTBA, ERDP), 6.2.2 (slot context,
Interrupter Target in dword 2 bits 23:16), 6.4.1 (TRB flags, Interrupter Target in bits 23:22) and
7.1 (legacy support); PCI Express 6.0 sections 6.1.1 (command register), 6.8.1.3 (64-bit BARs) and
6.8.2.3 (MSI-X table and function mask). No Linux source was consulted.

What the front end does, once, on the core that brings the bus up:

1. `xhci_pci::functions(&pci)` picks every function with class 0x0C/0x03 and programming interface
   0x30 or 0x80. 0x80 is the same controller with the firmware's legacy interface attached.
2. `enable` sizes BAR0 (the scan already did, with decoders off), switches memory decode and bus
   mastering on and INTx off, and returns `(address, size)`. A function with no assigned memory BAR0
   is refused with nothing written.
3. The BAR is used at its own address: the x86 kernel's identity map covers it, and the processor
   maps device memory uncached, so no mapping call is needed.
4. `Xhci::open(base, Bus::DIRECT, Kernel, interrupters)` runs the same reset, legacy hand-off, ring
   setup and No-Op probe the Pi runs. `legacy_handoff` walks the supported-protocol list and takes
   the BIOS/SMI ownership bit before the reset, as it always did.
5. `program_msix` writes one entry per interrupter, each carrying the message the caller's closure
   returned for that interrupter, then clears the function mask. If there is no MSI-X, or its table
   BAR was never assigned, `program_msi` falls back to one MSI message and one interrupter; with
   neither capability the controller is not attached.

**Interrupters.** The count is `min(HCSPARAMS1.MaxIntrs, MSI-X table entries, cores)`, never zero.
Each interrupter gets its own event ring, its own Event Ring Segment Table and its own consumer
pointer, at `RTSOFF + 0x20 + 32n` (ERSTSZ +0x08, ERSTBA +0x10, ERDP +0x18, IMAN +0x00, IMOD +0x04).
Interrupter 0 keeps command completions and port status changes, which are what the core that owns
the controller waits on; every other interrupter takes transfer events. A slot's transfers report to
`1 + (slot * 0x9E3779B1 >> 8) % (interrupters - 1)`: one multiply, no table, and consecutive slot
numbers spread over the interrupters the way the controller hands them out. The slot context's dword
2 carries that interrupter, and every TRB the slot queues repeats it in bits 23:22, so the completion
of a transfer is raised on the core that owns the slot's MSI-X entry. A control transfer waits on its
own slot's interrupter only, and `service_interrupter(n)` drains interrupter `n` on whichever core
the message names, under the lock the caller holds. No core reaches into another's ring.

**Moderation.** Interrupter 0 gets IMOD 0. Every other interrupter gets 40 us with an 8-event counter:
a bulk completion is reported up to 40 us later (about 0.1% of a 40 ms frame) and the core takes one
interrupt per 40 us instead of one per transfer, which on a 200 MB/s disk at 4 KiB per transfer is
50 000 interrupts a second down to 25 000. A front end that knows a slot carries a HID device calls
`set_moderation(n, 0)` for that interrupter, because a keystroke must not wait.

**DMA on x86.** `src/dma.rs` calls `cpu::dsb_sy()` in `publish`, `copy_in` and `copy_out`; the x86
processor layer's `dsb_sy` is a compiler fence only, and `src/arch/x86_64/cache.rs` makes every
cache-maintenance call a no-op, because x86 main memory is coherent for bus masters and the
register writes that start a transfer are volatile MMIO stores that already order against the TRB
stores. Nothing in `src/dma.rs` needed changing; the driver now reaches it through the `Dma` trait
(`Xhci::open` takes `Kernel`, the pool), which is also what lets the host tests run the same code
against a byte array.

**What is wired and what is not.** The front end and the driver compile in the wyse build
(`make BOARD=wyse`), and the host crate `tools/xhcipci-host` checks the finding, BAR sizing, command
register, MSI-X programming order, interrupter count, slot spread and register offsets against fake
config space and a fake table. `usb::controllers` for wyse is still a stub: the ECAM window, the
interrupt layer's `msi(core, handler)` and `pick_core()` arrive with their own stage 2 steps, and
until they do the kernel has no bus to attach the controller to. The Pi builds are unchanged: they
call `Xhci::new`, which is `open` with `Bus(offset)`, `Kernel` and one interrupter.
