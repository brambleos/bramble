#!/bin/sh
set -eu
version=1.3.6
sha256=5c8253428e181840cd20d41f3ca16557a9cc04bad4a3d04cce84808677fa1061
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../cxx.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp libogg
rm -rf "$work/libogg-$version"
bramble_fetch "$work" "libogg-$version.tar.xz" "$sha256" \
    "https://downloads.xiph.org/releases/ogg/libogg-$version.tar.xz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start libogg "$version"
cd "$work/libogg-$version"
bramble_lib_configure --with-pic
bramble_lib_abi
bramble_lib_finish COPYING
