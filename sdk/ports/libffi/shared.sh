#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_pin
bramble_browser_stamp libffi "$dir/build.sh"
bramble_browser_get "libffi-$version.tar.gz" "$sha256" "https://github.com/libffi/libffi/releases/download/v$version/libffi-$version.tar.gz"
bramble_browser_run <<'IN'
bi_apk
bi_unpack "libffi-$V.tar.gz" "libffi-$V"
bi_configure "$SRC/libffi-$V" --disable-docs --disable-multi-os-directory --disable-exec-static-tramp
bi_done "$SRC/libffi-$V/LICENSE"
IN
