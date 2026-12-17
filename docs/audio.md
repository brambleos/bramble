# Sound

Bramble mixes sound in the kernel and sends it to one output at a time. Apps open streams through system calls; the shell has `play` (also `aplay` and `afplay`) and `sound`; System Settings has a Sound pane; the menu bar has a volume item; the keyboard's mute and volume keys work everywhere.

| Output | Boards | State | Code |
|---|---|---|---|
| USB Audio Class 1 speakers and headsets | all, on xHCI (Pi 4, Pi 5, QEMU virt) and DWC2 (Pi 3B) | done; tested end to end on QEMU virt and raspi3b, not on hardware | `src/usb/audio.rs`, `src/usb/uac.rs`, isochronous code in `src/usb/xhci.rs` and `src/usb/dwc2.rs` |
| USB Audio Class 2.0 DACs, headsets, speakers and USB-C adapters | Pi 4, Pi 5, QEMU virt (xHCI); declined on the Pi 3B with a log line | written; descriptor parsing, clock and volume requests, feedback and packet sizing tested on the Mac (`make test-audio-host`). QEMU has no UAC2 device, so not run end to end; not run on hardware | `src/usb/audio.rs`, `src/usb/uac.rs`, isochronous OUT and feedback IN in `src/usb/xhci.rs` |
| HDMI and headphone jack through the firmware's audio service (VCHIQ) | Pi 3B, Pi 4 | written; tested on the Mac against a fake VideoCore (`make test-hdmi`), not run on hardware; QEMU has no VideoCore | `src/vchiq/`, `src/sound/vcaudio.rs`, `src/sound/vcmsg.rs` |
| Headphone jack (PWM, own driver) | Pi 3B | written, not run on hardware; QEMU has no PWM block. Used only when the firmware's audio service does not answer | `src/sound/pwm.rs`, `src/sound/pwmfmt.rs`, `src/sound/bcmdma.rs` |
| HDMI (own driver) | Pi 3B, Pi 4 | not done: the screen's audio formats are read and logged, the IEC 60958 framing is written and tested on the Mac, but the VC4 and BCM2711 HDMI audio registers are not publicly documented. The firmware's audio service is used instead | `src/sound/hdmi.rs`, `src/sound/iec958.rs`, `src/sound/edid.rs` |
| HDMI (own driver) | Pi 5 | written; register sequences, DMA ring, DDC EDID read and clock maths tested on the Mac against a fake register, DMA and DDC model (`make test-audio-host`). QEMU has no BCM2712, so not run end to end; not yet run on hardware | `src/sound/hdmi5.rs`, `src/sound/bcm2712.rs`, `src/sound/fdt.rs`, `src/sound/iec958.rs` |
| Headphone jack | Pi 5 | the Pi 5 has none | |

Without an output, sound is still mixed at real-time speed and dropped, so apps that wait for their sound to finish do not hang. System Settings → Sound then says so in place of the output list, with the board's reason and what to plug in (on a Pi 5 whose HDMI audio did not start: "No sound output. The Raspberry Pi 5 has no headphone jack, and HDMI sound didn't start (see dmesg). Plug in USB speakers, a USB headset or a USB sound adapter."), the menu bar's volume popover shows "No sound output" and "Plug in USB speakers or a headset", and `sound` prints the same reason. A USB audio device that was found but could not be used is named under it with the reason, until it is unplugged.

## Sources

Only public documents and BSD-licensed source were used. No Linux, Circle, QEMU or other GPL-only source was read or downloaded; the Broadcom VCHIQ files listed below are dual-licensed BSD/GPL and were used under their BSD terms.

- Broadcom, *BCM2835 ARM Peripherals* (2012) and the Raspberry Pi *BCM2837 ARM Peripherals* revision: PWM controller (chapter 9: CTL, STA, DMAC, RNG1/2, FIF1, serialiser and M/S modes), DMA controller (chapter 4: control blocks, TI fields, PERMAP, DREQ 5 for PWM, the bus address map with the 0xC000_0000 uncached alias), GPIO alternate functions (chapter 6: GPIO 40 and 41 ALT0 are PWM0 and PWM1), and the general-purpose clock registers (chapter 6.3: password 0x5A, clock sources, PLLD = 6, MASH and integer divisor).
- Raspberry Pi firmware wiki, *Mailbox property interface*: set clock rate (0x00038002) with clock id 10 for PWM, get clock rate, and get EDID block (0x00030020).
- Raspberry Pi Ltd, *RP1 Peripherals* (2023 draft): checked for Pi 5 audio. RP1 has PWM and I2S blocks but no HDMI, and the Pi 5 has no headphone jack, so nothing in it gives the Pi 5 a sound output without a USB device.
- Raspberry Pi 3B reduced schematics: the 3.5 mm jack is fed from GPIO 40 and 41 through an RC filter.
- IEC 60958-1 and IEC 60958-3 (consumer digital audio interface): 32-slot subframes with B/M/W preambles, 24-bit audio, validity, user, channel status and even parity bits, and the 192-frame channel status block with the consumer sample-rate and word-length codes. The standard is sold, not free; the parts used are those reproduced in public descriptions of S/PDIF.
- HDMI 1.4 and CTA-861 (as published in their public summaries): audio clock regeneration with the recommended N values (4096 at 32 kHz, 6272 at 44.1 kHz, 6144 at 48 kHz) and CTS = f_TMDS × N / (128 × f_s); the audio InfoFrame (type 0x84, version 1, length 10, checksum); the CTA-861 EDID extension with its audio data block and 3-byte short audio descriptors.
- USB-IF, *Universal Serial Bus Specification* 2.0: isochronous transfers, bInterval at full and high speed, split transactions and the 188-byte limit for a full-speed isochronous OUT start-split in one microframe.
- USB-IF, *Device Class Definition for Audio Devices* 1.0 and *Audio Data Formats* 1.0: AudioControl and AudioStreaming descriptors, Type I PCM format, Feature Unit mute and volume (SET_CUR, GET_MAX in 1/256 dB), and the endpoint sampling-frequency control. 
- USB-IF, *Device Class Definition for Audio Devices* 2.0 and *Audio Data Formats* 2.0: the interface protocol 0x20, clock source (bmAttributes, bmControls with the frequency and validity controls), clock selector and clock multiplier descriptors, the input terminal's bCSourceID, the class-specific AS interface (bTerminalLink, bFormatType, bmFormats bit 0 for PCM, bNrChannels), the Type I format descriptor (bSubslotSize, bBitResolution), the class-specific AS isochronous endpoint, the Feature Unit's 4-byte bmaControls with 2-bit fields (11 = host programmable), the CUR and RANGE requests (wValue = control selector and channel, wIndex = entity and interface), parameter block layouts 1 to 3 (RANGE = wNumSubRanges then MIN, MAX, RES), the sampling frequency in Hz as a 4-byte layout 3 control on the clock source, clock selector CUR as the selected pin, and volume in 1/256 dB with 0x8000 meaning silence.
- USB-IF, *Universal Serial Bus Specification* 2.0, section 5.12.4.2: the feedback value Ff in 10.14 format in 3 bytes at full speed (samples per 1 ms frame) and 16.16 in 4 bytes at high speed (samples per 125 µs microframe), and the endpoint usage bits in bmAttributes (01 = feedback endpoint); high-speed isochronous bInterval as 2^(bInterval-1) microframes.
- Intel, *eXtensible Host Controller Interface for Universal Serial Bus* 1.2: Isoch TRBs (type 5) with Start Isoch ASAP, isochronous OUT endpoint contexts (type 1), interval encoding, Stop Endpoint and Set TR Dequeue Pointer, and the completion codes for ring underrun (14), missed service (23) and stopped (26 to 28); for UAC2, isochronous IN endpoint contexts (type 5), the Transfer Event's residual length for IN transfers, and ring overrun (15).
- Raspberry Pi documentation, *config.txt* legacy video options: `hdmi_drive=2` selects HDMI mode ("sound will be sent if supported and enabled"), `hdmi_drive=1` DVI mode with no sound.
- Pi 5 HDMI audio: a facts-only specification of the BCM2712 HDMI audio path (device-tree lookup, register offsets and fields, the MAI, audio packet, clock regeneration and InfoFrame sequence, the 40-bit DMA channel layout and DREQ cell, the audio clock gate and the DDC controller) written by a separate reader from a clean-room reading of the Raspberry Pi kernel tree. Only that specification was used for the Pi 5 driver; no kernel, Circle or other GPL source, and no device-tree source file, was read for it. Register and field names in the code name hardware only.
- VESA *Enhanced Display Data Channel* (E-DDC): the EDID at I2C address 0x50 in 128-byte blocks and the segment pointer at address 0x30 for blocks past the first 256 bytes. VESA EDID 1.3/1.4: the 18-byte detailed timing descriptor (pixel clock in 10 kHz units) and the monitor name descriptor (tag 0xFC).
- Raspberry Pi documentation, Raspberry Pi 5 board description: HDMI0 is the micro-HDMI port next to the USB-C power socket.
- DWC2 (Pi 3B USB): no public Synopsys databook exists. The isochronous path uses only the host-channel fields the existing driver already used for interrupt endpoints (endpoint type, odd-frame bit, split control, frame number); the endpoint type value is the USB 2.0 encoding.

