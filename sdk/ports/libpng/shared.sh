#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_pin
bramble_browser_stamp libpng "$dir/build.sh"
bramble_browser_get "libpng-$version.tar.xz" "$sha256" "https://download.sourceforge.net/libpng/libpng-$version.tar.xz"
bramble_browser_run <<'IN'
bi_apk
bi_unpack "libpng-$V.tar.xz" "libpng-$V"
bi_configure "$SRC/libpng-$V" --disable-tools --enable-hardware-optimizations
rm -rf "$ST/usr/bin"
bi_done "$SRC/libpng-$V/LICENSE"
IN
