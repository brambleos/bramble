#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_pin
bramble_browser_stamp freetype "$dir/build.sh"
bramble_browser_get "freetype-$version.tar.xz" "$sha256" "https://download.savannah.gnu.org/releases/freetype/freetype-$version.tar.xz" \
    "https://downloads.sourceforge.net/project/freetype/freetype2/$version/freetype-$version.tar.xz"
bramble_browser_run <<'IN'
bi_apk meson
bi_unpack "freetype-$V.tar.xz" "freetype-$V"
bi_meson "$SRC/freetype-$V" -Dzlib=enabled -Dpng=enabled -Dharfbuzz=disabled -Dbzip2=disabled -Dbrotli=enabled -Dtests=disabled
bi_done "$SRC/freetype-$V/LICENSE.TXT" "$SRC/freetype-$V/docs/FTL.TXT"
IN
