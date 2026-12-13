# Packages for two machines

The Wyse 5070 runs x86_64 and the Pis run aarch64, from one package server. This says which rules
and scripts need an amd64 half, how the index carries both machines side by side, and how `pkg`
and the Packages app choose.

Nothing here is published yet. `sdk/ports` builds x86_64 ports into `build/x86_64/`, and the rules
below are the ones that have to learn about them.

## What produces a package list today

Three separate paths end in the same signed index:

1. **Ports** (`make archivers`, `libs`, `tools`, `servers`, `card-apps`, …). Each `sdk/ports/*/build.sh`
   writes `NAME.app`/`NAME.pkg` plus `NAME.version` into `$(APPS_DIR)`, `$(LIBS_DIR)`, `$(TOOLS_DIR)`
   or `$(SERVERS_DIR)`. `make publish-ports` (Makefile:1057-1080) copies `NAME.app` and
   `NAME.version` to the repo host's `prebuilt/`, then `scripts/repo-index.sh` turns
   `sdk/packages.txt` plus those files into `recipes`, and `scripts/pkgrepo.py build` signs them.
2. **Debian trees** (`make debian-base`, `debian-gtk`, `debian-firefox`, then `debian-pkgs`,
   `debian-firefox-pkgs`, `debian-repo`). Makefile:340-343 names the `.list` files;
   `scripts/debroot.py` builds and packs them, writing `NAME.recipes`; `make debian-repo`
   (Makefile:380-387) concatenates the three `.recipes` into `local.recipes` and runs the same
   `pkgrepo.py build`.
3. **SDK apps** (the Rust programs under `user/`), packed by `make card-apps` (Makefile:788-798)
   through `bramble-app build`, and the one-shot programs at Makefile:946-950 with
   `PACK_ARCH=$(PACK_ARCH_$(BOARD))` passed explicitly to `pack`.

The index itself is `scripts/pkgrepo.py`: `entries()` (scripts/pkgrepo.py:100) reads
`NAME VERSION FILE SUMMARY`, `build()` (scripts/pkgrepo.py:162) writes `pool/NAME-VERSION.app`,
`index`, `pool/index-large` (packages over 64 MiB), `meta` and `pool/meta`, each with a `.sig`.

## Which pieces need an amd64 half

| Piece | Line | What it does today | What it needs |
|---|---|---|---|
| `DEBIAN_DIR` and the tree names | Makefile:318, 327-343 | one tree per variant under `build/debian/` | `build/debian-amd64/` (or `build/debian/<arch>/`) as a second `DEBIAN_DIR`, and the `DEBIAN_LISTS_*` variables stay shared — the `.list` files are arch-independent names |
| `debroot.py` arch | scripts/debroot.py:19 | `ARCH = "arm64"` module constant, used in the `build` log line (scripts/debroot.py:465) and the sources manifest header (scripts/debroot.py:433) | an `--arch` argument defaulting to `arm64`; the Debian `Packages` file fetched at scripts/debroot.py:106 is then `binary-amd64/Packages.xz`, which already exists on the mirror |
| `debroot.py` docker platform | scripts/debroot.py:507, 515 | `--platform linux/arm64` hard-coded in `configure` and `run` | `--platform linux/$arch` from the same argument |
| `debroot.py` python include path | Makefile:337 | `-I/usr/include/aarch64-linux-gnu/python3.13` | `-I/usr/include/x86_64-linux-gnu/python3.13` for amd64; this is the only path in the rules that names the Debian arch triple |
| `debroot.py pack` recipes | scripts/debroot.py:656 | writes `NAME VERSION FILE SUMMARY` | the arch comes from the package file, so nothing changes here if the format change below is done in `pkgrepo.py` |
| `pack --arch` | tools/pack/src/main.rs:111, 315 | refuses a program whose `e_machine` is not `PACK_ARCH` | already correct: `PACK_ARCH_wyse := x86_64` (Makefile:46) makes every `pack` call for the Wyse pack x86_64 |
| `ZIG_TRIPLE_$(BOARD)` | Makefile:37-41 | `aarch64-linux-musl` except `wyse` | already correct; the launchers (Makefile:374, 397) follow it |
| `PORT_ARCH` | Makefile:52-53 | follows `PACK_ARCH` | already correct; `sdk/ports/lib.sh` takes the triple, tuning and `file` strings from it |
| the per-arch build folders | Makefile:102-104, 117-119, 983-986, 1159-1161, 1292-1295, 1312-1315 | `APPS_DIR`, `CARD_APPS_DIR`, `PORTS_WORK`, `LIBS_WORK`, `TOOLS_WORK`, `SERVERS_WORK` are one folder each | already correct: every one of them moves under `build/<arch>/` when `PORT_ARCH` is not aarch64, so an x86_64 build cannot overwrite an aarch64 tree |
| `publish-ports` | Makefile:1063-1076 | copies one `APPS_DIR` to `prebuilt/` | must copy from `build/x86_64/apps` into `prebuilt/` alongside the aarch64 files; the index then has to tell them apart (below) |
| `repo-index.sh` | scripts/repo-index.sh:20-30 | `prebuilt/NAME.app` + `NAME.version`, else the newest pool copy | must read the arch out of each `.app` rather than assume one, and pass it to the recipes |

