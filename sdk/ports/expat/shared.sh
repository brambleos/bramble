#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_pin
bramble_browser_stamp expat "$dir/build.sh"
bramble_browser_get "expat-$version.tar.xz" "$sha256" "https://github.com/libexpat/libexpat/releases/download/R_$(echo "$version" | tr . _)/expat-$version.tar.xz"
bramble_browser_run <<'IN'
bi_apk
bi_unpack "expat-$V.tar.xz" "expat-$V"
bi_configure "$SRC/expat-$V" --without-docbook --without-examples --without-tests --without-xmlwf
bi_done "$SRC/expat-$V/COPYING"
IN
