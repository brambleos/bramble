#!/bin/sh
set -eu
version=4.21.0
sha256=1d8a444a223cc5464240777346e125de51d8e6abf0b8bac742ac84609167dc87
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_stamp libtasn1
bramble_browser_get "libtasn1-$version.tar.gz" "$sha256" "https://ftp.gnu.org/gnu/libtasn1/libtasn1-$version.tar.gz"
bramble_browser_run <<'IN'
bi_apk
bi_unpack "libtasn1-$V.tar.gz" "libtasn1-$V"
bi_configure "$SRC/libtasn1-$V" --disable-doc --disable-valgrind-tests
rm -rf "$ST/usr/bin"
bi_done "$SRC/libtasn1-$V/COPYING"
IN
