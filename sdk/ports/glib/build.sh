#!/bin/sh
set -eu
version=2.90.2
sha256=edf473b4f5ee70a31d2410622ee605dc4a2c8c46dbc0ec53c9abbaf3960232fd
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_stamp glib
bramble_browser_get "glib-$version.tar.xz" "$sha256" "https://download.gnome.org/sources/glib/${version%.*}/glib-$version.tar.xz"
bramble_browser_run <<'IN'
bi_apk meson py3-packaging
bi_unpack "glib-$V.tar.xz" "glib-$V"
bi_meson "$SRC/glib-$V" -Dtests=false -Dintrospection=disabled -Ddocumentation=false -Dman-pages=disabled -Dnls=disabled \
    -Dselinux=disabled -Dxattr=false -Dlibmount=disabled -Dsysprof=disabled -Dglib_debug=disabled -Dlibelf=disabled \
    -Dinstalled_tests=false -Dbsymbolic_functions=true -Dglib_assert=false -Dglib_checks=true
bi_done "$SRC/glib-$V/COPYING"
IN
