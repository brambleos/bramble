# x86_64 Linux ABI generator scripts

These scripts regenerate the translation module and its documentation.
Everything here is Python 3, no third-party packages.

## Regenerating `src/arch/x86_64/linux_abi.rs`

```sh
python3 tools/x86abi-host/scripts/wyse_gen.py
```

`wyse_gen.py` assembles the module from three static pieces in this
directory — `wyse_head.rs` (the `Call`/`Special` enums and constants),
`wyse_body.rs` (the `translate()` match, the reviewed part) and
`wyse_helpers.rs` (the const-fn payload converters) — plus generated
parts: the `A_*` arm64 number constants, the `direct()` number table and
the `CLASSIFY` const, all derived from the musl `bits/syscall.h` headers
and from `wyse_body.rs` itself. Edit the static pieces, then rerun;
never edit the generated module by hand.

## Regenerating the documentation table

```sh
python3 tools/x86abi-host/scripts/gen_table.py
```

Replaces the 363-row table between the `<!-- gen_table:begin/end -->`
markers in `docs/x86_64-linux-abi.md`. The same run then passes the
host tests, which re-check every row against `translate()`:

```sh
cd tools/x86abi-host && cargo test
```

## The one machine-specific constant

`abi_data.py` holds `ZIG_INCLUDE`, the zig installation whose bundled
musl headers define the ABI (currently zig 0.17.1). The scripts read
`{ZIG_INCLUDE}/{x86_64,aarch64}-linux-musl/bits/syscall.h`; if zig is
relocated, change that constant and nothing else.

## Diagnostics (not part of the build)

- `wyse_syscall.py` — dump both syscall tables, side by side.
- `wyse_layout.py` — dump the musl struct definitions for the
  translated payloads (dirent, stat, statfs, sigset, ...).
- `wyse_structs.py` — compute struct sizes/offsets from the headers.
