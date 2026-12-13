#!/bin/sh
set -eu
version=1.4
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp zlib
sh "$dir/build.sh" "$work" "$tool" "$pack" "$out"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start zlib "$version"
mkdir -p "$stage/usr/include" "$stage/usr/lib/pkgconfig"
cp "$work/libz-$version/include/zlib.h" "$work/libz-$version/include/zconf.h" "$stage/usr/include/"
cp "$work/libz-$version/lib/libz.a" "$stage/usr/lib/"
cat > "$stage/usr/lib/pkgconfig/zlib.pc" <<PC
prefix=/usr
exec_prefix=\${prefix}
libdir=\${exec_prefix}/lib
includedir=\${prefix}/include

Name: zlib
Description: zlib compression library
Version: $version

Requires:
Libs: -L\${libdir} -lz
Cflags: -I\${includedir}
PC
bramble_lib_finish "$dir/LICENSE"
