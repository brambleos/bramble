# Shutting down

`poweroff`, `halt`, `reboot`, the power key, Restart and Shut Down in the Apple menu and the buttons on the login screen all end in the same sequence (`src/shutdown.rs`):

1. launchd is sent SIGTERM and stops its jobs in reverse dependency order: user agents first, then daemons, and a job only once every job naming it in `DependsOn` has stopped. Each job gets SIGTERM, then SIGKILL after its own `ExitTimeOut`. launchd gives up after 40 s; the kernel waits up to 45 s.
2. Every other process gets SIGTERM (stopped ones also get SIGCONT), and every app with windows is asked to quit as if its windows were closed.
3. Up to 5 s later, whatever is still running gets SIGKILL.
4. Volumes other than the SD card's are unmounted, the boot log is saved, every file system is synced and every block device flushed.
5. The board restarts or halts.

On the desktop a black screen with the logo, the step and a progress bar is shown from step 1 on. The serial console gets one `shutdown:` line per step, naming the processes signalled.

On the desktop the power key asks first (Shut Down is the default button); at the login screen and on a console without the desktop it shuts down at once.

## Tested in QEMU

`make test-launchd` (BOARD=virt, then BOARD=pi3 GPU=sim):

- the power key (`sendkey power`, HID usage 0x66 on QEMU's USB keyboard) asks and shuts down with the progress screen;
- `reboot` with a detached tmux session running a program, a daemonised background program and one that ignores SIGTERM: the first two write a file from their SIGTERM handler, the third is killed after 5 s, QEMU's board resets, and the files are on the card after the restart and in `fsck_msdos`-clean form afterwards;
- two daemons where one `DependsOn` the other are stopped in that order across the restart.

## Not tested, and how to test on hardware

- **Power keys on real keyboards.** Only the keyboard usage Power (0x66) in the boot keyboard report is read. Many PC keyboards send their power or sleep key as a System Control report (Generic Desktop page, usage 0x81), which is not read. To test: on a Pi 3, 4 or 5 with a USB keyboard that has a power key, log in to the desktop, press it, check the "Are you sure you want to shut down now?" dialog, press Return, and check the serial console shows `input: power key` and the `shutdown:` lines before `System halted`.
- **The Pi 5's own power button** is handled by its power chip, not by Bramble; pressing it does not start this sequence.
- **Restart on hardware** uses the watchdog reset on Pi 3 and 4 and PSCI on Pi 5, as before; only QEMU's Pi 3 reset was exercised. To test: run `reboot` with a program writing a file on SIGTERM (`termfile`, built from `user/linux/termfile/main.c`), and check the file after the board comes back.
- **USB drives** are unmounted and flushed with SYNCHRONIZE CACHE before power-off; this was not checked on a real drive. To test: copy a large file to a USB stick, run `poweroff` straight away, then check the file on another computer.
