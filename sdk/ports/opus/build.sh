#!/bin/sh
set -eu
version=1.6.1
sha256=6ffcb593207be92584df15b32466ed64bbec99109f007c82205f0194572411a1
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../cxx.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp opus
rm -rf "$work/opus-$version"
bramble_fetch "$work" "opus-$version.tar.gz" "$sha256" \
    "https://downloads.xiph.org/releases/opus/opus-$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start opus "$version"
cd "$work/opus-$version"
bramble_lib_configure --with-pic --disable-doc --disable-extra-programs
bramble_lib_abi
bramble_lib_finish COPYING
