#!/bin/sh
set -eu
version=1.3.3
sha256=02b5998bcf289cdfbd8757bedd5987e681309b0a25b3ffe6cebae599f7a00112
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../cxx.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp libdvbpsi
rm -rf "$work/libdvbpsi-$version"
bramble_fetch "$work" "libdvbpsi-$version.tar.bz2" "$sha256" \
    "https://download.videolan.org/pub/libdvbpsi/$version/libdvbpsi-$version.tar.bz2"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start libdvbpsi "$version"
cd "$work/libdvbpsi-$version"
bramble_lib_configure --with-pic --disable-debug --disable-release
bramble_lib_abi
bramble_lib_finish COPYING
