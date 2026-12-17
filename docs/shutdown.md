# Starting up and shutting down

## Starting up

With a screen attached, the boot is quiet: the kernel paints the screen black as soon as the MMU and the framebuffer are up, and as soon as there is memory it draws the Bramble logo with a thin progress bar under it, the same picture as the shutdown screen (`src/splash.rs`; the drawing is `bramble_draw::splash`, shared with the shutdown screen and the window server). The bar moves at these steps, each logged as `bootsplash: NN% step`:

| Step | Bar | After |
|---|---|---|
| memory | 6% | the heap and fonts |
| storage | 16% | the SD card controller |
| usb | 28% | USB devices, keyboards included |
| network | 40% | Wi-Fi, Bluetooth and the network drivers |
| files | 50% | the card's file systems and the developer tools `/usr` |
| services | 78% | packages put back in `/usr` |
| launchd | 88% | launchd started |
| desktop | 100% | the window server took the screen |

The Wyse starts its USB controller before its disks, so there the bar is at 16% after `usb` and at 28% after `storage`. Its UEFI loader prints nothing on the screen unless it has to stop.

On a first start with packages in the card image the line under the logo says `Installing packages (3 of 40)` and the bar runs from 50% to 78% with them.

Every message still goes to the serial console and the kernel log, so `dmesg`, `/proc/kmsg`, the Console app, `/var/log/system.log` and `boot.log` on the card have the whole boot. Only the screen is quiet.

When the window server says hello, the bar fills. The kernel's picture stays on screen while the server gets ready, the server's first frame is the same picture, and it then cross-fades to the login window in about half a second (in at least 7 frames, so a slow screen still fades); the pointer appears when the server takes over. The text console never draws in between.

### Seeing the boot messages

- Put the word `verbose` in `cmdline.txt` on the card's FAT partition (one line of words, for example `verbose gpu3d=off`). The boot log then scrolls on screen as before and no logo is drawn.
- Press Esc, or Cmd+V (Windows+V on a PC keyboard), while the logo is up. The keyboard works from the `usb` step on: the kernel reads it at each later step and while it waits for the card, and all the time once launchd runs. The text console takes the screen with the log so far, then follows the boot; the window server still takes the screen when it starts.
- Bramble switches to the text console with the log so far by itself when:
  - the kernel panics;
  - no window server is installed;
  - no `windowserver` process has run for 10 s after launchd started (launchd gave up after its `RestartLimit` of three failures, or launchd itself is missing), or none has taken the screen within 60 s;
  - the window server dies after taking the screen and is not back within 4 s, as before.

  The log line `bootsplash: showing the boot messages: WHY` says which.

Test kernels (`qemu-exit` builds, used by `make test`, `make test-input` and the other serial tests) always boot verbose. There is no switch in System Settings: `cmdline.txt` sits outside the `bramble` folder, which is the only place Bramble writes on the boot partition apart from the files `softwareupdate` looks after, so it is edited on another computer.

On the Wyse 5070 the loader reads `cmdline.txt` from the first partition of the stick, or of the disk Bramble was installed on, and passes the words on (`flags` in `uefi/src/bootinfo.rs`). It knows two:

- `verbose`: the messages of the loader and the kernel are on the screen, then the desktop takes it.
- `console`: the same, and the text login keeps the screen and the keyboard until `desktop present`. The tests that type at the text login use a stick with this word (`text_stick` in the Makefile).

A start that hangs explains itself there too. While the picture is up, every idle core looks at the clock four times a second; when one step has taken more than 10 s, that core shows the log, and the last line names the step. This works when core 0 hangs with its interrupts off. Once the desktop has the screen it costs one load each time a core goes to sleep. Faults and panics show the log through a path that waits for no lock, because the core that stopped may hold it. `scripts/wyse-splash-test.py` checks all of this from pictures of the screen; its `hang` and `panic` cases need the test kernel (`make test-wyse-splash`).

### Before Bramble starts

`boot/config.txt` sets `disable_splash=1`, which turns off the firmware's rainbow square. What each board shows before the logo:

- **Pi 3B:** a black screen while `start.elf` loads (the rainbow square without `disable_splash=1`), then the logo.
- **Pi 4:** the same, from `start4.elf`. The bootloader's own diagnostic screen only appears when it finds nothing to start.
- **Pi 5:** the bootloader in the board's EEPROM shows its own screen with the Raspberry Pi logo and boot details for a moment. `config.txt` cannot turn that off; `DISABLE_HDMI=1` in the bootloader's EEPROM configuration does (`rpi-eeprom-config --edit` on Raspberry Pi OS). Bramble does not change the EEPROM.

### Tested in QEMU

`make test-bootsplash` boots the Pi 3B model with the simulated display engine (`GPU=sim`) and again with the CPU compositor, taking a screenshot every few tens of milliseconds:

