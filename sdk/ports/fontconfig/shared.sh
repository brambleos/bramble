#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_pin
bramble_browser_stamp fontconfig "$dir/build.sh"
bramble_browser_get "fontconfig-$version.tar.xz" "$sha256" \
    "https://gitlab.freedesktop.org/api/v4/projects/890/packages/generic/fontconfig/$version/fontconfig-$version.tar.xz" \
    "https://www.freedesktop.org/software/fontconfig/release/fontconfig-$version.tar.xz"
bramble_browser_run <<'IN'
bi_apk gperf
bi_unpack "fontconfig-$V.tar.xz" "fontconfig-$V"
bi_configure "$SRC/fontconfig-$V" --disable-docs --disable-cache-build --disable-nls \
    --with-default-fonts=/System/Library/Fonts --with-add-fonts=/usr/share/fonts --with-baseconfigdir=/usr/share/webkit-libs/fontconfig \
    --with-configdir=/usr/share/webkit-libs/fontconfig/conf.d --with-templatedir=/usr/share/webkit-libs/fontconfig/conf.avail \
    --with-cache-dir=/var/cache/fontconfig
rm -rf "$ST/usr/bin" "$ST/var" "$ST/etc"
test -f "$ST/usr/share/webkit-libs/fontconfig/fonts.conf"
bi_done "$SRC/fontconfig-$V/COPYING"
IN