### VCHIQ and the firmware's audio service

Only BSD-licensed copies were read; Linux's copy of VCHIQ was not looked at. No code was copied: the structures, message numbers and constants below were taken from these files and the Rust was written from them.

| Source | Licence | Used for |
|---|---|---|
| FreeBSD `sys/contrib/vchiq/interface/vchiq_arm/vchiq_core.c`, `vchiq_core.h`, `vchiq_cfg.h`, `vchiq_if.h`, `vchiq_2835_arm.c`, `vchiq_arm.c`, `vchiq_shim.c`, `vchiq_kern_lib.c` (Copyright (c) 2010-2012 Broadcom) | dual BSD-3-Clause or GPL-2.0, used under BSD-3-Clause | slot zero and shared state layout, magic and versions (8, minimum 3), `vchiq_init_slots`, message ids and types, the stride rule, padding, the slot and recycle queues, remote events, CONNECT, OPEN/OPENACK/CLOSE, PAUSE and REMOTE_USE, 1 + 2 × 32 slots and 64 fragments, handing the slots over on mailbox channel 3 |
| FreeBSD `sys/contrib/vchiq/interface/vchiq_arm/vchiq_kmod.c` (Oleksandr Tymoshenko) | BSD-2-Clause | the doorbell block at bus 0x7E00B840 (BELL0 read, BELL2 at +8 rings the VideoCore) |
| FreeBSD `sys/arm/broadcom/bcm2835/bcm2835_audio.c` (Oleksandr Tymoshenko) and `bcm2835_vcbus.c` (Kyle Evans) | BSD-2-Clause | audio service use (OPEN, CONFIG, CONTROL, WRITE, COMPLETE, underrun flag), and the VideoCore view of ARM memory on BCM2837 and BCM2711 (first GiB at bus 0xC0000000) |
| NetBSD `sys/external/bsd/vchiq/dist/interface/vchiq_arm/vchiq_2835_arm.c` and `vchiq_core.h` (Broadcom, same dual licence) | used under BSD-3-Clause | the same handover, checked against FreeBSD |
| NetBSD `vchiq_kmod_netbsd.c` (The NetBSD Foundation) | BSD-2-Clause | DOORBELL0 to DOORBELL3 offsets, writing 0 to DOORBELL2 |
| NetBSD `sys/arch/arm/broadcom/bcm2835_vcaudio.c` (Jared D. McNeill) and `bcm2835_vcaudioreg.h` (Broadcom Europe) | BSD-2-Clause, BSD-3-Clause | 48 kHz stereo 16-bit set-up, the cookies "BCMA" and "DATA", WRITE followed by the samples in pieces no bigger than `max_packet`, two blocks queued before START, destinations 0 auto, 1 headphones, 2 HDMI |
| NetBSD `sys/arch/evbarm/rpi/vcprop.h` (The NetBSD Foundation) and `vcprop_subr.c` (Michael Lorenz) | BSD-2-Clause | the property tag `VCPROPTAG_VCHIQ_INIT` = 0x00048010 with one word, the slots' bus address (`rpi_vchiq_init`) |
| raspberrypi/userland `interface/vmcs_host/vc_vchi_audioserv_defs.h` (Copyright (c) 2012, Broadcom Europe Ltd) | BSD-3-Clause | the "AUDS" service, version 2 (minimum 1), message types 0 to 8 and their 20-byte layout, the 16-bit COMPLETE count with bit 30 for underrun |

How it works:

- **Slots.** `src/vchiq/link.rs` is plain Rust with no hardware access (the kernel and the host tests share it). The kernel (`src/vchiq/mod.rs`, Pi 3B and Pi 4 only) takes 33 slots of 4 KiB and 64 fragments of 128 bytes from the non-cacheable DMA pool, fills slot zero as the ARM ("slave") side, and gives the VideoCore 15 data slots and a sync slot on each side. The slots' bus address (physical address with the 0xC0000000 alias) goes to the firmware with property tag 0x00048010; if that tag is not answered, it is written to mailbox channel 3 as the BSD drivers do. The driver then waits up to 100 ms for the VideoCore to mark its side initialised, sends CONNECT and waits up to 250 ms for the answer.
- **No interrupts.** The ARM side's events are never armed, so the VideoCore never rings the ARM doorbell; the sound poll in the main loop (every 8 ms while sound plays) reads the VideoCore's write position. The driver rings BELL2 only when the VideoCore has armed its own trigger or recycle event.
- **Checks.** A slot number from the firmware outside its side, a message running past its slot or past the write position, or a write position that goes backwards stops the link with a `vchiq: stopped: ...` line; sound then reports the service gone and drops the HDMI and headphone outputs. Messages for ports that never opened are counted and dropped; an OPEN from the firmware is answered with CLOSE; REMOTE_USE is answered with REMOTE_USE_ACTIVE and PAUSE with PAUSE.
- **Audio service.** `src/sound/vcmsg.rs` (plain Rust, host-tested) builds and reads the messages and runs the player; `src/sound/vcaudio.rs` is the kernel glue. After OPEN, the service is told CONFIG 2 channels, 48 kHz, 16-bit and CONTROL volume 0 dB (the mixer does volume) with the destination, then gets WRITE messages of 960 frames (20 ms) followed by the samples in two pieces of 1920 bytes. START goes after two packets. Up to 8 packets (160 ms) are kept queued; each COMPLETE frees what it reports. An underrun COMPLETE means the firmware is empty, so the queue count is reset and refilled. If no COMPLETE comes for 1 s while playing, the driver assumes it lost them and sends more. After 2 s of silence it sends STOP.
- **Outputs.** Two outputs are registered with the mixer: `hdmi` (named after the screen from the EDID, else "HDMI") and `headphones` ("Headphones"), both at 48 kHz, so both appear in `sound` and in System Settings → Sound beside USB devices. The first registered is the default: HDMI when the EDID's CTA-861 extension says the screen takes basic audio or 2-channel PCM, else the headphone jack. A plugged USB device still wins, and a chosen output is kept. Switching between HDMI and the jack sends STOP, then CONFIG and CONTROL with the new destination, then START.
- **Pi 3B.** When the firmware's service answers, the PWM headphone driver is not started (both would drive GPIO 40 and 41); when it does not, the PWM driver is used as before.

