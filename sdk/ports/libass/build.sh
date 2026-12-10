#!/bin/sh
set -eu
version=0.17.5
sha256=2dca25c0e0c837ddf00b52011b3f82cac1e4ddd3ad018227806b0c2288864acc
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../cxx.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp libass
rm -rf "$work/libass-$version"
bramble_fetch "$work" "libass-$version.tar.xz" "$sha256" \
    "https://github.com/libass/libass/releases/download/$version/libass-$version.tar.xz"
cd "$work"
eval "$("$tool" env)"
bramble_lib_start libass "$version" "freetype,fribidi,harfbuzz,fontconfig"
for pc in freetype2 fribidi harfbuzz fontconfig; do
    pkg-config --exists "$pc" || { echo "!! libass needs $pc in $root; build it first" >&2; exit 1; }
done
cd "$work/libass-$version"
bramble_lib_configure --with-pic --enable-fontconfig --disable-libunibreak --enable-asm
grep -q '^#define CONFIG_ASM 1' config.h || { echo "!! libass was built without its aarch64 assembly" >&2; exit 1; }
bramble_lib_abi
bramble_lib_finish COPYING
