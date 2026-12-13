#!/bin/sh
set -eu
version=1.6.0
sha256=e4ab7009bf0629fd11982d4c2aa83964cf244cffba7347ecd39019a9e38c4564
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp libwebp
rm -rf "$work/libwebp-$version"
bramble_fetch "$work" "libwebp-$version.tar.gz" "$sha256" \
    "https://storage.googleapis.com/downloads.webmproject.org/releases/webp/libwebp-$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start libwebp "$version"
cd "$work/libwebp-$version"
bramble_lib_configure --with-pic --enable-libwebpmux --enable-libwebpdemux --disable-libwebpdecoder \
    --disable-gl --disable-sdl --disable-png --disable-jpeg --disable-tiff --disable-gif --disable-wic
bramble_lib_finish COPYING PATENTS