Boot log on a Pi 3B or Pi 4 with the service (bus address and screen name vary):

```
hdmi: DELL U2415 takes PCM 2 ch at 32/44.1/48 kHz, 16/20/24-bit
vchiq: the VideoCore took 15 + 15 slots of 4 KiB at bus address 0xc1a00000 through VCHIQ init tag 0x48010 (answer 0x0)
vchiq: connected, protocol version 8
vchiq: service AUDS open on port 0, version 2
sound: HDMI and the headphone jack play through the firmware's audio service; HDMI by default (the screen takes audio)
sound: output is DELL U2415 at 48000 Hz
```

When sound plays and stops: `sound: firmware audio playing to HDMI` and, 2 s after the last sound, `sound: firmware audio stopped after N packets; U underruns, S stalls so far`.

Boot log on QEMU raspi3b, which answers the property tag but has no VideoCore:

```
vchiq: none: the firmware did not set up its side of the slots within 100 ms (handed over through VCHIQ init tag 0x48010 (answer 0x0)); expected on QEMU, which has no VideoCore
hdmi: audio output is off: the firmware's audio service did not answer, and the VC4 HDMI audio registers (MAI FIFO, audio packet and clock regeneration setup) are not in Broadcom's public BCM2835/BCM2837 documentation
```

On QEMU virt: `vchiq: none: QEMU virt has no VideoCore, so there is no firmware audio service; sound goes to USB devices`.

### Pi 5

