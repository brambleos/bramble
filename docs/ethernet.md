# Wired Ethernet

Bramble drives the wired port on three boards. All three are written and their pure parts are tested on the Mac (`make test-eth`), but none has run on real hardware yet.

| Board | Chip | How it is reached | Code |
|---|---|---|---|
| Pi 3B | LAN9514 (USB 0424:ec00, 10/100) | behind the chip's own hub on the DWC2 controller | `src/usb/lan`, `src/usb/net.rs` |
| Pi 3B+ | LAN7515 (USB 0424:7800, gigabit) | behind the chip's own hub on the DWC2 controller | `src/usb/lan`, `src/usb/net.rs` |
| Pi 5 | Cadence GEM in RP1 with a Broadcom BCM54213PE PHY over RGMII | RP1's PCIe window | `src/net/gem` |
| Pi 4 | GENET | not written | |

The same USB code should also run LAN9500, LAN9500A and LAN7800 USB dongles on any board, since they use the same registers; that is untested too.

## What every port shares

- **Name.** Each port registers as a `net::Device` and takes the first free name from `eth0` to `eth3`. On the Pi 5 the RP1 port is probed before USB starts, so the built-in port is always `eth0` and a dongle becomes `eth1`. The USB path drives one network adapter at a time, as it did before.
- **Address.** DHCP runs exactly as for Wi-Fi and virtio, and a fixed address set in Settings or with `ifconfig eth0 ADDRESS/PREFIX` is kept the same way.
- **Link.** Each driver reads the PHY over MII once a second, prints `eth0: link up, 1000 Mb/s, full duplex` or `eth0: link down`, and tells the stack, which restarts DHCP on the next link up.
- **Speed.** `ifconfig` shows a `media` line, System Information shows a Speed row, and Settings → Network shows Speed under the Ethernet heading, all from `Device::speed`.
- **MAC address**, first usable one wins (`net::pick_mac`):
  1. The adapter's own: the address registers if the chip loaded them from its EEPROM or OTP, else the EEPROM read directly.
  2. The board's: the firmware's board MAC tag (mailbox property 0x00010003). On the Pi 3B and 3B+ only the first USB vendor adapter gets it, since it belongs to the built-in port; on the Pi 5 the RP1 port asks for it first.
  3. Made from the board serial (mailbox property 0x00010004): `ba:27:eb` plus the serial's low 24 bits, with the third byte raised by the port number. This is Raspberry Pi's `b8:27:eb` prefix with the locally administered bit set, so it is stable across boots and cannot clash with a real Raspberry Pi address.
  4. A fixed locally administered address, `02:42:72:61:6d:02`.

  The boot log says which source was used ("from the adapter", "from the firmware", "made from the board serial", "fixed"). The firmware's device tree `local-mac-address` is not read; the mailbox tag gives the same number.

## Routing with Ethernet and Wi-Fi

Interfaces are ranked wired first (names starting with `eth`), then in the order they registered (`src/net/route.rs`, tested on the Mac).

- A new connection picks the first ranked interface that is up and has an address: on the same subnet if one fits, otherwise the first one with a router. With both up, that is Ethernet.
- Pull the cable and `eth0` goes down, loses its address, and the next connection goes out over Wi-Fi. Plug it back in, DHCP runs again, and new connections go over Ethernet again.
- Traffic that already has a source address leaves by the interface that owns it. An SSH session opened to the Wi-Fi address keeps working when the cable goes in, and replies never leave with the wrong address.
- DNS servers come from the same ranking, so the wired network's servers are asked first.
- `ip route`, `ifconfig`, System Information and Settings list the interfaces in this order.

## LAN9514 and LAN7515 (Pi 3B, Pi 3B+)

`usb::configure` recognises the vendor and product IDs, takes the first bulk IN and bulk OUT endpoints of the vendor-specific interface, and hands them to `Bus::lan_start`. The interrupt endpoint is not used; the link is polled.

