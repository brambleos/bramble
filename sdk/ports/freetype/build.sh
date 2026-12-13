#!/bin/sh
set -eu
version=2.15.0
sha256=93cd47eb719c325107f2d3cf087d06299e944c3b48a40b55537302304dea1dd5
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp freetype
rm -rf "$work/freetype-$version"
bramble_fetch "$work" "freetype-$version.tar.xz" "$sha256" \
    "https://download.savannah.gnu.org/releases/freetype/freetype-$version.tar.xz" \
    "https://downloads.sourceforge.net/project/freetype/freetype2/$version/freetype-$version.tar.xz"
hostcc=$(command -v cc)
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start freetype "$version" "zlib,libpng"
cd "$work/freetype-$version"
CC_BUILD=$hostcc bramble_lib_configure --build="$(sh builds/unix/config.guess)" --with-pic --with-zlib=yes --with-png=yes \
    --with-harfbuzz=no --with-bzip2=no --with-brotli=no --with-librsvg=no
grep -q '^Requires.*libpng' "$stage/usr/lib/pkgconfig/freetype2.pc" || { echo "!! freetype was built without PNG" >&2; exit 1; }
bramble_lib_finish LICENSE.TXT docs/FTL.TXT
