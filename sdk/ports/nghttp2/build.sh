#!/bin/sh
set -eu
version=1.71.0
sha256=c0f55121d88650e4b9227aec28cebaf664d2417ca60fe70be0f8d38829f52116
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_stamp nghttp2
bramble_browser_get "nghttp2-$version.tar.xz" "$sha256" "https://github.com/nghttp2/nghttp2/releases/download/v$version/nghttp2-$version.tar.xz"
bramble_browser_run <<'IN'
bi_apk cmake
bi_unpack "nghttp2-$V.tar.xz" "nghttp2-$V"
bi_cmake "$SRC/nghttp2-$V" -DENABLE_LIB_ONLY=ON -DENABLE_DOC=OFF -DBUILD_STATIC_LIBS=OFF -DBUILD_TESTING=OFF
bi_done "$SRC/nghttp2-$V/COPYING"
IN
