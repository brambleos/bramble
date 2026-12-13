#!/bin/sh
set -eu
version=1.13.2
sha256=974d6b2f4eeefa25625d34da3cb36bdcebe7fbce40f4c16ac0835fd1c0cbae17
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp ninja
rm -rf "$work/ninja-$version"
bramble_fetch "$work" "ninja-$version.tar.gz" "$sha256" \
    "https://github.com/ninja-build/ninja/archive/refs/tags/v$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start ninja "$version"
cd "$work/ninja-$version"
bramble_lib_cmake -DBUILD_TESTING=OFF -DNINJA_BUILD_BINARY=ON -DCMAKE_EXE_LINKER_FLAGS=-static
bramble_tool_finish COPYING
