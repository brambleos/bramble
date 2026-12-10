# Bluetooth

Bramble pairs and uses Bluetooth keyboards and mice on the Pi 3B and the Pi 5, both Classic (BR/EDR HID) and Bluetooth Low Energy (HID over GATT). Keys and pointer movement go into the same input path as USB (`src/input.rs`), so layouts, key repeat and the desktop treat them the same way. The protocol code is tested on the Mac (`make test-bt-host`); none of it has run on real hardware yet.

| Board | Controller | How it is reached | Patch file |
|---|---|---|---|
| Pi 3B | BCM43438 (CYW43438) | the mini UART on GPIO 30-33 (ALT5), interrupt-driven, 115200 baud with RTS/CTS; BT_ON is the firmware's expander GPIO 0 (128), switched with mailbox tags | `BCM43430A1.hcd` |
| Pi 5 | CYW43455 | the BCM2712's own Bluetooth UART (`uarta`, 0x10_7d50_c000, GPIO 24-27), polled, 115200 baud with automatic RTS/CTS; BT_ON is GIO 29 | `BCM4345C0.hcd` |
| Pi 4 | CYW43455 | not written (`bluetooth: no Bluetooth driver for the Pi 4 yet`) | |
| Pi 3B+, 3A+ | CYW43455 | not written; the Pi 3 build checks the board revision and refuses, so the Pi 3B patch is never sent to this chip | |
| QEMU | none | `bluetooth: no Bluetooth controller` on virt; on raspi3b the mini UART exists but nothing answers, so the driver says `no controller` after its two tries | |

On the Pi 5 the Bluetooth UART is on the BCM2712, not on the RP1: the RP1 UARTs are the 40-pin header ones. The patch files come from Raspberry Pi's `bluez-firmware` package (RPi-Distro/bluez-firmware, branch `pios/trixie`, `debian/firmware/broadcom`, commit 1ab230d), under the Cypress licence in `boot/firmware/LICENCE.cypress`. They go onto the card with the Wi-Fi firmware and show up read-only in `/lib/firmware`. Without the file the controller starts on its ROM code, which usually works but has known bugs; the log says so.

## Using it

- **Settings → Bluetooth.** The switch turns the radio on and off. While the pane is open it searches for nearby keyboards and mice; choose Connect to pair. My devices lists paired ones, with Connect or Disconnect and Forget. The pane is listed only when the system has a controller.
- **Menu bar.** With a controller there is a Bluetooth item next to Wi-Fi: on or off, the paired devices (click one to connect or disconnect) and Bluetooth Settings…. The icon is dimmed when Bluetooth is off.
- **Shell.** `bluetooth` (or `bluetooth status`), `bluetooth on`, `bluetooth off`, `bluetooth scan` (about 10 s), `bluetooth devices`, `bluetooth connect AA:BB:CC:DD:EE:FF` (pairs if needed and waits up to a minute), `bluetooth disconnect ADDRESS`, `bluetooth forget ADDRESS`, `bluetooth confirm yes|no`, `bluetooth passkey 123456`.

Pairing asks for what the device needs:

- A keyboard shows **Type 123456 on Keyboard**: type the digits on that keyboard and press Return. Old (pre-2.1) keyboards get a random 4-digit PIN the same way.
- A device with a display gets **Does it show 123456?** (Pair or Cancel), or **Enter the passkey shown on it**.
- Mice and other devices with no input or output pair without a question (Just Works).

Bramble uses Secure Simple Pairing on Classic links and LE Secure Connections on LE, falling back to LE legacy pairing for devices that lack it. Pairings belong to the user who made them and are kept in `~/Library/Bluetooth/devices` (folder mode 700, file owned by root, mode 600, written as a new file then renamed). All users' pairings are loaded at start-up, so a keyboard works at the login screen; each user sees and forgets only their own. A paired Classic keyboard reconnects when it is woken (Bramble keeps page scan on, and accepts only paired devices); a paired LE device is found again by a background LE scan that matches its address or resolves its private address with the stored IRK, then the link is encrypted with the stored key.

## Hardware test steps

Use a USB keyboard as well, so there is a way back if Bluetooth input fails. Read the log with `dmesg` or on the serial console.

