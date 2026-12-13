#!/bin/sh
set -eu
version=1.12.5
sha256=e44f3071bd66b6b06b7982af42bef28001984f7ea240f9fa74b575202686cbdd
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_stamp libgcrypt
bramble_browser_get "libgcrypt-$version.tar.bz2" "$sha256" "https://gnupg.org/ftp/gcrypt/libgcrypt/libgcrypt-$version.tar.bz2"
bramble_browser_run <<'IN'
bi_apk
bi_unpack "libgcrypt-$V.tar.bz2" "libgcrypt-$V"
bi_configure "$SRC/libgcrypt-$V" --disable-doc --with-libgpg-error-prefix="$SYS/usr" --disable-jent-support
rm -rf "$ST/usr/bin"
bi_done "$SRC/libgcrypt-$V/COPYING.LIB" "$SRC/libgcrypt-$V/LICENSES"
IN