- **Registers.** Every chip register is a 32-bit little-endian value read with a vendor IN request 0xA1 and written with a vendor OUT request 0xA0, the register offset in `wIndex`. The PHY sits behind the chip's MII access and data registers.
- **Start.** Lite reset (`HW_CFG.LRST`), then clear the endpoint halts, reset the PHY through `PMT_CTL` and wait for it to be ready. Write the MAC address, set the burst cap, turn on burst cap, multiple Ethernet frames per bulk-in transfer and NAK-when-empty, accept frames for this address, broadcasts and multicasts, and turn on the receiver and transmitter. On the LAN95xx the port LEDs are switched from GPIO to link and activity; on the LAN78xx `HW_CFG` LED0 and LED1 are enabled and the receive and transmit FIFOs are switched on (`FCT_RX_CTL`, `FCT_TX_CTL`).
- **PHY.** Reset through `BMCR`, advertise only what `BMSR` and the extended status say the PHY can do, restart autonegotiation. Each second: read `BMSR` twice (the link bit latches low), then resolve the speed from the common bits of `ANAR`/`ANLPAR` and, for gigabit, the 1000BASE-T control and status registers. Without autonegotiation the PHY's parallel detection result is used, half duplex. On the LAN95xx the MAC's full-duplex bit is changed to match, with receive and transmit stopped for the change.
- **Receive.** One bulk IN transfer of up to 16 KB is outstanding in a 20 KB DMA buffer; the burst cap is set to 16 KB so a burst never crosses a transfer. `frames::unpack` walks the frames in it:
  - LAN95xx: a 4-byte status word, the frame length in bits 29:16 including the 4-byte FCS, error summary in bit 15, filter fail in bit 30.
  - LAN78xx: three command words (10 bytes), the length in bits 13:0 without FCS because the MAC strips it, receive error in bit 22.

  Each frame starts on a 4-byte boundary. Frames with errors are counted and dropped; a zero length or a frame running past the data ends the walk.
- **Transmit.** Frames waiting in the queue are packed into one bulk OUT transfer of up to 8 KB, each with two 4-byte command words and padded to 4 bytes:
  - LAN95xx: first and last segment bits and the length in command A, the length again in command B.
  - LAN78xx: the length and "insert FCS" in command A, zero in command B.
- **Checksum offload** is not used; the stack computes its own checksums.

## RP1 GEM (Pi 5)

RP1's registers appear through the PCIe window the kernel already sets up for USB: the MAC at 0x1F_0010_0000 and RP1's Ethernet glue (`ETH_CFG`) at 0x1F_0010_4000. RP1 sees system memory at an offset that `pcie::rp1_dma_offset` reports; every address given to the MAC is a CPU address plus that offset.

