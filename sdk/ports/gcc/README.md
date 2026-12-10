# GCC, binutils and musl for Bramble

`make devtools` downloads the three release tarballs listed in `sources`, checks each against its pinned SHA-256, and builds them in Docker (Alpine 3.25, pinned by digest) with `inside.sh`. The result is `build/bramble-devtools.cpio`, which Bramble mounts at `/usr`.

musl is also built as a shared library. Its dynamic linker, `build/gcc/out/lib/ld-musl-aarch64.so.1` (the same file as `libc.so`), goes into the base system's `/lib` on the card and in the simulator. GCC still links static PIE by default; a specs file next to `cc1` adds `-dynamic`, which links against `libc.so` instead.

## Licences

- GCC is GPL-3.0-or-later with the GCC Runtime Library Exception. Programs compiled with it may use any licence.
- binutils is GPL-3.0-or-later.
- musl is MIT.

The archive contains GPL programs. Anyone who passes on `bramble-devtools.cpio`, on a card image, in a package repository or otherwise, must also offer the matching source code: the tarballs named in `sources` (their URLs and SHA-256s are there) together with `build.sh` and `inside.sh`, which are the complete build instructions. The simplest way is to publish the three tarballs next to the archive.
