# Bramble app SDK

A Bramble app is a static PIE executable for aarch64-linux-musl, packed with the
`pack` tool into a single `.app` file. This SDK gives you a Rust and a C template
and a `bramble-app` helper that creates a project, builds it and packs it.

## What you need

- Rust (https://rustup.rs) with the musl target, for Rust apps:
  ```
  rustup target add aarch64-unknown-linux-musl
  ```
  The Rust template links with `rust-lld`, which ships with Rust, so no musl
  cross toolchain is needed. If Homebrew's Rust is also installed, put
  `~/.cargo/bin` first on your PATH, or cargo will not find the musl target.
- zig (https://ziglang.org/download) on your PATH, for C apps.

## Build a Rust app

1. Create the project (this writes a folder with the name you give):
   ```
   bramble-app new rust myapp
   ```
2. Build and pack it:
   ```
   cd myapp
   bramble-app build            # debug build
   bramble-app build --release  # optimised build
   ```
   This writes `myapp.app` in the project folder.

## Build a C app

1. Create the project:
   ```
   bramble-app new c myapp
   ```
2. Build and pack it:
   ```
   cd myapp
   bramble-app build --release
   ```
   `bramble-app build` runs `zig cc` for you. The project's `Makefile` builds the
   same binary with `make`, without packing it.

## Port an existing project

Bramble runs Linux arm64 programs built against musl: processes (fork, exec,
wait), pipes, signals, files, links and terminals behave as on Linux (the main
README lists the system calls). To port a project, add a `Bramble.toml` with at
least `name` and `version` to its folder and run:

```
bramble-app port
```

It writes `cc`, `c++`, `ar` and `ranlib` wrappers into `.bramble/bin` that call
`zig cc -target aarch64-linux-musl` with the flags Bramble needs, puts them first
on PATH and in CC, CXX, AR and RANLIB, then builds with the first of these it
finds:

| Found | Runs | Binary it packs |
|---|---|---|
| `build = "..."` in Bramble.toml | that command with `sh -c` | `NAME` |
| `Cargo.toml` | `cargo build --release` for aarch64-unknown-linux-musl, with the PIE flags passed by `--config`, so the crate needs no changes | `target/aarch64-unknown-linux-musl/release/NAME` |
| `CMakeLists.txt` | `cmake` with a Linux aarch64 cross setup into `build-bramble`, then `cmake --build` | `build-bramble/NAME` |
| `configure` | `./configure --host=aarch64-linux-musl --disable-shared --enable-static`, then `make` | `NAME` |
| `Makefile` | `make CC=... AR=...` | `NAME` |

Set `binary = "path/to/program"` in Bramble.toml when the program is not called
`NAME` or lives elsewhere. The other settings below apply too. Crates that build
C code with the `cc` crate get the same wrappers. `sdk/port-examples` has a make
project with a static library, a CMake project and a plain Cargo crate that runs
another program through `std::process::Command` and uses threads.

To drive the build yourself, `eval "$(bramble-app env)"` sets the same
variables in your shell, then pack the result as shown under Exact build flags.

Threads (pthreads, `std::thread`), `fork`/`exec`, signals and IPv4 sockets work
(sockets need the `network` permission). Not supported yet: IPv6, shared
libraries and `dlopen`.

## Settings

Each project has a `Bramble.toml`:

```toml
name = "myapp"
version = "1.0.0"
permissions = []
```

`bramble-app build` reads the name and version from here and passes them to
`pack`. `permissions` may list any of `home`, `drives`, `network` and
`window`, for example `permissions = ["home", "drives"]`. With no permissions an app can only read system files; with `home` it
may read and write the user's home folder, with `drives` it may also reach USB
drives and the SD card under /Volumes. An app without a permission that touches
those paths fails with "Permission denied".

`opens` is a list of the file extensions the app opens, for example
`opens = ["png", "jpg"]`; Files uses it for double-clicking files and for Open
With. `single = true` keeps one running copy of the app: files opened later are
sent to the running copy instead of starting a new one.

`icon = "icon.png"` names a square PNG, up to 64 KiB, that becomes the app's
icon in the Dock, Launchpad and on the desktop. Draw it full-bleed, edge to
edge, at 256 by 256 pixels: Bramble rounds the corners and adds the shadow, so
every icon has the same shape.

## Exact build flags

If you would rather drive the compiler yourself, these are the flags that
`bramble-app build` uses:

- Rust:
  ```
  cargo build --release --target aarch64-unknown-linux-musl
  ```
  `bramble-app build` sets `CARGO_TARGET_DIR` to the project's `target` folder
  and ignores `RUSTFLAGS`, so the flags below always apply.
  with, in `.cargo/config.toml`:
  ```
  rustflags = [
      "-C", "relocation-model=pie",
      "-C", "linker=rust-lld",
      "-C", "link-self-contained=yes",
      "-C", "link-arg=-pie",
      "-C", "link-arg=--no-dynamic-linker",
      "-C", "link-arg=-z",
      "-C", "link-arg=max-page-size=4096",
  ]
  ```
  The binary must be ET_DYN (position independent); `pack` refuses ET_EXEC.
- C:
  ```
  zig cc -target aarch64-linux-musl -fPIE -pie -O2 main.c -o myapp
  ```
- Either way, then pack:
  ```
  pack myapp myapp.app --name myapp --version 1.0.0 [--permissions home]
  ```

## Run it on Bramble

Copy `myapp.app` to the card's `bramble/home/<user>` folder (or to a USB stick)
and put the card back in the Pi. In the shell:

```
ls ~/            # your app should be listed
~/myapp.app      # run it from the home folder
```

## Where bramble-app looks

`bramble-app new` finds the templates in the `sdk` folder next to the tools; set
`BRAMBLE_SDK` if you moved them. `bramble-app build` expects the `pack` binary
next to `bramble-app`; set `BRAMBLE_PACK` if it is elsewhere.
