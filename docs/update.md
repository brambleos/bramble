# Software updates

`softwareupdate` updates Bramble itself, which until now meant copying `bramble-pi*.img` and `bramble-firmware.cpio` to the card on a Mac. Apps and ports keep updating with `pkg`. Both use the same repository and the same Ed25519 key.

| | Pi 3B | Pi 4 | Pi 5 | Wyse 5070 |
|---|---|---|---|---|
| Find, download, check, install into set A or B | QEMU-tested | same code, not run | same code, not run | QEMU-tested |
| Try once | firmware's tryboot, untested on hardware | firmware's tryboot, untested on hardware | firmware's tryboot, untested on hardware | the UEFI loader checks and starts the slot, QEMU-tested |
| Keep after a healthy start, or fall back | QEMU-tested, firmware simulated | same code, not run | same code, not run | QEMU-tested, power cuts included |

QEMU has no Raspberry Pi firmware, so `make test-update` plays the firmware's part: it reads `config.txt` or, after a restart that asked for tryboot, `tryboot.txt` from the card image, and starts what it names. Everything else is the real kernel on a real FAT card image.

## Releases

A release is published like packages, under the repository root:

```
system/pi3/index
system/pi3/index.sig
system/pi3/0.7.1/bramble-pi3.img
system/pi3/0.7.1/bramble-pi3.cpio
system/pi4/...
```

`index` is signed with the repository key (`index.sig`, 64 bytes in hex):

```
bramble-system 1
board pi3
serial 1765300000
version 0.7.1
notes One line about the release
file kernel 4718592 <sha512 hex> system/pi3/0.7.1/bramble-pi3.img
file initramfs 13421772 <sha512 hex> system/pi3/0.7.1/bramble-pi3.cpio
```

The serial may never go down: `bramble-update.txt` keeps the highest serial seen, and an older index is refused. Paths must be `system/BOARD/VERSION/NAME`, so a signed index cannot point anywhere else.

The release initramfs is the normal `bramble-firmware.cpio` with one file put in front, `bramble-release`:

```
bramble-release 1
board pi3
version 0.7.1
```

That is how a running Bramble knows which release it is. A card started from the factory files has no such file and counts as the version built into the kernel.

To build one (nothing is published):

```sh
make system-release RELEASE_KEY=/path/to/repo.key RELEASE_VERSION=0.7.1 RELEASE_NOTES="One line"
```

This runs `make sdcard` and then `scripts/sysrelease.py`, and leaves the folder in `build/system-release`. `RELEASE_SERIAL` defaults to the time. Publishing means copying `build/system-release/system` next to `index` and `pool/` in `/media/drive3/bramble` on midi-serv, and letting nginx serve `system/` too (today it serves only `index`, `index.sig` and `pool/`). Both need a go-ahead.

## What happens on the card

Only these names at the top of the boot partition are ever opened, written or removed, each by exact name; nothing is listed or moved:

- `config.txt`: only this board's `kernel=` and `initramfs` lines change. The first time, the `initramfs bramble-firmware.cpio 0x20000000` line under `[all]` moves into each board's section so the other boards keep starting exactly what they started before. A card with `os_prefix`, `include`, `ramfsfile`, `auto_initramfs`, or a kernel set under another filter, or one that starts a kernel `softwareupdate` did not install, is left alone.
- `tryboot.txt`: `config.txt` pointed at the new set.
- `bramble-update.txt`: the state (`ready`, `trying`, `committed`, `failed`), the files with their sizes and SHA-512, and the highest serial seen.
- `bramble-BOARD-a.img`, `bramble-BOARD-a.cpio`, `bramble-BOARD-b.img`, `bramble-BOARD-b.cpio`, and each of these names with `.part` while it is written.

The factory `bramble-BOARD.img` and `bramble-firmware.cpio`, the card's packages in `bramble-packages.cpio`, the other boards' files, the firmware, the `bramble` folder and anything else people keep on the card are never touched. A release initramfs holds no packages: after an update Bramble reads the card's `bramble-packages.cpio` as before.

Steps:

1. `softwareupdate -i` fetches the index and checks its signature, board, serial and version. It picks the set that is not running (factory → A, A → B, B → A) and checks there is room.
2. Each file streams into `NAME.part` while it is hashed. Its size and SHA-512 must match the index. It is then read back from the card and hashed again, and only then swapped in as `NAME`. A file that fails either check is removed, and nothing else has changed.
3. `tryboot.txt` is written, then `bramble-update.txt` (`ready`). `config.txt` is not touched.
4. `softwareupdate --restart` checks both files on the card against the state once more and checks `tryboot.txt`. It writes `trying`, sets the firmware's one-shot tryboot flag and restarts.
5. The firmware clears the flag and starts from `tryboot.txt`. Bramble sees `trying` and a `bramble-release` that matches, and waits until the system has run for 20 seconds with the card writable. That is longer than the 15-second watchdog, so a new kernel that hangs is reset before it is kept. Then it replaces `config.txt` with the version pointing at the new set, writes `committed` and removes `tryboot.txt`.
6. If the new set never gets that far (a crash, a hang, the watchdog or a power cycle), the firmware starts from `config.txt` again, which still names the old set. That Bramble sees `trying` with a different `bramble-release`, writes `failed` with a note, and removes `tryboot.txt`.

