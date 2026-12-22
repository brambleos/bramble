#!/bin/sh
# start.sh LIBRARY CRT_DIR LIBC_DIR OUT: the program that starts LIBRARY's main. RUST_LLD as above.
# The libraries go in as -l: musl's libc.so has no soname, and a path would be recorded as one.
set -e
"$RUST_LLD" -flavor gnu -pie --dynamic-linker "/lib/ld-musl-${ARCH:-x86_64}.so.1" -rpath /usr/lib/artcraft -z now \
    -z max-page-size=4096 --hash-style=gnu "$2/Scrt1.o" "$2/crti.o" -L "$(dirname "$1")" "-l:$(basename "$1")" \
    -L "$3" -l:libc.so "$2/crtn.o" -o "$4"
