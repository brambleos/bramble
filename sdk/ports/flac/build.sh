#!/bin/sh
set -eu
version=1.5.0
sha256=f2c1c76592a82ffff8413ba3c4a1299b6c7ab06c734dee03fd88630485c2b920
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../cxx.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp flac
rm -rf "$work/flac-$version"
bramble_fetch "$work" "flac-$version.tar.xz" "$sha256" \
    "https://downloads.xiph.org/releases/flac/flac-$version.tar.xz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start flac "$version" libogg
cd "$work/flac-$version"
bramble_lib_configure --with-pic --disable-cpplibs --disable-programs --disable-examples --disable-doxygen-docs \
    --disable-oggtest --disable-version-from-git --disable-stack-smash-protection
bramble_lib_abi
bramble_lib_finish COPYING.Xiph
