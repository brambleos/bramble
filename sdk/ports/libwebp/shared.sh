#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_pin
bramble_browser_stamp libwebp "$dir/build.sh"
bramble_browser_get "libwebp-$version.tar.gz" "$sha256" "https://storage.googleapis.com/downloads.webmproject.org/releases/webp/libwebp-$version.tar.gz"
bramble_browser_run <<'IN'
bi_apk
bi_unpack "libwebp-$V.tar.gz" "libwebp-$V"
bi_configure "$SRC/libwebp-$V" --enable-libwebpmux --enable-libwebpdemux --disable-libwebpdecoder --disable-gl --disable-sdl \
    --disable-png --disable-jpeg --disable-tiff --disable-gif --disable-wic
rm -rf "$ST/usr/bin"
bi_done "$SRC/libwebp-$V/COPYING" "$SRC/libwebp-$V/PATENTS"
IN
