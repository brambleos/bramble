#!/bin/sh
set -eu
version=1.16.3
sha256=c880fa8d607b2aa6eadde7d6d6302b1396ebc38368fe2332fa20e193c7ee1420
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_stamp libwpe
bramble_browser_get "libwpe-$version.tar.xz" "$sha256" "https://wpewebkit.org/releases/libwpe-$version.tar.xz"
bramble_browser_run <<'IN'
bi_apk meson
bi_unpack "libwpe-$V.tar.xz" "libwpe-$V"
bi_meson "$SRC/libwpe-$V" -Denable-xkb=true -Dbuild-docs=false
bi_done "$SRC/libwpe-$V/COPYING"
IN