Every file is written to `NAME.part` and swapped in with a new FAT operation, `replace`, so a power cut leaves the old file or the new one, never a mix. The swap:

1. Erase the `.part` entry. Its clusters stay allocated, so a cut here only loses clusters.
2. Rewrite the target's directory entry, start cluster and size, in one sector write.
3. Free the old clusters.

No cluster is ever in two files. `make test-fs SUITE=replace` cuts the power at every device write of a swap (FAT12, 16 and 32, three tear positions each), then checks:

- `config.txt` is always the old file or the new one;
- the personal files are unchanged;
- fsck finds no cross-linked files.

## Pi 3B and tryboot

Raspberry Pi's bootloader documentation ("Fail-safe OS updates (tryboot)") says all Raspberry Pi models support tryboot. The one exception it notes is the Pi 4 rev 1.0 and 1.1, where the flag lives in the EEPROM, which must not be write-protected. Canonical's piboot A/B updates use tryboot on every Pi Ubuntu supports, the Pi 3 included. So Bramble uses tryboot on all three boards and does not invent its own scheme.

It is as safe as it can be even if a Pi 3B's firmware ignored the flag. In that case:

- the restart would start from `config.txt`, the old set;
- Bramble would record `failed`, with "did not start, or the firmware did not try it" as the cause;
- the card would stay on the working system.

A watchdog and boot counter of Bramble's own was considered and rejected. A new kernel that dies before it arms the watchdog would stay stuck on the new set until someone copied files by hand, which is worse than tryboot's guarantee.

## Restarting with tryboot

The flag is set through the firmware mailbox with the property tag `0x00038064` (set reboot flags, bit 0 = tryboot), and read back with `0x00030064`. These numbers are not on Raspberry Pi's documentation pages or in the firmware wiki's property list. They come from the public descriptions of the Linux patches that implement `reboot '0 tryboot'`; no GPL code was read or copied. If the firmware does not answer the tag, `softwareupdate --restart` stops with an error, puts the state back to `ready`, and does not restart. If the firmware takes the flag but cannot read it back, the log says so and it restarts anyway; if the flag did not stick, the result is a safe fallback. Then Bramble resets the way `reboot` does (the PM watchdog on the Pi 3B and 4, PSCI on the Pi 5), as Linux does after setting the same flag.

Where the firmware passes a device tree with `/chosen/bootloader/tryboot`, Bramble logs it at boot (`update: the firmware says tryboot=1`). The decision itself does not rely on it.

## Wyse 5070 and the two slots

The Wyse 5070 starts from a FAT volume on a USB stick or on its own disk. The files at the root of that volume are the factory set. Two folders, `bramble-a/` and `bramble-b/`, each hold one more set: `bramble-wyse.img` and `bramble-firmware.cpio`. A small text record, `bramble-boot.txt`, says which set starts:

```
bramble-boot 1
good root
trial a
used none
file a    kernel 6650208 <sha512 hex>
file a    cpio 20639920 <sha512 hex>
```

`good` is the set that starts: `root`, `a` or `b`. `trial` is the set to try once, and `used` is `none` until the loader has started it. The two `file` lines are there exactly when a trial is armed. The values are four characters wide, so the loader can stamp `used` in place. The writer is `Record` in `src/update/plan.rs`, the loader's reader is `uefi/src/bootfile.rs`, and `tools/update-host` tests one against the other. A disk with no record, or a damaged one, starts the files at its root.

At each start the loader:

1. reads the record;
2. if a trial is armed and not used yet, reads both of its files and checks their size and SHA-512 against the record. The bytes it checked are the bytes that run; the files are not read twice;
3. stamps `used`, flushes, and reads the stamp back through a fresh open. Only then does the trial start. If the stamp will not keep, the good set starts, because an unmarked trial could be tried for ever;
4. otherwise starts the good set. If the kernel of a good slot cannot be read, the files at the root start instead, kernel and firmware archive together.

The kernel learns from the loader which set it came from and whether it is the trial (`bootinfo.rs`, the words after the first 184 bytes).

Only a trial is checked. Hashing 27 MB costs 100 to 200 ms on the 5070 (published SHA-512 figures for this core are 11 to 18 cycles per byte), which is too much for every start. So a good set whose files were damaged after it was kept is not noticed. The way out is to delete `bramble-boot.txt` on another computer; the machine then starts the files at the root.

The kernel side is the card's engine: each file streams into a `.part` file while it is hashed, is read back and hashed again, and the index is signed with the repository's Ed25519 key. `bramble-update.txt` carries `ready`, `trying`, `committed` and `failed`. Reading back and hashing go 64 KB at a time, and everything else on the core runs in between. Three things differ from the card:

- The disk may attach after the early boot, so the question "is this the trial?" stays open until the disk can be read. It is asked once a second until then, and never again after.
- `softwareupdate --restart` arms the record, and that is the one-shot; there is no tryboot flag. If the power goes between arming the record and writing `trying`, the next start is still a trial and is treated as one.
- A stick written before there were slots has a loader that would never look at them, so `softwareupdate -i` refuses there and says to write the stick again.