`scripts/debroot-configure.sh` runs inside the container and uses whatever libc the tree holds, so
it needs no arch change beyond the `--platform` flag.

## The index layout for two machines

One index, one serial, one signature, with the machine on every package line after the summary:

```
bramble-repo 2
serial 1750000000
package NAME\tVERSION\tSIZE\tDIGEST\tpool/NAME-VERSION.app\tSUMMARY\tARCH
```

- `ARCH` is `aarch64` or `x86_64`, the same two words `pack --arch` and `PACK_ARCH` already use.
- A name and version that exists for both machines keeps the unsuffixed pool file for the first
  one published and takes `pool/NAME-VERSION-x86_64.app` for the other. The rule at
  scripts/pkgrepo.py:186 (a published version may not change contents) then holds for both, and
  every URL that works today keeps working.
- `pool/index-large` and `pool/meta` carry the same field in the same position, as
  `bramble-repo-large 2` and `bramble-meta 2`.

The alternative — separate repositories per arch — was rejected: `pkg repo URL` (src/shell/pkg.rs,
`repo()`) holds one URL in one file, so a machine would have to be told twice which half it wants,
and the preinstall bundles (`preinstall/`) already name one repository.

## How `pkg` picks the machine's arch

- The format constant is `FORMAT` at src/shell/pkg.rs:25, parsed in `parse_index()`
  (src/shell/pkg.rs:126). It must accept both `bramble-repo 1` (every package is mine) and
  `bramble-repo 2` (filter on the trailing field).
- The per-package struct is `Package` (src/shell/pkg.rs:32) and the split is
  src/shell/pkg.rs:140-143; the trailing field is read there, before the `size` and `digest`
  checks.
- The machine is known at compile time: `cfg(target_arch)` is already used in this tree, e.g.
  src/shell/group/trace.rs:10 and :55. One `const MINE: &str = if cfg!(target_arch = "x86_64") { "x86_64" } else { "aarch64" };`
  next to `FORMAT` is enough; the filter is one comparison per line, no allocation.
- `pool/index-large` is `parse()` in src/shell/pkg/large.rs:13, which prepends `super::FORMAT` and
  reuses `parse_index`. Bumping `FORMAT` there to `bramble-repo-large 2` and filtering in the same
  function keeps both files consistent.
- `update()` (src/shell/pkg.rs:862) verifies the signature before parsing, so the arch field is
  covered by the existing signature with no new code.
- `update_meta()` (src/shell/pkg.rs:207) already tries `pool/meta` then `meta`; the `meta` format
  constant is `META_FORMAT` at src/shell/pkg.rs:29 and is parsed by `parse_meta()`
  (src/shell/pkg.rs:168). It needs `bramble-meta 2` accepted and the arch field skipped; a meta
  line for a package that is not in the index is already ignored.

## How the Packages app picks it

The app does not read the index itself: it reads the kernel's listing, `pkg::listing()`
(src/shell/pkg.rs:1311), through the control socket (`"packages"` in src/shell/ctl.rs:81), and
parses the tab-separated `pkg` rows in `parse_state()` (sdk/apps/packages/src/main.rs:161, the
`splitn(12, '\t')` at :177).

Because the filtering happens in `parse_index`, a package for the other machine never reaches
`listing()`: the app shows only what this machine can install, and no app-side change is needed.
The one place that would need it is `pkg info NAME` for a name that exists for both machines —
`listing()` writes one row per name (src/shell/pkg.rs:1326-1352), so the row is the machine's own.

