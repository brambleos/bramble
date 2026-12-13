#!/bin/sh
set -eu
version=1.5.5
sha256=ca96b1d0ba3f01f55de7231d775892b64994ba061aaeeaaa4f662a390b3abf9e
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../cxx.sh"
. "$dir/../hosttools/meson.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp dav1d
bramble_meson_tools
rm -rf "$work/dav1d-$version"
bramble_fetch "$work" "dav1d-$version.tar.xz" "$sha256" \
    "https://download.videolan.org/pub/videolan/dav1d/$version/dav1d-$version.tar.xz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start dav1d "$version"
cd "$work/dav1d-$version"
# The Arm assembly is built with the compiler; the x86_64 assembly is NASM source, and meson stops
# with an error when nasm is not on PATH. Asking for asm only where an assembler exists keeps the
# build working on a machine without one, at the cost of the hand-written SIMD there.
asm=true
[ "$PORT_ARCH" = aarch64 ] || [ -n "$(command -v nasm 2>/dev/null)" ] || asm=false
bramble_lib_meson -Denable_tools=false -Denable_tests=false -Denable_examples=false -Denable_docs=false -Denable_asm=$asm
bramble_lib_abi
bramble_lib_finish COPYING