The Pi 5 firmware has no VCHIQ audio service (the Pi 5 boots from its SPI EEPROM; the raspberrypi/userland VCHIQ audio definitions are deprecated; FreeBSD's VCHIQ driver matches only BCM2835 and BCM2711, and its BCM2712 review D43399 notes a different audio subsystem), so the kernel hands it no slot memory and plays HDMI sound itself.

How it works (`src/sound/hdmi5.rs` is the kernel glue; `src/sound/bcm2712.rs` and `src/sound/fdt.rs` are plain Rust shared with the host tests):

- **Finding the hardware.** The blocks come from the live device tree passed by the firmware: the `brcm,bcm2712-hdmi0` and `-hdmi1` nodes (their `status = "disabled"` is ignored, as the hardware is there without the KMS overlay), their `hdmi`, `hd`, `packet`, `rm` and `phy` registers by `reg-names` through the `soc` ranges, the `ddc` I2C controller, the `dmas` cell, the `brcm,brcm2711-dvp` clock node with its 108 MHz fixed clock, and the `brcm,bcm2712-hvs` node for the chip stepping.
- **Port.** HDMI0's hotplug bit is read first; HDMI1 is read only when HDMI0 has no screen. Nothing is read when the firmware reports no display.
- **EDID.** The Pi 5 firmware rejects the EDID mailbox tag, so the base block and up to three extensions are read over DDC: offset write, then four 32-byte reads per block, with the E-DDC segment pointer past 256 bytes and three tries per block. The blocks go to the same EDID parsing as on the other boards (name, audio formats, preferred mode). The display size chosen at boot is not changed.
- **Set-up, once at boot.** Checks that the firmware runs the link in HDMI mode (else it says so and suggests `hdmi_drive=2`), turns packet RAM on if needed, opens the 108 MHz audio clock gate for the port (read-modify-write of one bit), reads the stepping from the HVS version (C0 or D0, which picks the FIFO threshold layout), then writes the MAI reset, sample clock divider, control, format and thresholds, the MAI channel config and map, the audio packet config (block-start code 8), N and CTS, and the audio InfoFrame in packet slot 4. The DVP reset register, VID_CTL, the PHY and the firmware's AVI InfoFrame are never written.
- **Clock regeneration.** N is the HDMI value (6144 at 48 kHz, 6272 at 44.1 kHz). CTS = f_TMDS × N / (128 × fs), with f_TMDS read back from the PHY PLL (RM_OFFSET × 54 MHz / 2^21, divided by the VCO divider × 10) and snapped to the nearest CTA-861 clock within 0.1 %. If the readback is outside 20 to 600 MHz, the EDID's preferred timing is used when it matches the firmware's display size, else a clock guessed from that size, else 148.5 MHz; the boot log says which.
- **Framing.** IEC 60958 subframes from `iec958.rs`, 16-bit samples in bits 27:12, channel status in bit 30, software parity, and the block-start code changed from 1 to 8 to match the audio packet config (normal left 2, right 4). Nothing else uses the code: the Pi 3B and Pi 4 VCHIQ path sends plain PCM to the firmware.
- **DMA.** A 40-bit DMA channel from the `dmas` controller's `brcm,dma-channel-mask`, highest idle channel from 10 down to 6 (11 belongs to the firmware), paced by the DREQ in bits 4:0 of the `dmas` cell (10 for HDMI0, 17 for HDMI1), 128-bit reads and burst length 3 as the cell asks. Four control blocks of 20 ms (960 frames) loop over a ring in the non-cacheable DMA pool; each raises an interrupt.
- **Refills off core 0.** The channel's GIC interrupt is routed to the highest core that runs apps (core 3 on a Pi 5). That core takes it between app time slices, in its idle wait and while parked, and refills the period that just played from the mixer. Core 0's loop only starts the channel (with framed silence) when sound begins and stops it 2 s after the last sound. If no interrupt arrives for 250 ms, the output is dropped with a log line instead of stalling sound.
- **Output.** Registered as `hdmi`, named after the screen (else "HDMI"), at 48 kHz (44.1 kHz if the EDID lists 44.1 but not 48). A USB device still wins and a chosen output is kept. A screen whose EDID shows no audio is still listed, but only used when chosen.

Boot log on a Pi 5 (screen name, clock and addresses vary):

```
display: DELL U2415 on HDMI0, EDID read over DDC (2 blocks): preferred mode 1920x1200 at 60 Hz (154.00 MHz), takes sound
hdmi: DELL U2415 takes PCM 2 ch at 32/44.1/48 kHz, 16/20/24-bit
hdmi: HDMI0 pixel clock 148.500 MHz, read back from the PHY PLL (RM_OFFSET 0x6e00000, VCO divider 2: 148500000 Hz)
hdmi: HDMI0 audio ready for DELL U2415 at 48000 Hz: MAI at 0x107c720000 (D0, HVS version 0x54), audio clock 108 MHz, gate opened, DMA channel 10 DREQ 10 (GIC 122, CPU interface mask 0x8), 4 x 20 ms periods refilled on core 3
vchiq: none: the Pi 5 firmware has no VCHIQ, so there is no firmware audio service; HDMI audio uses Bramble's own driver
sound: output is DELL U2415 at 48000 Hz
```

When sound plays and stops: `hdmi: HDMI0 audio playing to DELL U2415 at 48000 Hz` and, 2 s after the last sound, `hdmi: audio stopped; N periods, I DMA interrupts on core 3, U MAI underruns, F overflows, L late, E DMA errors so far`. Each failure names its step: `hdmi: device tree: ...`, `hdmi: audio output is off: the firmware drives HDMI0 in DVI mode ...`, `... DMA set-up failed: ...`, `... MAI set-up failed: packet RAM slot 4 did not start sending the audio InfoFrame ...`, `display: the firmware's EDID request failed and the DDC read from HDMI0 failed too: the screen did not acknowledge the DDC offset write`.

Points the specification marks as uncertain, and what the driver does: bit 24 of CRP_CFG is set and software CTS goes to both CTS registers; the block-start code is assumed to be matched against bits 3:0 of the left word; WHOLSMP, CHALIGN, BIT_REVERSE and FORMAT_REVERSE are set as given; the PLL readback assumes the firmware programs the PLL the usual way, so it is range-checked; MODE_HDMI is never set on top of a firmware DVI link; the DDC controls set the interrupt-enable bit with the interrupt left masked, and retry on NACK or timeout in case the firmware uses the bus.

Other built-in options: **I2S** through RP1's I2S block (in the *RP1 Peripherals* document) would need an RP1 DMA driver and a codec driver for the board; **USB** works on every board.

### What is not publicly documented

These are logged at boot and left out rather than guessed:

- **Pi 3B HDMI audio registers.** The VC4 HDMI block's audio registers (MAI FIFO, MAI control and format, audio packet configuration, clock regeneration registers) are not in the BCM2835 or BCM2837 PDF, so HDMI sound goes through the firmware's audio service instead. If that service does not answer, the boot log says `hdmi: audio output is off: the firmware's audio service did not answer, and the VC4 HDMI audio registers (MAI FIFO, audio packet and clock regeneration setup) are not in Broadcom's public BCM2835/BCM2837 documentation`.
- **Pi 4 HDMI audio registers.** BCM2711 has no public peripheral manual for its HDMI block, so the Pi 4 uses the firmware's audio service. The Pi 5 driver works from the clean-room specification credited above.
- **The VCHIQ handover on real firmware.** The BSD drivers write the slots' address to mailbox channel 3; NetBSD also defines property tag 0x00048010 for it. Which one current firmware prefers is not written down anywhere public, so the driver tries the tag and falls back to the channel. The boot log says which was used.
- **PWM clock registers.** The BCM2835 PDF documents the general-purpose clocks but not the PWM clock (CM_PWMCTL, CM_PWMDIV). The driver asks the firmware to set the PWM clock (mailbox clock id 10) and only falls back to writing CM_PWMCTL and CM_PWMDIV at clock manager offsets 0xA0 and 0xA4, the values widely quoted in published errata for the PDF. The boot log says which way the clock was set.
- **Which PWM channel is left.** Nothing public says whether PWM0 (GPIO 40) or PWM1 (GPIO 41) is the left channel of the jack. The driver sends left on channel 2 (`FIRST_IS_LEFT = false` in `src/sound/pwm.rs`); the hardware test below checks this.

The EDID read on the Pi 3B and Pi 4 works through the documented mailbox tag (the Pi 5 reads it over DDC, above), so the boot log names the screen and the audio formats it accepts (`hdmi: DELL U2415 takes PCM 2 ch at 32/44.1/48 kHz, 16/20/24-bit`), which is what an HDMI driver would need.

## The mixer

- **Streams.** Up to 16 at once. Each has its own rate (4 kHz to 192 kHz), 1 or 2 channels and a queue of half a second (at least 4096 frames). A process's streams close when it exits.
- **Rate conversion.** A windowed-sinc polyphase filter (64 phases, 16 taps at or above the output rate, up to 64 when downsampling, Blackman window, 32.32 fixed-point position) converts each stream to the output's rate. Equal rates pass straight through.
- **Volume and mute.** Master gain is volume squared, so the slider feels even. Changes ramp over one block instead of clicking. Mute holds gain at zero without losing the volume.
- **Output choice.** The chosen output if it is connected, else a USB device, else the first output. Plugging in USB speakers moves sound to them; pulling them out moves it back. On a Pi 3B or Pi 4 with the firmware's audio service the first output is HDMI when the screen takes audio, else the headphone jack. On a Pi 5 HDMI is the first output unless the screen's EDID shows no audio; then it is used only when chosen.
- **Settings.** Volume, mute, the chosen output, "Play sound on startup" and the alert sound are kept in the desktop preferences file (`volume = 0.750`, `mute = off`, `sound output = usb:46f4:0002`, `startup sound = on`, `alert sound = chime`). The service re-reads them when the preferences change.
- **Sounds.** The startup sound and the four alerts (Chime, Ping, Pop, Bloom) are synthesised from bell-like partials at boot; no recordings are shipped.

## USB audio

The driver takes the first AudioStreaming interface with a 1 or 2 channel PCM OUT endpoint, preferring 16-bit, stereo, then 48, 44.1, 96 and 32 kHz. It unmutes the Feature Unit, sets its volume to 0 dB (or the device's maximum if that is lower), selects the alternate setting only while something plays, sets the sampling frequency when the endpoint has that control, and keeps about 48 ms of packets queued. After 2 s of silence it returns to alternate setting 0.

- **xHCI.** Each packet is one Isoch TD with Start Isoch ASAP on its own 512-TRB ring and 64 KiB buffer. At full speed every TD interrupts on completion; at high speed only one TD per millisecond does (every 8th when the endpoint runs every microframe), which keeps events near 1000 a second.
- **DWC2.** One packet per (micro)frame on a dedicated channel, started for the next frame with the odd-frame bit, paced by the frame counter, whose unit (frames or microframes) is measured when the pipe opens. On a Pi 3B every USB device sits behind the LAN951x hub, so full-speed audio needs split transactions; only packets of up to 188 bytes are sent, which allows 44.1 kHz stereo or 48 kHz mono at 16 bits, or 22.05 kHz stereo, and the format is chosen to fit. 48 kHz stereo (192 bytes) is refused through a hub with a log line. The DWC2 path is polled: it needs the main loop back within each frame, so heavy drawing can cause short gaps. QEMU's DWC2 model advances its frame counter irregularly, so the "missed" figure in its stop log means nothing there.

### USB Audio Class 2.0

UAC2 devices are recognised by the AudioControl interface's protocol 0x20 and played through xHCI only (the Pi 3B's DWC2 path declines them with a log line). If a device's first configuration has no usable audio, later ones are tried, so devices that offer UAC1 in another configuration still work on the Pi 3B.

- **Formats.** Every AudioStreaming alternate setting whose terminal is a USB streaming input terminal and whose format is Type I PCM with 1 or 2 channels and 2, 3 or 4-byte subslots is a candidate. 16-bit is preferred, then 24-bit (sent in 3 or 4-byte subslots with the 16-bit mixer sample in the top bytes).
- **Clock.** The streaming terminal's clock is followed to a clock source: through a clock selector by asking it for its current pin (pin 1 if it will not say), through a clock multiplier to its source. The source's sampling-frequency control is asked for RANGE (first the 2-byte count, then every subrange), falling back to CUR when RANGE is refused. Discrete subranges give their rates; continuous ones offer 32, 44.1, 48 and 96 kHz where the resolution allows. The rate is chosen as for UAC1 (48 kHz first), set with SET CUR when the clock is host programmable, read back with GET CUR (a device that keeps another rate is played at the rate it reports), and set again each time playback starts. The clock validity control is read when there is one and a not-yet-valid clock is logged.
- **Packets.** Packets go every 2^(bInterval-1) microframes at high speed (8000 a second for bInterval 1) and are sized from the rate: 6 frames at 48 kHz, 5 or 6 at 44.1 kHz. A format is usable only if its packets fit wMaxPacketSize.
- **Asynchronous devices.** When the data endpoint is asynchronous and its alternate setting has a feedback endpoint, the feedback endpoint is opened as an isochronous IN endpoint with eight 64-byte reads queued and refilled as they complete. Each report is read as the USB 2.0 format for the bus speed (10.14 at full speed, 16.16 at high speed). If the value is not within 12.5% of the nominal rate the other layouts devices are known to send (16.16 at full speed, 10.14 or per-frame values at high speed) are tried, and a value that still does not fit is counted and ignored. Accepted values set the frames per packet in 16.16 fixed point, so packets carry, for example, 6 frames five times and 7 frames once when the device asks for 6.17. Until a report arrives, packets follow the nominal rate. Asynchronous devices without a feedback endpoint (implicit feedback from a capture endpoint) are played at the nominal rate, which may click every few seconds as the clocks drift.
- **Volume and mute.** The Feature Unit fed by the streaming terminal has every host-programmable mute control (master and each channel) set to off and every volume control set to 0 dB, or the nearest level inside the RANGE the device reports. Volume and mute are then applied by the mixer, as for UAC1.
- **Alt settings.** As for UAC1: alternate setting 0 at rest, the chosen one while sound plays, back to 0 after 2 s of silence, with the feedback endpoint stopped and its ring reset each time.

Boot log for a UAC2 device (what to look for on a Pi 5): `usb1-1: 262a:9302 audio output "USB DAC", USB Audio Class 2.0, 2 ch 16-bit at 48000 Hz, clock 41 set to 48000 Hz, feature unit 2: 1 mute control(s) off, volume 0.00 dB on 3 control(s), interface 1 alt 2, endpoint 0x01 asynchronous with feedback endpoint 0x81, 8000 packets/s of up to 56 bytes, high speed`, then `sound: output is USB DAC at 48000 Hz`. On the first sound: `usb audio: feedback endpoint 0x81 says the device plays 48000.0 Hz (4 bytes, in the USB 2.0 format for its speed)`. After 2 s of silence: `usb audio: stopped after N packets; 0 underruns, 0 missed, 0 errors so far; feedback 47999.8 Hz from N reports, 0 ignored`. A device that cannot be used logs `usb1-1: 262a:9302 audio device "NAME", USB Audio Class 2.0, not used: failed at STEP: REASON`, where STEP is `controller` (a Pi 3B), `formats` (no 1 or 2 channel PCM playback setting), `clock` (no clock source behind the terminal), `clock rates` (RANGE and CUR of the sampling frequency both refused) or `format` (no rate fits the packets), and System Settings → Sound shows the same reason.

### Boot log

Boot log for QEMU's device on raspi3b: `usb0-1.3: 46f4:0002 audio output "QEMU USB Audio", USB Audio Class 1.0, 2 ch 16-bit at 48000 Hz, feature unit 2: 1 mute control(s) off, interface 1 alt 1, endpoint 0x01, 1000 packets/s of up to 192 bytes, full speed`, then `sound: output is QEMU USB Audio at 48000 Hz`. When it goes idle: `usb audio: stopped after N packets; 0 underruns, 0 missed, 0 errors so far`. QEMU's device refuses the master volume control, so no volume appears in its line.

## Headphone jack on the Pi 3B

This driver runs only when the firmware's audio service does not answer; otherwise the firmware drives the jack. PWM0 and PWM1 on GPIO 40 and 41 (ALT0), clocked at 100 MHz, run as two serialisers fed from FIFO 1 by DMA channel 10 with DREQ 5. The range is 521, so each PWM period is about 5.2 µs and runs at 4 × 48 kHz; second-order noise shaping with triangular dither moves the quantisation noise above 20 kHz, where the jack's filter removes it (69 dB signal to noise in the audio band, measured by the host tests). The DMA loops over 8 control blocks of 384 frames (64 ms in total); the driver refills blocks behind the one playing. Starting and stopping ramp the output to and from the middle level so the jack does not thump. After 3 s of silence the DMA stops.

## Apps

System calls, all through `run_call` so they work for CLI and windowed apps:

| Number | Name | Arguments | Returns |
|---|---|---|---|
| 1042 | SND_OPEN | rate, channels | handle |
| 1043 | SND_WRITE | handle, pointer, bytes, flags (1 = do not wait) | bytes taken; without flag 1 it waits until all fit |
| 1044 | SND_CLOSE | handle, drain | 0 |
| 1045 | SND_QUEUED | handle | frames not yet played |
| 1046 | SND_ALERT | alert index, or all ones for the user's choice | 0 |

Samples are interleaved signed 16-bit. `bramble_gui::sound` wraps these: `Stream::open(rate, channels)`, `write`, `write_all`, `drain`, `queued`, `play(rate, channels, pcm)`, `play_and_wait`, `alert()`, `alert_named(i)` and `tone(...)`. `sdk/apps/tone` is a small example. Clock plays the alert sound every 2 s while an alarm or timer is ringing.

Shell:

- `play FILE.wav` (or `aplay`, `afplay`): PCM WAV at 8, 16, 24 or 32 bits or 32-bit float, any rate from 4 to 192 kHz; extra channels beyond two are dropped. `-q` hides the format line. Ctrl-C stops.
- `sound` shows the outputs and settings; `sound volume 50`, `sound volume +10`, `sound mute`, `sound unmute`, `sound output usb:46f4:0002` (or a number from the list, or `auto`), `sound alert ping`, `sound startup off`, `sound test 440 2 left`.

## OSS: /dev/dsp and /dev/mixer

Ported Linux programs play sound through the Open Sound System v4 interface (`<sys/soundcard.h>`), which the kernel maps onto the mixer above. The code is `src/shell/oss.rs` (the file descriptors and ioctls) and `src/sound/oss.rs` (sample formats, buffer geometry and volume words, tested on the Mac).

- **/dev/dsp** is output only. Each open is its own mixer stream, so several programs (or several opens in one program) play at once, up to the mixer's 16 streams; the open after that fails with `EBUSY`. Opening it read-only fails with `ENODEV` (there is no capture) and `read` fails with `EINVAL`.
- **Formats.** `SNDCTL_DSP_SETFMT` takes U8, S8, S16_LE, S16_BE, U16_LE, U16_BE, S32_LE, S32_BE, µ-law and A-law, converted to 16 bits in the kernel; any other request gets S16_LE back. `SNDCTL_DSP_CHANNELS` (and the old `STEREO`) gives 1 or 2 channels; asking for more gives 2. `SNDCTL_DSP_SPEED` takes any rate from 4 to 192 kHz exactly. A fresh open is 8 kHz U8 mono, as OSS specifies. Changing any of these starts a new stream; what was already written still plays.
- **Buffer.** Half a second (at least 4096 frames) in fragments of a power of two bytes, about 16 of them. `SNDCTL_DSP_SETFRAGMENT` (0xMMMMSSSS) sets the fragment to 2^SSSS bytes (16 bytes to 128 KiB) and the buffer to MMMM fragments, kept between 20 ms and 2 s and otherwise exactly as asked, because ALSA's OSS plug-in counts `GETOPTR`'s position round the buffer it asked for and does not read back what it got; 0x7fff fragments means the default length. `GETOSPACE`, `GETBLKSIZE`, `GETODELAY` (bytes written but not yet played), `GETOPTR` and `CURRENT_OPTR` report it.
- **Writes.** A blocking write takes everything, waiting for room as the mixer plays. With `O_NONBLOCK` (from `open`, `fcntl`, `FIONBIO` or `SNDCTL_DSP_NONBLOCK`) it takes what fits and returns `EAGAIN` when nothing does. `poll`, `select` and `epoll` report the device writable when at least one fragment (or the `SNDCTL_DSP_LOW_WATER` mark) is free.
- **SYNC, RESET, POST.** `SNDCTL_DSP_SYNC` waits until everything written has played. `RESET` and `HALT_OUTPUT` drop what is queued at once and keep the format. `POST` plays the end of what was written now instead of waiting for more. Closing the device lets what is queued finish playing.
- **Triggers and the rest.** `GETCAPS` says output, trigger, multiple opens, virtual and free rate. `SETTRIGGER` without `PCM_ENABLE_OUTPUT` holds the stream silent until it is enabled again. `GETFMTS`, `READ_RATE`, `READ_CHANNELS`, `READ_BITS`, `SUBDIVIDE`, `COOKEDMODE`, `POLICY`, `SILENCE` and `SKIP` are accepted. Unknown ioctls give `ENOTTY`. `OSS_GETVERSION` reports 0x040000 and `SNDCTL_SYSINFO` one card, one device and one mixer.
- **Per-program volume.** `SNDCTL_DSP_SETPLAYVOL` and `GETPLAYVOL`, and `SOUND_MIXER_WRITE_PCM` and `READ_PCM` issued on a /dev/dsp descriptor, set that open's own left and right level (0 to 100, volume squared like the master). It multiplies the system volume; it starts at 100.
- **/dev/mixer.** `SOUND_MIXER_READ_VOLUME` and `READ_PCM` both read the system volume, as left and right percent, and read 0 while muted. `SOUND_MIXER_WRITE_VOLUME` and `WRITE_PCM` set the system volume (the average of left and right) and unmute, exactly as the volume slider and keys do, and the keys and the slider show in the next read. `SOUND_MIXER_READ_MUTE` and `WRITE_MUTE` read and set mute, on channel 28 as in FreeBSD's header or 31 as in the older Linux one that the toolchain has. `DEVMASK` and `STEREODEVS` list VOLUME and PCM; there are no recording sources. `SOUND_MIXER_INFO` names it "Bramble mixer" and its `modify_counter` changes when the preferences that hold the sound settings do.
- **Sandboxed apps.** /dev/dsp and /dev/mixer are open to every app, including apps that `files.rs` limits to their own files, in the same way the `SND_*` system calls need no permission: sound output is not private data, and the mixer is shared. They are in the device list, so `stat`, `access` and directory listings of /dev show them. The one exception is a sealed (decoder) app, which gets `EACCES`, because it is meant to have no way out but its pipe.

A glibc program that only speaks ALSA - Debian's Firefox, for one - reaches the mixer through ALSA's own OSS plug-in. `sdk/debian/firefox.list` ships `libasound2-plugins` and `sdk/debian/asound.conf`, installed as `/etc/asound.conf` inside the Firefox program tree where libasound reads it by itself, makes the default PCM a `plug` in front of `type oss` on `/dev/dsp` and the default control the OSS mixer, so rates, channels and formats the mixer cannot answer are converted in the library. Measured on the Wyse port in QEMU that gives Firefox a working output: a 440 Hz file in an `<audio>` element comes out of the HD Audio codec at 440 Hz, an MP3 at 550 Hz, an Opus file at 880 Hz and a WebAudio oscillator at 1200 Hz, and with the configuration file taken away the same page records nothing at all, so the plug-in is doing the work.

`user/linux/glibctest/alsaossplay.c` (a tone through `default`, no browser; the fifth argument is the latency to ask for, in milliseconds) and `dspprobe.c` (the ioctls on `/dev/dsp` directly, with a fourth argument that re-issues them mid-stream) are the probes; `ossmix.c` reads and sets `/dev/mixer`. What decides whether an ALSA program keeps playing is not the numbers `GETOPTR` returns - it returns what Open Sound System defines, the total in bytes, the fragments since the last call and the place in the buffer in bytes - but whose buffer those numbers are read against. The plug-in takes the place in the buffer and counts it round the buffer *it* asked for, without reading back what it got, so the two agree only while the two buffers are the same size and start at the same place. Asked for 20 ms, 46 ms, 100 ms, 500 ms and 2 s the plug-in's buffer comes out at 1024, 2048, 4096, 16384 and 65536 frames (its own period is the largest power of two under a quarter of the latency, and the buffer is four periods) and `snd_pcm_delay()` stays between 0 and that buffer for a whole six-second tone at 48000 and at 44100 Hz; asked for 5 ms the kernel's 20 ms floor leaves its buffer larger than the plug-in's, and the delay it reports wanders over four seconds. That is why the buffer is kept as asked between 20 ms and 2 s, why a change of format, rate or fragments starts the place in the buffer and the block count at nil again, and why a change that empties the buffer says so by reporting no delay: Firefox re-issues the format ioctls when it sets a stream going, and a plug-in that believes it has queued seconds it has not stops refilling, which is what the mixer's short-write counter counts.

Ported programs with OSS output: `mpg123.app` (`mpg123 -o oss FILE.mp3`, OSS is its default output) and `ffmpeg.app` (`ffmpeg -i FILE -f oss /dev/dsp`), built by `sdk/ports/mpg123/build.sh` and `sdk/ports/ffmpeg/build.sh` beside their libraries. SDL2's OSS backend is ported separately.

The OSS 4 constants (SETPLAYVOL, SYSINFO, the 32-bit formats and the rest) come from FreeBSD's `sys/soundcard.h` (BSD-2-Clause); the legacy ones are those in the musl toolchain's own `sys/soundcard.h`. µ-law and A-law follow ITU-T G.711.

## Tests

- `make test-audio-host` runs the pure code on the Mac: WAV parsing, the resampler (frequency, length, aliasing), volume ramps, the alert sounds, the PWM plan and noise shaper, DMA control-block rings, IEC 60958 subframes and channel status, HDMI N/CTS and the InfoFrame, EDID audio blocks, and USB audio descriptor parsing and format choice. For UAC2 (`tools/audio-host/src/uac2_tests.rs`, descriptors written from the class definition): a high-speed asynchronous DAC with an interface association, a programmable clock source, a 3-channel Feature Unit and 32, 24 and 16-bit alternate settings with feedback endpoints; a clock selector over a fixed source and a multiplier; capture and non-PCM settings skipped; RANGE blocks with discrete, continuous, truncated and oversized subrange counts; format choice by rate and subslot; volume levels from RANGE and 2-bit control fields; feedback values at full and high speed in the declared and the other layouts, and rejected ones; and packet sizing from the nominal rate and from feedback over 1000 packets. For the Pi 5 HDMI driver it checks, against a fake register, DMA and DDC model: the exact MAI, audio packet, CRP, CTS and InfoFrame write sequence at 48 kHz on HDMI0 (D0) and 44.1 kHz on HDMI1 (C0), the InfoFrame slot timeouts, the stop sequence and that the DVP reset register is never written, the sample clock dividers, CTS and the PLL readback, the 40-bit DMA values from a `dmas` cell, the control-block chain and its wrap, the channel choice that never takes channel 11, DREQ, registers and the DMA interrupt read from a synthetic device tree with disabled HDMI nodes, and the DDC read in 32-byte chunks with the segment pointer and named failures.
- `make test-sound-pane` boots the pi3 desktop in QEMU twice and opens System Settings → Sound from Terminal: without a sound device it checks the no-output explanation, with `-device usb-audio` it checks the boot line naming the UAC1 device, class and format and that the pane lists Automatic and the device. It saves `build/sound-pane/sound-no-output.png` and `build/sound-pane/sound-usb-uac1.png`.
- `make test-hdmi` runs the VCHIQ and audio service code on the Mac against a fake VideoCore (`tools/hdmi-host/src/peer.rs`, written from the same BSD structures, playing the samples it gets at 48 kHz of simulated time): the slot zero and shared state layout, message ids and strides, the slot split, slot zero as the firmware sees it, CONNECT and OPEN for "AUDS", a refused service and an old service version, padding at slot ends over 1200 messages, 3000 messages from the firmware across many slot queue wraps, sending stopping when the firmware holds every slot and resuming when it frees them, the doorbell rung only when the firmware's event is armed, REMOTE_USE, a firmware OPEN and CLOSE, bad slot numbers and messages that overrun their slot or the write position, the audio message layouts, the HDMI-or-jack default from EDID audio, 1 s of sound played byte for byte in order then STOP after 2 s of silence, 30 s of sound with no underrun and at most 160 ms queued, an ARM stall of 400 ms causing an underrun that is counted and refilled without losing or reordering samples, switching between HDMI and the jack, refused CONFIG and CONTROL, the 1 s no-COMPLETE watchdog, and a write position going backwards.
- `make test-audio BOARD=virt` (and `BOARD=pi3`) boots QEMU with `-device usb-audio` writing a WAV file, plays a 44.1 kHz WAV, tones at full and half volume, a tone while muted, two streams at once, a 22.05 kHz mono WAV and the alert, presses the mute and volume keys through the QEMU monitor, then checks the recording with numpy: frequencies, lengths, the half-volume level (0.25), silence while muted, both mixed tones, and no gaps. QEMU's device plays 0 dB at 0.941 of full scale; the test measures that from the first sound and allows for it.

- `make test-oss BOARD=virt` (and `BOARD=pi3`) builds `user/linux/osstone` (a C program using `<sys/soundcard.h>`) and the mpg123 port, then records QEMU's usb-audio the same way: tones through /dev/dsp at 44.1 kHz mono, 44.1 kHz stereo (a different tone per side), 48 kHz mono 8-bit and 48 kHz stereo big-endian; a non-blocking writer with a small SETFRAGMENT buffer that waits in turn with poll, select and epoll; RESET dropping a queued tone; two programs started together; `mpg123 -o oss` playing an MP3 made on the host; `ffmpeg -f oss` playing a WAV when the ffmpeg port is built; `SOUND_MIXER_WRITE_VOLUME` 50, the volume-up and mute keys read back through /dev/mixer, a tone played while muted, `SOUND_MIXER_WRITE_PCM` 100, and one program at its own volume 50. numpy checks each sound's frequency per side, length, level (0.25 at volume 50, both from the mixer and from SETPLAYVOL), that the mixed tones are both there and balanced, that nothing was heard while muted or from the reset tone, and that no stream ran dry.

## Testing on hardware

### Pi 3B and Pi 4: HDMI and headphone jack through the firmware

Nothing here has been run on hardware yet. Use the firmware files Bramble's card already has (`start.elf` on a Pi 3B, `start4.elf` on a Pi 4).

1. Connect a screen with speakers over HDMI (a TV, or a monitor whose EDID lists audio) and plug headphones or powered speakers into the 3.5 mm jack. Keep the volumes low at first.
2. Boot and log in on the serial console or in Terminal. `dmesg | grep -E "vchiq|hdmi|sound"` should show the lines in "VCHIQ and the firmware's audio service" above: the screen and its audio formats, `vchiq: the VideoCore took 15 + 15 slots ...` naming the handover used, `vchiq: connected, protocol version N`, `vchiq: service AUDS open on port 0, version 2`, `sound: HDMI and the headphone jack play through the firmware's audio service; HDMI by default (the screen takes audio)`, and `sound: output is NAME at 48000 Hz`. Note which handover the log names (tag or mailbox channel 3).
   - If it says `vchiq: none: the firmware did not set up its side of the slots within 100 ms`, the firmware did not take the slots: note the handover named in the line and the date of the `start.elf` or `start4.elf` file on the card.
   - If it says `vchiq: the firmware has no AUDS service`, the firmware has VCHIQ but no audio server.
   - On a Pi 3B, there should be no `sound: headphone jack on GPIO 40/41` line: the PWM driver stays off while the firmware service is up.
3. You should hear the startup sound from the screen shortly after the desktop appears.
4. `sound` should say `output NAME (hdmi, 48000 Hz), chosen automatically` and list `hdmi` and `headphones` (and any USB device), with `*` on `hdmi`. `sound test 440 2 left` should play a 2 s A on the screen's left speaker only, then `sound test 440 2 right` on the right only.
5. `sound output headphones`, then `sound test 440 2 left` and `right` again: the tone should come from the jack, left and right in the right ears. The log should show `sound: output is Headphones at 48000 Hz` and `sound: firmware audio playing to the headphone jack`. `sound output hdmi` moves it back; `sound output auto` returns to the default.
6. `sound volume 30`, `sound volume 100` and `sound mute` should change the level and silence it without clicks on both outputs.
7. Play a long WAV with `play /path/file.wav` for at least a minute. It should play without gaps. Two seconds after it ends, `dmesg | grep "firmware audio stopped"` should show `0 underruns, 0 stalls`. A few underruns while the desktop is busy point to the main loop being late; report the numbers.
8. Plug in USB speakers: sound should move to them (`sound: output is ...`); unplug them and it should come back to HDMI or the jack.
9. Boot with a screen without audio (most DVI or plain monitors): the log should say `the headphone jack by default (the screen has no audio)` and sound should come from the jack. Boot with no screen: `the headphone jack by default (no HDMI screen answered)`.
10. If the EDID lists audio but HDMI stays silent, add `hdmi_drive=2` to `config.txt` (forces HDMI mode rather than DVI) and try again; report whether that was needed.
11. Open System Settings → Sound: HDMI (named after the screen) and Headphone jack should be listed beside USB devices, and choosing one should move the sound and survive a restart.

### Pi 3B headphone jack (own PWM driver)

This path runs only when the firmware's audio service does not answer. To test it on purpose, boot with firmware that lacks the audio server, or compare with the result of the steps above.

1. Plug wired headphones or powered speakers into the 3.5 mm jack. Keep the volume low at first.
2. Boot and log in on the serial console or in Terminal. `dmesg | grep sound` should show `sound: headphone jack on GPIO 40/41, PWM clock 100 MHz (set by the firmware), range 521 (9.0 bits) at 4x 48000 Hz, noise shaped` and `sound: output is Headphones at 48000 Hz`. If it says "PLLD / 5 through the clock manager" instead, the fallback clock path is in use; note that in the report.
3. You should hear the startup sound shortly after the desktop appears.
4. `sound test 440 2 left` should play a 2 s A in the left ear only, then `sound test 440 2 right` in the right ear only. If they are swapped, set `FIRST_IS_LEFT` to `true` in `src/sound/pwm.rs`.
5. `sound volume 30`, `sound volume 100` and `sound mute` should change the level and silence it without clicks.
6. There should be no hiss at idle and no thump when sound starts and stops (3 s after the last sound). A faint hiss while playing is the 9-bit PWM floor after noise shaping.
7. `dmesg` should show no `headphone DMA error` lines.

### USB speakers or headset (any board)

1. Plug in a USB audio device: Class 1 (most USB headsets, simple USB speakers, USB-C to 3.5 mm adapters in USB 2 mode) works on every board; Class 2.0 (most USB DACs, many headsets and USB-C adapters) on a Pi 4 or Pi 5.
2. `dmesg | grep -E "audio|sound"` should show a line like `usb1-2: 0d8c:0014 audio output "USB Audio Device", USB Audio Class 1.0, 2 ch 16-bit at 48000 Hz, ..., endpoint 0x01, 1000 packets/s of up to 192 bytes, full speed` (for Class 2.0 see "USB Audio Class 2.0" above), then `sound: output is USB Audio Device at 48000 Hz`. On a Pi 3B expect 44100 Hz stereo, because of the 188-byte split limit; if the device only offers 48 kHz stereo the log says it needs packets over 188 bytes.
3. `sound test 1000 3` should give a clean, steady 1 kHz tone. Crackles or a rough tone point to missed packets: after 2 s of silence `dmesg` shows `usb audio: stopped after N packets; U underruns, M missed, E errors so far`, and all three numbers should stay near 0.
4. Play a WAV with `play /path/file.wav`, open Clock and start a 5 s timer: the alert should play over the music.
5. Unplug the device: sound should move to HDMI or the headphone jack on a Pi 3B or Pi 4 (to HDMI on a Pi 5) without the system stalling, and plugging it back should move sound to it again.

### Pi 5

1. Boot with a screen with speakers on HDMI0 and nothing on USB. `dmesg | grep -E "display:|hdmi:|vchiq|sound:"` should show the `display:` line with the screen's name and preferred mode read over DDC, the `hdmi:` audio line, the pixel clock line, `hdmi: HDMI0 audio ready ...` and `sound: output is NAME at 48000 Hz`. Send these lines if anything fails; each failure names its step.
2. `sound test hdmi` plays 440 Hz for 2 s on HDMI (even when USB is plugged in or another output is chosen), then prints the periods refilled, the DMA interrupts and the core that took them, MAI underruns, overflows and late flags, DMA errors, the DMA read positions sampled during the tone, and MAI_CTL and DMA CS. Expect a clean tone, about 100 periods, the same number of interrupts on core 3, 0 underruns after the first period, 0 DMA errors and a dozen or more distinct positions. It exits 1 when no interrupt arrived or the position did not move.
3. `sound test hdmi 44100` runs the same at 44.1 kHz (MAI_FMT 0x00020800, MAI_SMP 0x01D4C030, N 6272) and goes back to 48 kHz afterwards.
4. `ctl hdmi regs` dumps the audio registers of the port in use, read-only: HOTPLUG, SCHEDULER_CONTROL, packet RAM, AUDIO_PACKET_CONFIG, MAI_CONFIG and map, CRP_CFG, CTS_0/1, MAI_CTL/THR/FMT/SMP, VID_CTL, the DVP clock gate, RM_OFFSET, PLL_VCOCLK_DIV, the HVS version, the DMA channel and InfoFrame slot 4. Compare with the values in `src/sound/bcm2712.rs` (48 kHz on D0: MAI_THR 0x08080E1C, MAI_CONFIG 0x0C000003, MAI_CHANNEL_MAP 0x10, AUDIO_PACKET_CONFIG 0x21002003, CRP_CFG 0x01001800, CTS = pixel clock / 1000 at 1080p60). `ctl hdmi status` prints the counters.
5. Play a WAV or music, then plug in USB speakers: sound should move to them and HDMI should stop (`hdmi: audio stopped ...`); unplug them and it should come back to HDMI.
6. With a screen whose EDID has no audio, the boot log says so and HDMI is not chosen automatically; `sound output hdmi` still selects it.

### OSS (any board with an output)

1. Copy a C program using /dev/dsp (`user/linux/osstone/main.c`, built with `zig cc -target aarch64-linux-musl -fPIE -pie -O2` and packed with `pack ... --name osstone`) or the mpg123 port to `/Applications`.
2. `osstone -r 44100 -c 2 440:660 2` should play 440 Hz on the left and 660 Hz on the right for 2 s and print `osstone: done`. `osstone -r 22050 -c 1 -f u8 1000 2` should play a clean 1 kHz tone.
3. `mpg123 -o oss SONG.mp3` should play the song; start a second `osstone 880 5` from another Terminal window at the same time: both should be heard.
4. `osstone --mixer volume 30` should turn the system volume down to 30 (the menu bar's speaker follows), the volume keys should change what `osstone --mixer` reads, and mute should read 0.
5. On a Pi 3B through a hub, sound plays at 44.1 kHz; nothing changes for OSS programs, which may use any rate.

### Desktop

- The speaker in the menu bar should show the volume as 0 to 3 waves and a cross when muted. Clicking it opens a popover with a slider, the outputs and Mute.
- The keyboard's mute, volume down and volume up keys should change the speaker icon and log `input: mute key, sound muted` and `input: volume key, volume 94%`.
- System Settings → Sound lists the outputs under "Play sound through" (Automatic first, then each output, with a tick on the choice and "playing now" under the one in use), the volume, Mute, the alert sounds (each plays when chosen) and "Play sound on startup". The settings should survive a restart. With no output the list is replaced by "No sound output" and the reason.

## The Wyse 5070: HD Audio as a PCI function

`src/hda/pci.rs` is the front end between the PCI bus and `src/hda/`: it finds
the controller (class 0x04/0x03, the Gemini Lake part 8086:3198), enables BAR0
as a memory window with bus mastering on, I/O decode off and INTx disabled, and
programs the interrupt, MSI-X if the function has it and MSI otherwise. On the
Gemini Lake part it is MSI, one vector from the caller's `pci::Message`.

`Window` is the driver's `Regs` over BAR0: byte, word and dword volatile
accesses at BAR + offset, the widths the HD Audio register block asks for.
`PoolDma` is the driver's `Dma` over the caller's page allocator, with physical
addresses equal to virtual ones on the identity map and no cache maintenance,
because Intel DMA is coherent. The allocator is a closure, so the front end
needs no allocator of its own and the host tests hand in a byte array.

The interrupt `pci::Message` is a parameter: `src/irq/x86.rs` owns where a
message goes, this file only writes it into the capability. `attach` runs once,
at start-up; nothing here runs per interrupt or per period.

`tools/pcifront-host` checks the front end against a fake config space: that it
picks the audio function out of a bus that also holds an AHCI, an RTL8111 and a
USB controller, that it reads BAR0, that it refuses an unassigned BAR, that the
command register ends memory and bus master on with I/O and INTx off, and that
MSI-X is preferred over MSI with the caller's address and data.
