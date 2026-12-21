# muslx86: the Wyse's dynamic linker

musl 1.2.5 for x86_64, built as the shared `libc.so` and the dynamic linker
`ld-musl-x86_64.so.1` (one file: musl's loader is its own libc, as on the Pi's
card). This is the file the Wyse stick's `bramble-firmware.cpio` carries as
`/lib/ld-musl-x86_64.so.1`, and it is what the kernel's ELF loader opens for
every dynamically linked program on that machine.

The version is the one zig 0.17 links its `x86_64-linux-musl` programs against
(the musl that ships in its tree), so a program zig links dynamically and the
loader that runs it speak the same libc. The source is the official 1.2.5
release - the same source the Pi's aarch64 loader is built from (the gcc port
does 1.2.6 the same way), and zig cc the compiler, assembler, linker and
runtime, as for the rest of the x86_64 userland. zig's own bundled copy of the
tree is a stripped derivative (its build system, its malloc and several
architectures are removed for zig's own pipeline), so the official release is
the buildable form of the same source.

`cmul.c` is the port's one own source: the three complex-multiply helpers the
compiler references from `cpow` and friends, which a plain build takes from
`-lgcc`. zig cc answers that name with its own runtime, whose hidden copies of
`strlen`, `memcpy` and 66 more would otherwise drop those names out of the
loader's dynamic symbol table; the file is checked against the compiler's own
on 10,000 products, and the build fails if a name it used to hide is not
exported again.

`COPYRIGHT` is musl's MIT licence; the port installs it to
`usr/share/licenses/musl/COPYRIGHT` so the usbstick rule lands it on the stick
along with the library.
