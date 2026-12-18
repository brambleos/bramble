#!/bin/sh
set -eu

# libzstd on its own: the static library and the three stable headers (zdict.h is the dictionary
# builder, and Python's _zstd includes it). Upstream builds the command
# line tool from the same tree; Bramble has no use for it here, and the library target needs no
# configure script. Python's compression.zstd and _zstd ask pkg-config for `libzstd`.
version=1.5.7
sha256=eb33e51f49a15e023950cd7825ca74a4a2b43db8354825ac24fc1b7ee09e6fa3

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
src=$work/zstd-$version

bramble_lib_stamp zstd
rm -rf "$src"
bramble_fetch "$work" "zstd-$version.tar.gz" "$sha256" \
    "https://github.com/facebook/zstd/releases/download/v$version/zstd-$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start zstd "$version"
cd "$src"
make -j4 -C lib libzstd.a AR="$AR" RANLIB="$RANLIB" \
    CFLAGS="${PORT_TUNE:+$PORT_TUNE }-O2 -g0 -fPIC" >make.log 2>&1 \
    || { tail -30 make.log; exit 1; }
mkdir -p "$stage/usr/lib" "$stage/usr/include" "$stage/usr/lib/pkgconfig"
cp lib/libzstd.a "$stage/usr/lib/"
cp lib/zstd.h lib/zstd_errors.h lib/zdict.h "$stage/usr/include/"
cat > "$stage/usr/lib/pkgconfig/libzstd.pc" <<PC
prefix=/usr
exec_prefix=\${prefix}
libdir=\${exec_prefix}/lib
includedir=\${prefix}/include

Name: zstd
Description: Zstandard library
URL: https://facebook.github.io/zstd/
Version: $version
Libs: -L\${libdir} -lzstd
Cflags: -I\${includedir}
PC
bramble_lib_finish "$dir/LICENSE"
