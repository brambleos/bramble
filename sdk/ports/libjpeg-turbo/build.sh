#!/bin/sh
set -eu
version=3.2.1
sha256=c27ad72a68da151177929aa969ae773a2da5ac2af9ce946079314fdac8cece7f
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp libjpeg-turbo
rm -rf "$work/libjpeg-turbo-$version"
bramble_fetch "$work" "libjpeg-turbo-$version.tar.gz" "$sha256" \
    "https://github.com/libjpeg-turbo/libjpeg-turbo/releases/download/$version/libjpeg-turbo-$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start libjpeg-turbo "$version"
cd "$work/libjpeg-turbo-$version"
# The Arm NEON routines are C intrinsics and need no assembler, so aarch64 always gets SIMD. The
# x86_64 ones are NASM sources: SIMD is asked for, but not required, because a missing NASM must not
# stop the build, and the library is correct without it.
require=OFF
[ "$PORT_ARCH" = aarch64 ] && require=ON
bramble_lib_cmake -DENABLE_SHARED=OFF -DENABLE_STATIC=ON -DWITH_TURBOJPEG=OFF -DWITH_TOOLS=OFF -DWITH_TESTS=OFF -DWITH_SIMD=ON -DREQUIRE_SIMD=$require
bramble_lib_finish LICENSE.md README.ijg
