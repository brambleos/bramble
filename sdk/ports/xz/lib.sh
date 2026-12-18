#!/bin/sh
set -eu

# liblzma from the xz tarball the `xz` program is built from. The programs are switched off here;
# what is left is the library and its headers, which is what Python's _lzma asks pkg-config for.
version=5.8.5
sha256=7393bd41ebac79c9817547f27b599a55db5574978f5902453f5a9e6665fec789

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
src=$work/xz-$version

bramble_lib_stamp xz
rm -rf "$src"
bramble_fetch "$work" "xz-$version.tar.gz" "$sha256" \
    "https://github.com/tukaani-project/xz/releases/download/v$version/xz-$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start xz "$version"
cd "$src"
bramble_lib_configure --disable-nls --disable-threads --disable-doc \
    --disable-xz --disable-xzdec --disable-lzmadec --disable-lzmainfo --disable-xzless \
    --disable-xzmore --disable-scripts --disable-public-api-tests
[ -f "$stage/usr/lib/liblzma.a" ] || { echo "!! liblzma was not installed" >&2; exit 1; }
find "$stage/usr/lib" -name '*.a' ! -name 'liblzma*.a' -exec rm -f {} +
bramble_lib_finish "$dir/COPYING" "$dir/COPYING.0BSD"
