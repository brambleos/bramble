# 3.5-inch touch screen on the GPIO pins

Bramble drives the common 3.5-inch 480 × 320 SPI touch screen sold as "3.5inch RPi Display" (Waveshare "3.5inch RPi LCD (A)" layout): an ILI9486-class panel in 16-bit parallel mode fed from SPI through 74HC4094 shift registers, and an XPT2046 touch controller. When it is on, Glance runs full-screen on it, apart from the HDMI desktop.

## Turning it on

The board has no ID EEPROM and can't be detected reliably, so it is a setting:

- System Settings › Displays › Other screens › "3.5-inch screen on the GPIO pins", or
- `sudo ctl hat on` / `sudo ctl hat off` over SSH.

The setting is kept in `hat.txt` beside `settings.txt` on the card, with the screen clock, orientation, colour order, inversion and touch calibration. The launchd job `com.bramble.glance-hat` starts `/System/Library/CoreServices/glancehat.app --hat` at every start; it exits at once when the screen is off. After `ctl hat on`, `sudo launchctl kickstart system/com.bramble.glance-hat` starts it without a restart.

## Commands

| Command | What it does |
| --- | --- |
| `ctl hat` | Status: setting, board support, clock, orientation, calibration, updates and touches so far |
| `ctl hat on`, `ctl hat off` | Turn the screen on or off and keep the setting |
| `ctl hat test` | Colour bars: white, yellow, cyan, green, magenta, red, blue, black from left to right, a grey ramp along the bottom and a black square at the top left |
| `ctl hat touch [N]` | Print the next N touches (default 5) with screen and raw positions |
| `ctl hat detect` | Read the XPT2046 temperature and battery inputs and say whether the answers are plausible |
| `ctl hat calibrate` | Show three crosses in turn; tap each; the calibration is saved |
| `ctl hat speed MHZ` | Screen clock, 1–64 MHz (default 16) |
| `ctl hat orientation 0-3` | Memory access control: 0 = MV, 1 = MV MX MY, 2 = MV MX, 3 = MV MY |
| `ctl hat colour rgb` or `bgr` | Panel colour order (default BGR) |
| `ctl hat invert on` or `off` | Display inversion |

Changes need root. The `ctl` commands run in the kernel shell and send in 4-row slices with a 1 ms pause between them, so they never hold the core-0 loop for more than about 2 ms.

## Wiring used

| Signal | Pi pin (BCM GPIO) |
| --- | --- |
| SPI0 MOSI, MISO, SCLK | 10, 9, 11 |
| Screen chip select | CE0 (8) |
| Touch chip select | CE1 (7) |
| Data/command | 24 |
| Reset | 25 |
| Touch interrupt (PENIRQ) | 17, input with pull-up |

## How it works

- `src/hat/spi.rs`: SPI0 over a register trait. On the Pi 5 it is RP1's Synopsys DW_apb_ssi: disabled while CTRLR0 and BAUDR change, 16-bit transmit-only frames for the screen, 8-bit transmit-and-receive frames for touch, the transmit FIFO kept fed from TXFLR. RP1's SSI is assumed to run from the 200 MHz system clock, so the default divider is 14 (14.3 MHz). The chip selects are driven as RIO outputs, so a FIFO underrun can't lift them mid-transfer. On the Pi 3 and 4 it is the BCM2835 SPI0 with hardware chip selects CE0 and CE1, the divider worked out from the core clock the firmware reports.
- `src/hat/ili9486.rs`: every command is the 16-bit word `0x00NN` with data/command low; every parameter and RGB565 pixel a 16-bit word with it high. Start-up is a reset pulse, 120 ms, sleep out, 120 ms, pixel format 16-bit (`0x55`), memory access control for landscape, inversion off, normal mode, display on. It runs as a small state machine advanced by each call, so nothing ever waits for it. Updates set CASET/PASET to the damaged rectangle and send RAMWR and only its pixels, converting XRGB to RGB565 on the way.
- `src/hat/xpt2046.rs`: touch is read only while PENIRQ is low: Z1 for pressure, then seven X/Y pairs in the 16-clocks-per-conversion overlapped form, a median-of-three average with a spread limit, and a three-point calibration (top left, top right, bottom left) that also finds swapped axes.
- `src/hat/mod.rs`: the setting, the driver state behind a try-lock that never masks interrupts, and system call 1060 (`OP_INFO`, `OP_PRESENT`, `OP_TOUCH`), root only.

### Off core 0

System call 1060 is a fast call: it is answered on the core the calling thread runs on, so the pixel push and touch sampling never run in core 0's loop. Each call sends at most 8,192 pixels (about 9 ms at 14.3 MHz) and returns the rows done; Glance carries on from there. If the call reaches core 0 instead, it answers "try again" without touching the bus. PENIRQ is not a CPU interrupt: Glance asks for touches every 40 ms when idle and every 15 ms while a finger is down, and each ask costs one GPIO read unless the pen is down.

### Glance

`glance --hat` draws its 480 × 320 layout into its own surface and sends only the rectangles that changed (the minute digits, the seconds) or the whole screen. Taps open the gear and place sheets as clicks do; a long press opens settings. It runs as root under launchd from a second bundle of the same program without the window permission, so the window server is not involved and Glance stays a bundled, non-removable app.

## Sources

Only public datasheets and documentation:

- Ilitek ILI9486 datasheet and the MIPI Alliance Display Command Set (DCS) for the command set, the 16-bit parallel interface and the start-up timings.
- XPTEK XPT2046 datasheet for the control byte, the 16-clock conversion, the temperature and battery inputs and PENIRQ.
- The 74HC4094 shift register datasheet (Nexperia/TI) for the serial to parallel path.
- Broadcom *BCM2835 ARM Peripherals* (SPI0 registers, GPIO function select and pulls), and the BCM2711 documentation for the Pi 4 pull registers.
- Raspberry Pi *RP1 Peripherals* for the Pi 5's GPIO, RIO, pads and function select.
- Raspberry Pi *RP2040 Datasheet*, SSI chapter, for the Synopsys DW_apb_ssi register map.
- The GPIO wiring is the usual one for this board as published in its maker's pinout documentation; it was taken as given and not re-checked against the board.

No Linux, fbtft, flexfb, vendor driver or overlay code and no device tree source was read.
