#!/bin/sh
set -eu
version=1.62
sha256=d83366a8b18ed79fcd8225bf5711bf7091edde40728b6a490b8ad0a7c012efd7
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_stamp libgpg-error
bramble_browser_get "libgpg-error-$version.tar.bz2" "$sha256" "https://gnupg.org/ftp/gcrypt/libgpg-error/libgpg-error-$version.tar.bz2"
bramble_browser_run <<'IN'
bi_apk
bi_unpack "libgpg-error-$V.tar.bz2" "libgpg-error-$V"
bi_configure "$SRC/libgpg-error-$V" --disable-nls --disable-doc --disable-tests --disable-languages --enable-install-gpg-error-config
rm -rf "$ST/usr/bin/gpg-error" "$ST/usr/bin/yat2m" "$ST/usr/share/common-lisp" "$ST/usr/share/libgpg-error"
bi_done "$SRC/libgpg-error-$V/COPYING.LIB"
IN
