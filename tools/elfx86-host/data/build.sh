#!/bin/sh
# Rebuild the programs in this folder. All three are static-pie musl ELFs, the
# shape Bramble loads itself (the glibc Debian programs are docs/glibc.md); the
# stripped ones are what the test embeds.
#
# zig cc needs -fPIE next to -static-pie: with -static-pie alone zig 0.17 links
# an ET_EXEC, which Bramble refuses. llvm-strip takes the symbol and debug
# sections away and leaves .rela.dyn, which is what is being checked.
set -e
cd "$(dirname "$0")"
STRIP=$(command -v llvm-strip || echo /opt/homebrew/opt/llvm/bin/llvm-strip)

zig cc -target x86_64-linux-musl -O2 -fPIE -static-pie -o /tmp/elf-hello-x86 hello.c
zig cc -target x86_64-linux-musl -O2 -fPIE -static-pie -o /tmp/elf-table-x86 table.c tally.c
zig cc -target aarch64-linux-musl -O2 -fPIE -static-pie -o /tmp/elf-hello-arm64 hello.c

$STRIP --strip-all /tmp/elf-hello-x86 -o hello-x86.bin
$STRIP --strip-all /tmp/elf-table-x86 -o table-x86.bin
$STRIP --strip-all /tmp/elf-hello-arm64 -o hello-arm64.bin
ls -l hello-x86.bin table-x86.bin hello-arm64.bin
