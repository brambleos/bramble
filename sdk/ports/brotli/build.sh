#!/bin/sh
set -eu
version=1.2.1
sha256=98d35d11a78dc453aebb7d10c3748f3f73ff78c8267c0dc697b8631f67bf7e8f
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_stamp brotli
bramble_browser_get "brotli-$version.tar.gz" "$sha256" "https://github.com/google/brotli/archive/refs/tags/v$version.tar.gz"
bramble_browser_run <<'IN'
bi_apk cmake
bi_unpack "brotli-$V.tar.gz" "brotli-$V"
bi_cmake "$SRC/brotli-$V" -DBROTLI_BUILD_TOOLS=OFF -DBUILD_TESTING=OFF
bi_done "$SRC/brotli-$V/LICENSE"
IN
