#!/bin/sh
set -eu
version=2.3.2
sha256=3ca2d8afaa7f1cf7f6ed10e511ebc368bfacd6dcaa3dbfa690b89e502e8963dc
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../cxx.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp taglib
rm -rf "$work/taglib-$version"
bramble_fetch "$work" "taglib-$version.tar.gz" "$sha256" \
    "https://github.com/taglib/taglib/releases/download/v$version/taglib-$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start taglib "$version" zlib
[ -f "$root/usr/include/zlib.h" ] || { echo "!! taglib links zlib; build the zlib package first" >&2; exit 1; }
cd "$work/taglib-$version"
bramble_lib_cxx
bramble_lib_cmake -DWITH_ZLIB=ON -DBUILD_TESTING=OFF -DBUILD_EXAMPLES=OFF -DBUILD_BINDINGS=ON \
    -DZLIB_INCLUDE_DIR="$root/usr/include" -DZLIB_LIBRARY="$root/usr/lib/libz.a"
rm -rf "$stage/usr/include/utf8cpp" "$stage/usr/share/utf8cpp"
grep -q '^Libs.private' "$stage/usr/lib/pkgconfig/taglib_c.pc" || echo 'Libs.private: -lstdc++ -lm' >> "$stage/usr/lib/pkgconfig/taglib_c.pc"
cp 3rdparty/utfcpp/LICENSE LICENSE.utfcpp
bramble_lib_abi
bramble_lib_finish COPYING.LGPL COPYING.MPL LICENSE.utfcpp
