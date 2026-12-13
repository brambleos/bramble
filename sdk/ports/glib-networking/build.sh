#!/bin/sh
set -eu
version=2.90.1
sha256=ea95636590098355a05e3027579dba1a9a950b05e456b2488ea03d82e4b6c18a
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_stamp glib-networking
bramble_browser_get "glib-networking-$version.tar.xz" "$sha256" "https://download.gnome.org/sources/glib-networking/${version%.*}/glib-networking-$version.tar.xz"
bramble_browser_run <<'IN'
bi_apk meson
bi_unpack "glib-networking-$V.tar.xz" "glib-networking-$V"
bi_meson "$SRC/glib-networking-$V" -Dgnutls=disabled -Dopenssl=enabled -Denvironment_proxy=enabled -Dlibproxy=disabled \
    -Dgnome_proxy=disabled -Dtests=false -Dinstalled_tests=false
rm -rf "$ST/usr/lib/systemd"
bi_done "$SRC/glib-networking-$V/COPYING" "$SRC/glib-networking-$V/LICENSE_EXCEPTION"
IN
