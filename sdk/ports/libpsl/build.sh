#!/bin/sh
set -eu
version=0.23.3
sha256=93941f85a1e7bd593fa94f299233cb5dfc91cd144fd9a78a6ceb75001c5b03be
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_stamp libpsl
bramble_browser_get "libpsl-$version.tar.gz" "$sha256" "https://github.com/rockdaboot/libpsl/releases/download/$version/libpsl-$version.tar.gz"
bramble_browser_run <<'IN'
bi_apk meson
bi_unpack "libpsl-$V.tar.gz" "libpsl-$V"
bi_meson "$SRC/libpsl-$V" -Druntime=no -Dbuiltin=true -Ddocs=false -Dtests=false
rm -rf "$ST/usr/bin"
bi_done "$SRC/libpsl-$V/COPYING"
IN
