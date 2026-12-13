# Packages read from the card

On a writable SD card, the files of an installed package stay on the card. `/usr` shows them through a read-only layer per package, the way macOS runs apps and libraries from disk, so they take no room in the in-memory file system and no RAM beyond the pages being used.

## How it works

- `pkg install` writes the package as `/Packages/NAME.pkg.new`, reads it back, renames the old copy to `NAME.pkg.old`, renames the new one to `NAME.pkg`, and mounts it over `/usr`. The package's files are served from that file's clusters, read-only. The install is recorded last, so a power cut leaves the old version or the new one.
- An upgrade mounts the new version over the old one. The old layer goes when nothing has its files open or mapped any more, and its `.old` file goes with it, or at the next start.
- `pkg remove` records the removal first, then takes the layer away and deletes the file.
- At each start every installed package is mounted from its file without reading its data: only the 96-byte header, the manifest and the file list. Packages that came from `bramble-packages.cpio` are mounted straight from that file's clusters and are not copied to `/Packages` at the first start; only a package that cannot be read in place there is copied to `NAME.pkg`. If the card's `bramble-packages.cpio` is removed, run `pkg install` again for its packages.
- Leftovers of an interrupted install are sorted out at the start: the copy whose version matches the record is kept, and a package that was never recorded is removed.
- Writing over a package's file puts a copy in memory that hides it, as with the developer tools; removing a package's own file fails with "Read-only file system". Layers of later packages sit above the developer tools, so a package file still hides the tools' copy.
- Without a writable card (QEMU virt, netboot, a read-only card), and for any package whose file cannot be mounted, the files go into memory as before.
- `df` has a `packages` row for `/usr` with the size served from the card, and About This Bramble shows "Package files" under Memory.

`make test-cardpkg BOARD=pi3` checks this in QEMU on a 4 GB card.

## Testing on a Pi

On a Pi 3B, 4 or 5 with a card made by `make sdcard`:

1. Start it. The boot log (and `dmesg`) should have, after the packages are installed at the first start:

   ```
   pkg: 61 packages are read in place from the card (NNNN files in /usr, 366 MB not copied into memory)
   ```

   and no line `pkg: put ... files of ... packages back in /usr`.
2. Run `df` and `free -m`. The `ramfs` row should show a few MB used and the `packages` row about 366 MB at `/usr`. `free -m` should show about 366 MB more free than the same card on a kernel without card packages.
3. Run `cog --version`, `python3 -c 'print(42)'`, `ffmpeg -version`, `git --version`, `ssh -V`, `psql --version` and `erl -noshell -eval 'halt().'`.
4. Open the browser from the Launchpad and load a page; Activity Monitor should show the browser's memory but About This Bramble should still say "Package files ... read from the SD card, not held in memory".
5. Run `swapctl default 1G`, restart, and check `swap: ... on`. Run `python3 -c 'b = bytearray(1500 << 20); b[::4096] = bytes([1]) * len(range(0, len(b), 4096)); print(len(b) >> 20)'` and then `git --version`: both should finish, with no stall.
6. `pkg remove git`, `pkg install git`, then pull the power during a `pkg install` of a large package (such as `wpewebkit` after removing `browser`, `cog` and `wpewebkit`). At the next start expect one of
   ```
   pkg: wpewebkit: removed what an interrupted install or removal left on the card
   pkg: wpewebkit: finished what the last stop interrupted; 2.54.4 is installed
   ```
   or nothing, and `ls /Packages` should have no `.pkg.new` or `.pkg.old` files. `pkg verify` should pass.
7. Move the card to a kernel without card packages and back: both should start, the older one copying the files into memory again.

Untested on hardware: read speed and page-fault latency of a real card under memory pressure, power cuts on a real card (QEMU kills only), and the Pi 5's card controller with this read pattern.
