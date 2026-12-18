#!/bin/sh
set -eu

# libbz2 from the same tarball the bzip2 program is built from. Upstream has no pkg-config file, so
# this writes one; Python's _bz2 and anything else that asks for `bzip2` reads it.
version=1.0.8
sha256=ab5a03176ee106d3f0fa90e381da478ddae405918153cca248e682cd0c4a2269

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
src=$work/bzip2-$version

bramble_lib_stamp bzip2
rm -rf "$src"
bramble_fetch "$work" "bzip2-$version.tar.gz" "$sha256" \
    "https://sourceware.org/pub/bzip2/bzip2-$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start bzip2 "$version"
cd "$src"
make -j4 CC="$CC" AR="$AR" RANLIB="$RANLIB" \
    CFLAGS="${PORT_TUNE:+$PORT_TUNE }-O2 -g0 -fPIC -D_FILE_OFFSET_BITS=64" \
    libbz2.a >make.log 2>&1 || { tail -30 make.log; exit 1; }
mkdir -p "$stage/usr/lib" "$stage/usr/include" "$stage/usr/lib/pkgconfig"
cp libbz2.a "$stage/usr/lib/"
cp bzlib.h "$stage/usr/include/"
cat > "$stage/usr/lib/pkgconfig/bzip2.pc" <<PC
prefix=/usr
exec_prefix=\${prefix}
libdir=\${exec_prefix}/lib
includedir=\${prefix}/include

Name: bzip2
Description: A high-quality data compressor, as a library
Version: $version
Libs: -L\${libdir} -lbz2
Cflags: -I\${includedir}
PC
bramble_lib_finish "$dir/LICENSE"