A trial that has run for 20 seconds with a writable disk is kept: `good` becomes its set and the state `committed`. A trial that did not start is disarmed: the state is `failed`, and the previous set runs.

"Install Bramble" copies the set the machine runs from, and always to the root of the new disk.

`ctl update` reports the board, the running version, the set that starts (`factory`, `a` or `b`) and the phase; System Settings shows that and runs `softwareupdate` for the user, as on the card.

## Settings

System Settings has a General pane with a Software Update section. It shows:

- the running release;
- the board;
- which set the card starts from;
- the last update.

It has three buttons:

- **Check for Updates** runs `softwareupdate -l`.
- **Update Now** runs `softwareupdate -i -a`, packages included.
- **Restart Now** runs `softwareupdate --restart`.

Each runs in a hidden shell. That is why Settings now has the `shell` permission. When `sudo` asks for a password, the pane shows a password field and passes what is typed straight to it. The last lines of output are shown under the buttons.

## Testing on hardware

You need a Mac and the Pi on the same network, a serial console or screen, and a card made with `make sdcard`. Steps 1 to 3 keep everything on your own machine; nothing is published.

1. Make a throwaway repository on the Mac:
   ```sh
   python3 scripts/pkgrepo.py keygen /tmp/test.key          # prints the public key
   make sdcard
   python3 scripts/sysrelease.py build /tmp/www /tmp/test.key 0.7.1 0 \
       pi3=build/sdcard/bramble-pi3.img,build/sdcard/bramble-firmware.cpio \
       pi4=build/sdcard/bramble-pi4.img,build/sdcard/bramble-firmware.cpio \
       pi5=build/sdcard/bramble-pi5.img,build/sdcard/bramble-firmware.cpio
   : > /tmp/empty && python3 scripts/pkgrepo.py build /tmp/empty /tmp/www /tmp/test.key
   python3 -m http.server 8471 -d /tmp/www
   ```
2. On the Pi, as root:
   ```sh
   pkg repo http://MAC-ADDRESS:8471/ PUBLIC-KEY
   softwareupdate -l          # * Bramble 0.7.1 for pi3 (...)
   softwareupdate -i          # Bramble 0.7.1 is ready. ...
   softwareupdate --status    # phase ready, next a
   softwareupdate --restart
   ```
   Expect `update: tryboot flag set` before the restart. If it says `the firmware did not accept the tryboot flag`, write down the board, the firmware date (`vcgencmd version` on Raspberry Pi OS) and stop: the card is unchanged.
3. Watch the next start. Expect `update: trying Bramble 0.7.1 from slot a; it is kept once this start is healthy`, and about 20 seconds after the desktop or shell is up, `update: Bramble 0.7.1 is now the system on this card (slot a); 0.7.0 stays as the fallback`. `softwareupdate --status` shows `running 0.7.1`, `slot a`, `phase committed`. On the Mac, the card's `config.txt` has `kernel=bramble-pi3-a.img` and `initramfs bramble-pi3-a.cpio 0x20000000` under `[pi3]`; `tryboot.txt` is gone. Everything else on the card is as it was.
4. Fallback: publish a broken 0.7.2 whose kernel is random bytes, and install it:
   ```sh
   head -c 65536 /dev/urandom > /tmp/broken.img
   python3 scripts/sysrelease.py build /tmp/www /tmp/test.key 0.7.2 0 pi3=/tmp/broken.img,build/sdcard/bramble-firmware.cpio
   ```
   Then on the Pi run `softwareupdate -i --restart`. The screen stays black. Power-cycle. Expect `update: Bramble 0.7.2 did not start, so this card went back to 0.7.1`, and `softwareupdate --status` shows `phase failed`.
   If the Pi 3B instead shows that line straight after the restart, with no black screen and no `trying` line, its firmware ignored the tryboot flag. Write that down: updates stay safe on such a firmware but can never be tried.
5. Settings: open System Settings › General, press Check for Updates, then Update Now (enter the password if `sudo` asks), then Restart Now. Expect the same log lines.
6. Afterwards: `pkg repo http://62.31.7.76:8471/` puts the real repository back.

On the Pi 4 rev 1.0 or 1.1, check first that the EEPROM is not write-protected; on those boards the tryboot flag is kept in it.

## Untested

- The firmware's tryboot on all three boards, the mailbox tag numbers, and the `/chosen/bootloader/tryboot` property. QEMU has no Raspberry Pi firmware.
- Whether the flag survives Bramble's own reset path: the PM watchdog on the Pi 3B and 4, PSCI `SYSTEM_RESET` on the Pi 5.
- The Pi 4 and Pi 5 kernels: the shared code compiles and passes clippy, but QEMU's `raspi4b` has no SD card set-up in these tests and there is no Pi 5 machine.
- The General pane: `make test-gui` opens it from Spotlight and checks it shows the status, but no test presses its buttons or types a `sudo` password into it.
- Downloads of a full-size initramfs (13 MB and more) over the real network.
