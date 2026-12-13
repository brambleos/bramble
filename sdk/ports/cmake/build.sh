#!/bin/sh
set -eu
version=4.5.1
sha256=a79bf33cbe05686fdf79c2bbbcfe5e8e62ad16d3d540fa737cbedfeed41fb69e
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp cmake
rm -rf "$work/cmake-$version"
bramble_fetch "$work" "cmake-$version.tar.gz" "$sha256" \
    "https://cmake.org/files/v4.5/cmake-$version.tar.gz" \
    "https://github.com/Kitware/CMake/releases/download/v$version/cmake-$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start cmake "$version"
cd "$work/cmake-$version"
bramble_lib_cmake -DBUILD_TESTING=OFF -DBUILD_CursesDialog=OFF -DBUILD_QtDialog=OFF -DCMAKE_USE_OPENSSL=OFF \
    -DCMake_ENABLE_DEBUGGER=0 -DCMake_RUN_CXX_filesystem=0 -DCMake_RUN_CXX_filesystem__TRYRUN_OUTPUT= \
    -DCMAKE_DOC_DIR=share/licenses/cmake -DCMAKE_MAN_DIR=share/man -DCMAKE_XDGDATA_DIR=share/xdg \
    -DCMAKE_EXE_LINKER_FLAGS=-static -DICONV_INCLUDE_DIR="$root/usr/include"
rm -rf "$stage/usr/share/xdg" "$stage/usr/bin/cmake-gui" "$stage/usr/bin/ccmake" "$stage/usr/bin/cpack" "$stage/usr/bin/ctest" \
    "$stage/usr/share/cmake-4.5/Help"
find "$stage/usr/share/licenses/cmake" -type f ! -name 'Copyright.txt' ! -name 'COPYING*' ! -name 'LICENSE*' ! -name '*.txt' -exec rm -f {} +
bramble_tool_finish LICENSE.rst
