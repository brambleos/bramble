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
eval "$("$tool" env)"
bramble_lib_start dav1d "$version"
cd "$work/dav1d-$version"
bramble_lib_meson -Denable_tools=false -Denable_tests=false -Denable_examples=false -Denable_docs=false -Denable_asm=true
bramble_lib_abi
bramble_lib_finish COPYING
