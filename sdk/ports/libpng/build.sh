#!/bin/sh
set -eu
version=1.6.59
sha256=d80dd2a38a37f803cb9b6ac7b14bd6e74ddc3b654780a8380bdf93523fdb4389
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp libpng
rm -rf "$work/libpng-$version"
bramble_fetch "$work" "libpng-$version.tar.xz" "$sha256" \
    "https://download.sourceforge.net/libpng/libpng-$version.tar.xz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start libpng "$version" zlib
cd "$work/libpng-$version"
bramble_lib_configure --with-pic --disable-tools --enable-hardware-optimizations
bramble_lib_finish LICENSE
