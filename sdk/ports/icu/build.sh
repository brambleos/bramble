#!/bin/sh
set -eu
version=79.1
sha256=06fa63ecb521048f8082f12ad988f6b678d90cbd88aafce24cbc94902b191d99
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_stamp icu
bramble_browser_get "icu4c-$version-sources.tgz" "$sha256" "https://github.com/unicode-org/icu/releases/download/release-$version/icu4c-$version-sources.tgz"
bramble_browser_run <<'IN'
bi_apk
bi_unpack "icu4c-$V-sources.tgz" icu
bi_configure "$SRC/icu/source" --disable-tests --disable-samples --disable-extras --disable-icuio --disable-layoutex \
    --with-data-packaging=library
rm -rf "$ST/usr/bin" "$ST/usr/sbin" "$ST/usr/share/icu" "$ST/usr/lib/icu"
bi_done "$SRC/icu/LICENSE"
IN
