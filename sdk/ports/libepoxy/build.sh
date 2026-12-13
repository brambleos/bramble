#!/bin/sh
set -eu
version=1.5.10
sha256=072cda4b59dd098bba8c2363a6247299db1fa89411dc221c8b81b8ee8192e623
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_stamp libepoxy
bramble_browser_get "libepoxy-$version.tar.xz" "$sha256" "https://download.gnome.org/sources/libepoxy/${version%.*}/libepoxy-$version.tar.xz"
bramble_browser_run <<'IN'
bi_apk meson
bi_unpack "libepoxy-$V.tar.xz" "libepoxy-$V"
bi_meson "$SRC/libepoxy-$V" -Degl=yes -Dglx=no -Dx11=false -Dtests=false -Ddocs=false
bi_done "$SRC/libepoxy-$V/COPYING"
IN
