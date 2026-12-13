#!/bin/sh
set -eu
version=3.8.1
sha256=5013dcef9136f6f861e6529fca578af50c1f52a39219027fb5aff652d1371a04
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_stamp libsoup
bramble_browser_get "libsoup-$version.tar.xz" "$sha256" "https://download.gnome.org/sources/libsoup/${version%.*}/libsoup-$version.tar.xz"
bramble_browser_run <<'IN'
bi_apk meson
bi_unpack "libsoup-$V.tar.xz" "libsoup-$V"
bi_meson "$SRC/libsoup-$V" -Dgssapi=disabled -Dntlm=disabled -Dbrotli=enabled -Dzstd=disabled -Dtls_check=false \
    -Dintrospection=disabled -Dvapi=disabled -Ddocs=disabled -Dtests=false -Dautobahn=disabled -Dsysprof=disabled \
    -Dpkcs11_tests=disabled
bi_done "$SRC/libsoup-$V/COPYING"
IN