- **Memory.** From the non-cacheable DMA pool: 128 receive and 64 transmit descriptors of 16 bytes (64-bit addressing, the upper half in the queue's upper-base register), and 1536-byte buffers for each. If the pool sits above 4 GiB on RP1's side and the MAC lacks 64-bit DMA, or the buffers straddle a 4 GiB boundary, the port stays off with a message.
- **MAC setup.** Stop, clear statistics, clear status and mask every interrupt. Bus width from design config 1, MDC at pclk/128, FCS removed on receive, 1536-byte frames. DMA: 64-bit descriptors, 1536-byte receive buffers, discard when no buffer, full packet buffers, INCR4 bursts. Each priority queue that design config 6 says exists gets a dummy descriptor (receive: owned, wrap; transmit: used, wrap) so it never runs.
- **Glue.** `ETH_CFG.CONTROL` memory power-down is cleared. `CLKGEN` is enabled, not killed, follows the MAC's speed (override off), and does not add its own transmit clock delay.
- **PHY.** Address 1 is tried first, then 0 to 31, by reading the ID registers over MDIO. The PHY is reset, autonegotiation restarted as above. For a Broadcom PHY (ID1 0x0143 or 0x600D) the PHY adds both RGMII clock delays: receive skew in the auxiliary control misc shadow (register 0x18, shadow 7, bit 8) and the GTXCLK delay in shadow 0b00011 of register 0x1C (bit 9). This layout is from the B50610 datasheet; Broadcom does not publish the BCM54213PE's, so it is assumed the same family layout.
- **Link.** Each second: MII as above, else RP1's in-band RGMII status, else parallel detection. The MAC's speed, duplex and gigabit bits follow the link; for half duplex "ignore receive errors in the IPG" is set.
- **Receive.** The ring is walked from the last position; a descriptor the MAC has handed back (bit 0 of word 0) holds a whole frame when both start and end of frame are set, else it is a broken frame and dropped. The frame is copied out and the descriptor handed back.
- **Transmit.** A free descriptor is claimed, the frame copied into its buffer, length and "last buffer" set with "used" cleared, and transmit started. Completed descriptors are reaped in order; retry limit, AXI and late collision errors are counted.
- **Polling.** Interrupts stay off. The main loop polls every 1 ms while frames are moving and every 10 ms when idle.
- **Self-check.** Five seconds after the first link up the log shows frames received and the CRC, symbol, alignment and no-buffer counters. If no good frame arrived and errors did, it says the RGMII delays are likely wrong.

## Testing

- `make test-eth` runs the host tests in `tools/eth-host`, which build `src/usb/lan/frames.rs`, `src/net/gem/desc.rs`, `src/net/mii.rs`, `src/net/hwaddr.rs` and `src/net/route.rs` for the Mac: frame packing and unpacking for both chips (several frames per transfer, FCS, errors, filter fails, torn transfers, alignment), burst cap units, descriptor words, MDIO frames, speed and bus-width bits, the transmit ring against a model controller, MII autonegotiation results, MAC helpers and route choice.
- `make test-net BOARD=virt` and the Pi 3 QEMU board with a CDC Ethernet adapter still pass; QEMU has no model of these chips.

## Known risks

- **RP1 PHY reset and clocks.** RP1's documentation does not say which GPIO resets the PHY or how the Ethernet clocks are started; the driver relies on the firmware leaving them running, as it does for USB. If the PHY is held in reset the log says "no PHY answers on MDIO".
- **BCM54213PE delay registers** are assumed to match the B50610 layout. The self-check line tells whether frames arrive damaged.
- **LAN9514 LED register** is taken from the LAN950x datasheet (the LAN9514 datasheet describes the same Ethernet controller).
- **LAN7515** has no public datasheet; the LAN7800 datasheet is used, since the Ethernet part reports itself as a LAN7800.

## Documents used

Only vendor datasheets, public reference manuals and the IEEE standard were used. The Linux drivers (`smsc95xx`, `lan78xx`, `macb`) and Circle were not read.

- Microchip, *LAN9500/LAN9500i/LAN9500A/LAN9500Ai USB 2.0 to 10/100 Ethernet Controller*, DS00001875D: vendor requests, system control and status registers, MAC control, MII access, EEPROM, receive status and transmit command words, burst cap, LED and GPIO configuration.
- Microchip, *LAN9514/LAN9514i USB 2.0 Hub and 10/100 Ethernet Controller*, DS00002306A: USB IDs, hub and Ethernet controller arrangement on the Pi 3B.
- Microchip, *LAN7800 SuperSpeed USB 3.1 Gen 1 to 10/100/1000 Ethernet Controller*, DS00001992F: register map, receive filtering engine, FIFO controller, USB configuration, receive command words A/B/C, transmit command words A/B, MAC address filter, EEPROM and OTP.
- Raspberry Pi Ltd, *Raspberry Pi RP1 Peripherals* (1.1, 7 Nov 2023), sections 2.2 and 2.3 (address maps, PCIe mapping) and chapter 7 (Ethernet and the `ETH_CFG` registers).
- AMD/Xilinx, *Zynq-7000 Technical Reference Manual*, UG585, chapter 16 and appendix B.18 (GEM registers): descriptors, DMA, network control, configuration and status, PHY maintenance, statistics.
- AMD/Xilinx, *Zynq UltraScale+ Device Technical Reference Manual*, UG1085 (v1.8), Gigabit Ethernet controller chapter: 64-bit descriptors, upper queue base registers, priority queues.
- AMD/Xilinx, *Zynq UltraScale+ MPSoC Register Reference*, UG1087, GEM register pages (`network_control`, `network_config`, `network_status`, `dma_config`, `transmit_status`, `receive_status`, `int_status`, `int_disable`, `phy_management`, `spec_add1_bottom/top`, `module_id`, `designcfg_debug1/6`, queue pointer and upper base registers), read through the Internet Archive.
- Broadcom, *B50610 10/100/1000BASE-T Gigabit Ethernet Transceiver*, B50610-DS07-R: auxiliary control shadow registers, RGMII receive skew and GTXCLK delay.
- IEEE 802.3, clause 22 (MII management registers 0–10 and 15) and clause 28 annex 28B (autonegotiation priority).
- Raspberry Pi firmware mailbox property interface (public wiki): board MAC address and board serial tags.
- Raspberry Pi Ltd, *Raspberry Pi 3 Model B+ reduced schematics*: LAN7515 port LEDs.

## Hardware test steps

The kernels are `build/pi3/kernel8.img` (Pi 3B and 3B+) and `build/pi5/kernel8.img`. On the card's FAT partition they are `bramble-pi3.img` and `bramble-pi5.img`.

1. Rename the card's current `bramble-pi5.img` (or `bramble-pi3.img`) to `bramble-pi5.img.old`, copy the new kernel in under the original name, and eject the card. To go back, swap the names.
2. Connect the Ethernet port to a router or switch with DHCP. Leave `wifi.conf` as it is, so Wi-Fi joins too.
3. Boot. Log in on screen, over the serial console, or over SSH to the Wi-Fi address, and run `dmesg`. The first boot lines are also in `bramble/boot.log` on the card.

### Pi 5: what the log should show

```
eth0: RP1 GEM (module 0x..., N spare queues), PHY 600d84a2 at MDIO 1, 2c:cf:67:..:..:.. from the firmware
eth0: turned on the PHY's RGMII delays (receive now on, transmit now on)
eth0: link up, 1000 Mb/s, full duplex
dhcp: eth0 sent a discover (looking for a DHCP server)
dhcp: eth0 received an offer
dhcp: eth0 received an acknowledgement
net: eth0 2c:cf:67:..:..:.. 192.168.1.x/24 via 192.168.1.1
eth0: first 5 s: N frames in, 0 CRC, 0 symbol, 0 alignment errors, 0 dropped for want of buffers
```

The PHY ID, MAC prefix and whether the delay line appears may differ. Report any of these instead:

- `eth: RP1 is not reachable, wired Ethernet stays off`: the PCIe window to RP1 is not up; USB will be missing too.
- `eth: the Ethernet MAC in RP1 does not answer`: the register address or RP1's Ethernet clock is wrong.
- `eth: no PHY answers on MDIO (is it held in reset?)`: the firmware left the PHY in reset.
- `eth0: could not read the PHY's RGMII delay settings`, or `frames arrive damaged`: the delay set-up needs changing.
- No `link up` line with the cable in: note the port LEDs and the `dmesg` lines starting with `eth0`.

### Pi 3B and 3B+: what the log should show

```
usb: LAN95xx 10/100 chip id ec00 revision ....            (3B+: LAN78xx gigabit chip id 7800)
usb: network adapter eth0 (LAN95xx 10/100), b8:27:eb:..:..:.. from the firmware
eth0: link up, 100 Mb/s, full duplex                      (3B+: 1000 Mb/s)
dhcp: eth0 ...
net: eth0 b8:27:eb:..:..:.. 192.168.1.x/24 via 192.168.1.1
```

If the adapter line is missing, run `lsusb` and report the lines for 0424.

### Then, on either board

1. `ifconfig eth0`: an `inet` address, `media 1000 Mb/s, full duplex` (100 on the Pi 3B), RX and TX packets rising.
2. `ip route`: `default via ... dev eth0` listed before the `wlan0` one.
3. `ping -c 3` the router, `host example.com`, `wget -q -O - http://example.com/`.
4. Open System Information → Network and Settings → Network: Ethernet (eth0) connected, with its speed.
5. Fallback: with Wi-Fi joined too, run `ping -c 30 1.1.1.1` and pull the cable halfway through. Expect `eth0: link down`, a few lost pings, then replies over `wlan0`; `ip route` shows only the `wlan0` default. Plug it back in: `eth0: link up`, DHCP again, and `ip route` shows `eth0` first.
6. An SSH session opened to the Wi-Fi address before the cable went in should stay open throughout.

### The Wyse 5070: RTL8111 as a PCI function

`src/net/rtl8111/pci.rs` finds the NIC by vendor and device id (10EC:8168),
enables BAR2 - BAR0 is the I/O window and is left alone - with memory decode
and bus mastering on, I/O decode off and INTx disabled, and programs its
interrupt: MSI-X when the function has it, MSI otherwise. The RTL8111 exposes
MSI-X, so it gets one entry and one message from the caller's `pci::Message`.

`Window` is the driver's `Regs` over BAR2 with volatile accesses at BAR +
offset. `PoolDma` is the driver's `Dma` over the caller's page allocator, with
physical equal to virtual on the identity map; `fence` is a `SeqCst` compiler
fence, since the volatile MMIO store that rings the doorbell already orders on
x86 and what is needed is that the descriptor stores are not moved past it.

`tools/pcifront-host` checks the front end against a fake config space: it picks
the 8168 and not an 8139 in the same bus, it reads BAR2 and refuses BAR0, the
command register ends memory and bus master on with I/O and INTx off, MSI-X is
preferred over MSI, and a function with neither capability is refused rather
than brought up without an interrupt.
