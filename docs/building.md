# Building Bramble

Everything in this repository is built on a Mac, cross-compiled from the host: no Linux, and no
Dell or Raspberry Pi, is needed on the machine that does the building. This page is the path from
a fresh copy of the repository to a stick for the Dell Wyse 5070 and a card for the Raspberry Pi.

## What the build needs

| Tool | Why |
|---|---|
| rustup | the kernel and the userland. `rust-toolchain.toml` at the root of the repository pins the stable channel, the `aarch64-unknown-none` target and `rust-src` (the Wyse kernel builds its own `core` and `alloc` with them, so the pinned toolchain is what the build uses) |
| zig | cross-compiles the C ports in `sdk/ports` (git, ffmpeg, the shell libraries and the like) as `zig cc -target aarch64-linux-musl` / `x86_64-linux-musl`; the build brings its own musl, no other compiler is needed |
| python 3 | the small image builders: the vDSO that is built into the kernel, the `cpio` archives, `scripts/mkstick.py` and the stick layout checks |
| curl | fetches the Raspberry Pi boot firmware and the ports' own releases (each one checked against a digest pinned in its `build.sh`) |
| QEMU, `e2fsprogs` (both `brew install`) | optional; for `make run` and the QEMU-based tests, not for building an image |

`brew install rustup zig qemu e2fsprogs` and `rustup show` is the whole set-up. The first build
of a port downloads it; the download cache is `build/ports/dist/`, so a second build is quiet.

## The Dell Wyse 5070 stick

```
make BOARD=wyse usbstick
```

That builds, in one pass, the x86_64 kernel (`build/wyse/bramble-wyse.img`), the Rust userland
apps, the ports (`sdk/ports`) cross-built for `x86_64-unknown-linux-musl`, and the UEFI loader
(`uefi/`, target `x86_64-unknown-uefi`), then packs all of it into a 512 MiB GPT image with one
FAT32 partition, `build/wyse/stick.img` (`scripts/mkstick.py` writes the GPT and the FAT by hand,
so nothing else is needed to lay the disk out).

To put it on a stick, format a USB stick of at least 1 GiB, copy `build/wyse/stick.img` to a
file, and write the file to the whole device, for example on a Mac:

```
diskutil list                          # find the stick, say /dev/disk4
diskutil unmountDisk /dev/disk4
sudo dd if=build/wyse/stick.img of=/dev/rdisk4 bs=1m
```

The Wyse 5070 boots that stick under its own UEFI and ends at the desktop, without a shell.

## A Raspberry Pi card: one card for 3, 4 and 5

```
make sdcard
```

That builds all three Pi kernels (`build/{pi3,pi4,pi5}/kernel8.img`, copied into the card as
`bramble-<board>.img`), the apps and the ports for aarch64, and downloads the Raspberry Pi boot
firmware (bootcode, start.elf, fixup and `LICENCE.broadcom`) from
`github.com/raspberrypi/firmware` into `build/sdcard/`. The result is the contents of the card's
one FAT32 partition: make a FAT32 card (MBR) and copy the contents of `build/sdcard/` onto it.
The board picks its own kernel at start; see [docs/pi5.md](pi5.md) for how the selection line in
the boot log says which one ran.

Just the Pi 5 kernel, without the card, is `make BOARD=pi5`, which leaves
`build/pi5/kernel8.img`.

## What a first build does, and how long it takes

- The kernel: a few minutes per board; it is one Rust crate per kernel, built with the pinned
  stable toolchain.
- The ports: the first time each one runs it downloads its release, checks the digest, and
  cross-compiles it. The full `card-apps` set (the apps a card carries, plus git, ffmpeg, the
  shells and the other ports) is the slow part; it finishes in well under an hour on a modern
  Mac, and afterwards it is a no-op until a version or a flag changes.
- Nothing is built that cannot be rebuilt from this repository: the downloads are releases of
  their projects, pinned by digest in `sdk/ports/*/build.sh`. The parts of the repository that are
  other people's work are listed in [THIRD-PARTY.md](../THIRD-PARTY.md).

To run what you built: `make run BOARD=pi3` (QEMU) for the Pi, and the stick in the section
above for the Wyse.