## Order to build it

1. `pack` writes `arch = aarch64` into the `.app` manifest (tools/pack/src/main.rs:121,
   `manifest()`), and `pkg info` shows it. Nothing depends on it yet.
2. `pkgrepo.py` reads the arch from the manifest and emits `bramble-repo 2`; `make test-repo`
   covers a repository holding both machines.
3. `src/shell/pkg.rs` accepts v2 and filters; v1 stays readable.
4. `repo-index.sh` reads arches from the files, `debroot.py` takes `--arch`, and the Wyse rules
   point `DEBIAN_DIR` and `publish-ports` at the amd64 tree.

Steps 1 and 2 touch nothing in the kernel, so the aarch64 images keep working throughout.

## What the ports do now

`sdk/ports/lib.sh` takes every machine-dependent name from `PORT_ARCH` (aarch64 by default, x86_64
for the Wyse, set by the Makefile from `PACK_ARCH`): the musl triple configure is told
(`PORT_HOST`), `CMAKE_SYSTEM_PROCESSOR` (`PORT_CMAKE_PROCESSOR`), the `file` strings the archive
and program checks look for (`PORT_FILE_ARCH`, `PORT_FILE_OBJECT`, `PORT_FILE_PROGRAM`), the tuning
(`PORT_TUNE`, `-march=goldmont -mtune=goldmont` on x86_64: SSE4.2 and POPCNT, no AVX, and zig has
no `goldmont-plus` model), the PIE flags (`PORT_PIE_FLAGS`, `PORT_PIE_LINK`; empty on aarch64,
because zig already links static-pie there from `-static`), the names a port's own configure wants
(`PORT_CPU`, `PORT_GDB_SYSCALLS`, `PORT_CPU_FAMILY`, `PORT_CPU_MODEL`), and the Rust triple for the
launchers (`PORT_RUST_TRIPLE`).

Three helpers keep the port scripts short: `bramble_tool` hands aarch64 back to `bramble-app`'s
wrappers unchanged and writes per-target wrappers into the work folder for x86_64;
`bramble_program_cflags` and `bramble_program_ldflags` put the arch's tuning and PIE flags in front
of a port's own flags.

Built for x86_64 in `build/x86_64/` and verified as `ELF 64-bit LSB pie executable, x86-64 ...
static-pie linked`: bzip2, jq, xz, less, curl, tar, gzip, git, vim, sqlite3, make, bc, dc, awk,
tmux, libarchive (bsdtar/bsdcpio/bsdunzip), toybox, mandoc, traceroute, netcat, iperf3, plus the
libraries zlib, brotli, expat, libpng, freetype, harfbuzz, ncurses and openssl (all `.a` archives
holding x86-64 objects).

The browser ports (`brotli` and the rest that build in the Alpine container) take `PORT_ARCH` into
the container, where `browser-inside.sh` writes `/etc/ld-musl-$PORT_ARCH.path` and adds
`$PORT_TUNE` to CFLAGS/CXXFLAGS. They need Docker running; brotli's sources were built for x86_64
here, but the container path itself was not exercised.

### What is not built yet, and why

- **The C++ ports that link Bramble's libstdc++** (`libebml`, `taglib`, and `libmatroska` on top of
  `libebml`) need an x86_64 `devtools` tree: `build/gcc/out/usr` holds aarch64 headers and
  `libgcc.a` only. `sdk/ports/cxx.sh` now says so in one line instead of failing inside the linker.
  Building that toolchain is `make devtools` for x86_64, which is the gcc/libstdcxx work this task
  was told not to do.
- **NASM-based assembly** in `dav1d`, `libjpeg-turbo` and `libass` is switched off on x86_64 when
  `nasm` is not on PATH, because meson/configure stop with an error otherwise. The libraries are
  correct without it and the aarch64 builds keep their assembly (built with the compiler, no nasm).
  Installing nasm and re-running those three ports gives them their SIMD.
- **`ffmpeg`, `vlc`, `mesa`, `sdl2`, `wpewebkit`, `cog`, `icu`, `python3`, `cmake`, `ninja`,
  `pkgconf`, `gdb`, `strace`, `erlang`, `elixir`, `postgresql`, `nginx`** are long or depend on the
  toolchain above; they were not attempted here.
