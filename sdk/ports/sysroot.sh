#!/bin/sh
set -eu
musl=$1
libs=$2
out=$3
[ -f "$musl/lib/libc.a" ] || { echo "!! no musl in $musl; run make devtools first" >&2; exit 1; }
[ -f "$musl/lib/libc.so" ] || { echo "!! no shared musl in $musl; run make devtools again" >&2; exit 1; }
[ -d "$libs/usr/include" ] || { echo "!! no libraries in $libs; run make libs first" >&2; exit 1; }
rm -rf "$out"
mkdir -p "$out/usr/include" "$out/usr/lib"
for entry in "$musl"/include/*; do
    [ "$(basename "$entry")" = c++ ] || cp -R "$entry" "$out/usr/include/"
done
cp "$musl"/lib/*.a "$musl"/lib/*.o "$musl"/lib/libc.so "$out/usr/lib/"
cp -R "$libs/usr/." "$out/usr/"
echo "sysroot: $out ($(find "$out/usr/lib" -name '*.a' | wc -l | tr -d ' ') archives, $(du -sh "$out" | cut -f1))"
