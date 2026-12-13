#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_pin
bramble_browser_stamp harfbuzz "$dir/build.sh"
bramble_browser_get "harfbuzz-$version.tar.xz" "$sha256" "https://github.com/harfbuzz/harfbuzz/releases/download/$version/harfbuzz-$version.tar.xz"
bramble_browser_run <<'IN'
bi_apk meson
bi_unpack "harfbuzz-$V.tar.xz" "harfbuzz-$V"
bi_meson "$SRC/harfbuzz-$V" -Dfreetype=enabled -Dicu=enabled -Dglib=disabled -Dgobject=disabled -Dcairo=disabled \
    -Dchafa=disabled -Dgraphite2=disabled -Dintrospection=disabled -Dtests=disabled -Ddocs=disabled -Dbenchmark=disabled \
    -Dutilities=disabled -Dsubset=disabled -Draster=disabled -Dvector=disabled -Dgpu=disabled
bi_done "$SRC/harfbuzz-$V/COPYING"
IN
