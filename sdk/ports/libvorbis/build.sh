#!/bin/sh
set -eu
version=1.3.7
sha256=b33cc4934322bcbf6efcbacf49e3ca01aadbea4114ec9589d1b1e9d20f72954b
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../cxx.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp libvorbis
rm -rf "$work/libvorbis-$version"
bramble_fetch "$work" "libvorbis-$version.tar.xz" "$sha256" \
    "https://downloads.xiph.org/releases/vorbis/libvorbis-$version.tar.xz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start libvorbis "$version" libogg
cd "$work/libvorbis-$version"
bramble_lib_configure --with-pic --disable-docs --disable-examples --disable-oggtest
bramble_lib_abi
bramble_lib_finish COPYING
