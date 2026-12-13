#!/bin/sh
set -eu
version=1.4.7
sha256=5b08214f929ee54c6187c370f84235fc9d0f2a2258c4d320d68eae6e2bdfd3f7
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../cxx.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp libebml
rm -rf "$work/libebml-$version"
bramble_fetch "$work" "libebml-$version.tar.xz" "$sha256" \
    "https://dl.matroska.org/downloads/libebml/libebml-$version.tar.xz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start libebml "$version"
cd "$work/libebml-$version"
bramble_lib_cxx
bramble_lib_cmake
bramble_lib_abi
bramble_lib_finish LICENSE.LGPL