- every screenshot of the boot screen has only the logo and the bar, and the bar moves forward;
- from the first logo to the login window there is no text console frame and no blank frame, and some screenshots catch the fade;
- `dmesg` on the serial console holds every boot line the serial console printed;
- `-append verbose` (QEMU's way of setting the firmware command line) shows the boot messages and no logo;
- Esc and Cmd+V during the boot screen bring up the text console with the log so far;
- a broken `windowserver.app` brings the text console back 10 s after launchd starts, and a missing one at once;
- a first start with eight packages in the card image shows `Installing packages (n of 8)` with the bar moving.

`BRAMBLE_SHOTS=DIR make test-bootsplash` keeps one screenshot of each case.

### Not tested, and how to test on hardware

Nothing here ran on a board. On each of the Pi 3B, Pi 4 and Pi 5, with a monitor on HDMI (HDMI0 on the Pi 4 and 5), a USB keyboard and the serial console attached:

1. Boot the card. Expect no rainbow square on the Pi 3B and Pi 4, a black screen, then the logo with the bar moving, then the login window fading in with no text in between. The serial console must show, in order, `bootsplash: logo at ...`, `bootsplash: 6% memory`, `16% storage`, `28% usb`, `40% network`, `50% files`, `78% services`, `88% launchd`, `bootsplash: 100% desktop; the window server takes the screen from the logo`, `desktop: fading from the boot logo to the login screen` and `desktop: the login screen replaced the boot logo in N ms over M frames`. Note N and M; N should be about 450.
2. Log in on the serial console and run `dmesg | head -40`: it must start with `Bramble 0.25.0 on Raspberry Pi ...` and hold the self-test and USB lines.
3. Reboot and press Esc as soon as the keyboard's caps lock light reacts (or after `usb...: keyboard` on the serial console). Expect `bootsplash: showing the boot messages: a key was pressed` and the boot log on screen. Repeat with Cmd+V (Windows+V).
4. On another computer add `verbose` to `cmdline.txt` (make the file if it is not there) and boot: the boot log scrolls on screen from the start and no `bootsplash:` lines appear. Remove the word again.
5. On the Pi 3B and Pi 5 run `gpu` after login to confirm the display engine composites; on the Pi 4 the fade runs on the CPU compositor. On a 1080p screen check that the fade looks smooth.
6. On a first start of a fresh card made with `make sdcard`, with `bramble-packages.cpio` copied to it, the serial console shows `mount: mmc0: bramble-packages.cpio holds 57 packages (356.1 MB)`, `pkg: installing 57 packages from the card image` and `pkg: installed 57 of 57 packages from the card image`, and the screen `Installing packages (n of N)` under the logo with the bar moving from half to about four fifths. Note how long the first start takes. At the next start expect `pkg: put N files of 44 packages back in /usr`; time it from power on to the login window against a card from before the packages moved out of `bramble-firmware.cpio`, since Bramble's SD driver now reads them instead of the firmware. `cog --version` must print `0.18.5 (WPE WebKit 2.54.4)`; note `free -m`. Then delete `bramble-packages.cpio` on another computer and start again: expect `mount: mmc0: no bramble-packages.cpio on the card, so it brings no packages to install` and the login window.
7. On the Pi 5, note what the bootloader shows before the logo, and whether `disable_splash=1` changes anything there.

## Shutting down

`poweroff`, `halt`, `reboot`, the power key, Restart and Shut Down in the Apple menu and the buttons on the login screen all end in the same sequence (`src/shutdown.rs`):

1. launchd is sent SIGTERM and stops its jobs in reverse dependency order: user agents first, then daemons, and a job only once every job naming it in `DependsOn` has stopped. Each job gets SIGTERM, then SIGKILL after its own `ExitTimeOut`. launchd gives up after 40 s; the kernel waits up to 45 s.
2. Every other process gets SIGTERM (stopped ones also get SIGCONT), and every app with windows is asked to quit as if its windows were closed.
3. Up to 5 s later, whatever is still running gets SIGKILL.
4. Volumes other than the SD card's are unmounted, the boot log is saved, every file system is synced and every block device flushed.
5. The board restarts or halts.

On the desktop a black screen with the logo, the step and a progress bar is shown from step 1 on. The serial console gets one `shutdown:` line per step, naming the processes signalled.

On the desktop the power key asks first (Shut Down is the default button); at the login screen and on a console without the desktop it shuts down at once.

### Tested in QEMU

`make test-launchd` (BOARD=virt, then BOARD=pi3 GPU=sim):

- the power key (`sendkey power`, HID usage 0x66 on QEMU's USB keyboard) asks and shuts down with the progress screen;
- `reboot` with a detached tmux session running a program, a daemonised background program and one that ignores SIGTERM: the first two write a file from their SIGTERM handler, the third is killed after 5 s, QEMU's board resets, and the files are on the card after the restart and in `fsck_msdos`-clean form afterwards;
- two daemons where one `DependsOn` the other are stopped in that order across the restart.

### Not tested, and how to test on hardware

- **Power keys on real keyboards.** Only the keyboard usage Power (0x66) in the boot keyboard report is read. Many PC keyboards send their power or sleep key as a System Control report (Generic Desktop page, usage 0x81), which is not read. To test: on a Pi 3, 4 or 5 with a USB keyboard that has a power key, log in to the desktop, press it, check the "Are you sure you want to shut down now?" dialog, press Return, and check the serial console shows `input: power key` and the `shutdown:` lines before `System halted`.
- **The Pi 5's own power button** is handled by its power chip, not by Bramble; pressing it does not start this sequence.
- **Restart on hardware** uses the watchdog reset on Pi 3 and 4 and PSCI on Pi 5, as before; only QEMU's Pi 3 reset was exercised. To test: run `reboot` with a program writing a file on SIGTERM (`termfile`, built from `user/linux/termfile/main.c`), and check the file after the board comes back.
- **USB drives** are unmounted and flushed with SYNCHRONIZE CACHE before power-off; this was not checked on a real drive. To test: copy a large file to a USB stick, run `poweroff` straight away, then check the file on another computer.
