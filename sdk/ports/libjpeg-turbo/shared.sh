#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_pin
bramble_browser_stamp libjpeg-turbo "$dir/build.sh"
bramble_browser_get "libjpeg-turbo-$version.tar.gz" "$sha256" "https://github.com/libjpeg-turbo/libjpeg-turbo/releases/download/$version/libjpeg-turbo-$version.tar.gz"
bramble_browser_run <<'IN'
bi_apk cmake
bi_unpack "libjpeg-turbo-$V.tar.gz" "libjpeg-turbo-$V"
bi_cmake "$SRC/libjpeg-turbo-$V" -DENABLE_SHARED=ON -DENABLE_STATIC=OFF -DWITH_TURBOJPEG=OFF -DWITH_TOOLS=OFF -DWITH_TESTS=OFF \
    -DWITH_SIMD=ON -DREQUIRE_SIMD=ON
rm -rf "$ST/usr/bin"
bi_done "$SRC/libjpeg-turbo-$V/LICENSE.md" "$SRC/libjpeg-turbo-$V/README.ijg"
IN