1. Build the card with `make sdcard` and check `build/sdcard/bramble-firmware.cpio` holds `lib/firmware/BCM43430A1.hcd` and `BCM4345C0.hcd`.
2. Boot. Expect, within about 10 s (the patch takes 3 s on the Pi 3B and 6 s on the Pi 5 at 115200 baud):
   - `bluetooth: starting the BCM43438 on the mini UART (GPIO 30-33)` (Pi 5: `the CYW43455 on the BCM2712 Bluetooth UART …`)
   - `bluetooth: BCM43438 ready in N ms, address …, HCI …, manufacturer 0x000f, build …, firmware …`
   If it says `no answer; retrying with …` and then `no controller (nothing answered HCI_Reset on …)`, note which tries were made. On the Pi 5 each try is a different UART clock; on the Pi 3B the second try drops CTS.
3. `bluetooth status`: on, the controller, its address.
4. Put a Classic keyboard in pairing mode, `bluetooth scan`, then `bluetooth connect ADDRESS`. Type the shown digits on it and press Return. Check that typing reaches the Terminal, Shift and Caps Lock work, and that it survives a reboot (switch the keyboard off and on, press a key).
5. Repeat with a Classic mouse (no question; pointer, buttons, wheel), an LE keyboard (passkey) and an LE mouse.
6. Settings → Bluetooth: the switch, the Nearby and My devices lists, Connect, Disconnect, Forget, and a passkey prompt. Then the menu-bar item.
7. Log in as a second user: the first user's devices still type, but are not listed and cannot be forgotten.
8. With a device connected, join a Wi-Fi network and copy a large file, to check that the shared radio copes.
9. Watch for `bytes lost or garbled on the UART`; any such line means flow control or the baud rate is wrong.

## What is untested

Everything below needs a board; the host tests cover the protocol logic only.

- **Pi 5 UART.** The address, the clock behind the divisor (the driver keeps a divisor the firmware left and otherwise tries 96, 81, 9.216, 48, 54, 108, 64, 27, 24 and 50 MHz in turn), the pin muxing of GPIO 24-27, BT_ON on GIO 29 and automatic flow control (MCR AFE) on this UART. Polling every 4 ms relies on AFE holding the controller off when the FIFO fills.
- **Pi 3B mini UART.** Whether the controller's CTS and RTS line up with the mini UART's (the driver retries once without CTS), the interrupt (AUX, IRQ 29) and the BT_ON expander pin.
- **The patch upload** on both chips (download minidriver, the records, launch, reset); the ROM-only path when the file is missing.
- **Classic HID.** Bramble asks for the boot protocol (keyboard and mouse boot reports); devices that ignore SET_PROTOCOL and send report-protocol data are not decoded. There is no SDP client, so nothing is read from the device's HID descriptor, and the device's own SDP requests are refused.
- **LE HID.** Real devices' report maps, multiple report IDs, the CCCD writes, and reconnecting by IRK.
- **Pairing with real devices**, including legacy PIN keyboards, LE legacy pairing, numeric comparison and keys smaller than 16 bytes.
- **Coexistence** with Wi-Fi on the same chip, and how long searching blocks other traffic.
- Bramble does not make itself discoverable (no inquiry scan), so phones and other computers cannot find it; it is a host for keyboards and mice only. Audio, file transfer, gamepads and LE devices other than HID are not supported.

## Code

| File | What |
|---|---|
| `src/bluetooth/transport.rs` | the two UARTs, BT_ON, retries |
| `src/bluetooth/driver.rs` | glue: polling, notes to `input`, pairing files, the API for the shell, `ctl` and the desktop |
| `src/bluetooth/host.rs` | the host state machine: start-up and patching, discovery, links, pairing, HID |
| `src/bluetooth/hci.rs`, `l2cap.rs`, `att.rs`, `smp.rs`, `hid.rs`, `bond.rs` | the protocol layers |
| `src/bluetooth/aes.rs`, `p256.rs`, `crypto.rs` | AES-128, AES-CMAC, P-256 and the Bluetooth key functions, plus a DRBG seeded from the timer, the clock and `getrandom` |
| `src/shell/bluetooth.rs` | the `bluetooth` command |
| `tools/bt-host` | the host tests |

`make test-bt-host` runs 53 tests: AES (FIPS-197), CMAC (RFC 4493), the Core Specification's sample data for f4, f5, f6, g2, ah, c1, s1 and P-256, both `.hcd` files, HCI and L2CAP parsing, HID decoding, the SMP method table, full SMP exchanges (Secure Connections Just Works, passkey, numeric comparison, legacy, wrong passkey, bad confirm, short keys) against an independent responder, GATT discovery against a fake server, and the whole host against a simulated controller: start-up with and without a patch, no controller, Classic pairing with SSP and with a PIN, reconnection, stale keys, LE pairing, LE reconnection by IRK, power off and ACL credits.
