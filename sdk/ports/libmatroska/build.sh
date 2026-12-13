#!/bin/sh
set -eu
version=1.7.2
sha256=f3e4d406daf7f1399962c43940e4a87de089474d5bcfbf2e6ca516e98bb87cfc
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../cxx.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp libmatroska
rm -rf "$work/libmatroska-$version"
bramble_fetch "$work" "libmatroska-$version.tar.xz" "$sha256" \
    "https://dl.matroska.org/downloads/libmatroska/libmatroska-$version.tar.xz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start libmatroska "$version" libebml
cd "$work/libmatroska-$version"
bramble_lib_cxx
ebml=$(sed -n 's/^Version: *//p' "$root/usr/lib/pkgconfig/libebml.pc")
[ -n "$ebml" ] && [ -f "$root/usr/lib/libebml.a" ] || { echo "!! build libebml first" >&2; exit 1; }
mkdir -p ebml-cmake
printf 'add_library(EBML::ebml STATIC IMPORTED)\nset_target_properties(EBML::ebml PROPERTIES IMPORTED_LOCATION "%s" INTERFACE_INCLUDE_DIRECTORIES "%s")\n' \
    "$root/usr/lib/libebml.a" "$root/usr/include" > ebml-cmake/EBMLConfig.cmake
printf 'set(PACKAGE_VERSION "%s")\nset(PACKAGE_VERSION_COMPATIBLE TRUE)\n' "$ebml" > ebml-cmake/EBMLConfigVersion.cmake
bramble_lib_cmake -DEBML_DIR="$PWD/ebml-cmake"
bramble_lib_abi
bramble_lib_finish LICENSE.LGPL
