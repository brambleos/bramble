#!/bin/sh
set -eu
version=1.4.7
sha256=5b08214f929ee54c6187c370f84235fc9d0f2a2258c4d320d68eae6e2bdfd3f7
# libebml links utf8-cpp for its string helpers. Its own CMake fetches it with `git clone` when no
# utf8cpp package is installed, and a port build has no git, so the release archive comes through
# bramble_fetch and CMake is told where it sits.
utf8cpp_version=3.2.5
utf8cpp_sha256=14fd1b3c466814cb4c40771b7f207b61d2c7a0aa6a5e620ca05c00df27f25afd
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
bramble_fetch "$work" "utfcpp-$utf8cpp_version.tar.gz" "$utf8cpp_sha256" \
    "https://github.com/nemtrif/utfcpp/archive/refs/tags/v$utf8cpp_version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start libebml "$version"
cd "$work/libebml-$version"
bramble_lib_cxx
bramble_lib_cmake -DFETCHCONTENT_SOURCE_DIR_UTF8CPP="$work/utfcpp-$utf8cpp_version"
bramble_lib_abi
bramble_lib_finish LICENSE.LGPL
