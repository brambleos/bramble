#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_pin
bramble_browser_stamp zlib "$dir/build.sh"
bramble_browser_get "zlib-$version.tar.gz" "$sha256" "https://github.com/madler/zlib/releases/download/v$version/zlib-$version.tar.gz"
bramble_browser_run <<'IN'
bi_apk
bi_unpack "zlib-$V.tar.gz" "zlib-$V"
rm -rf "$ST"
log ./configure --prefix=/usr --libdir=/usr/lib --shared
log make -j"$J" shared
log make install DESTDIR="$ST"
rm -f "$ST/usr/lib/libz.a"
bi_done "/ports/zlib/LICENSE"
IN
