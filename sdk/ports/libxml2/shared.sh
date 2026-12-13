#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_pin
bramble_browser_stamp libxml2 "$dir/build.sh"
bramble_browser_get "libxml2-$version.tar.xz" "$sha256" "https://download.gnome.org/sources/libxml2/${version%.*}/libxml2-$version.tar.xz"
bramble_browser_run <<'IN'
bi_apk
bi_unpack "libxml2-$V.tar.xz" "libxml2-$V"
bi_configure "$SRC/libxml2-$V" --without-python --without-modules --with-zlib --without-icu --without-readline --without-history \
    --without-docs
rm -rf "$ST/usr/bin"
bi_done "$SRC/libxml2-$V/Copyright"
IN
