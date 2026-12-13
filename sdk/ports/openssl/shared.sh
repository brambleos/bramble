#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_pin
bramble_browser_stamp openssl "$dir/build.sh"
bramble_browser_get "openssl-$version.tar.gz" "$sha256" "https://github.com/openssl/openssl/releases/download/openssl-$version/openssl-$version.tar.gz"
bramble_browser_run <<'IN'
bi_apk
bi_unpack "openssl-$V.tar.gz" "openssl-$V"
rm -rf "$ST"
log ./Configure "linux-$PORT_CMAKE_PROCESSOR" --prefix=/usr --libdir=lib --openssldir=/usr/lib/ssl shared no-tests no-docs no-apps no-module no-secure-memory \
    no-dso no-engine no-async no-afalgeng no-devcryptoeng -O2 -g0
log make -j"$J"
log make install_sw DESTDIR="$ST"
rm -f "$ST"/usr/lib/*.a
rm -rf "$ST/usr/bin"
bi_done "$SRC/openssl-$V/LICENSE.txt"
IN
