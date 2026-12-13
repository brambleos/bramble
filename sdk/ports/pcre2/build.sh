#!/bin/sh
set -eu
version=10.49
sha256=53c156e1ba416a20da8e65395daa132da0d80e76910424caca3fcdae7831d384
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
work=$(bramble_abs "$1")
if [ $# = 1 ]; then
    . "$dir/../browser.sh"
    bramble_browser_stamp pcre2
    bramble_browser_get "pcre2-$version.tar.bz2" "$sha256" "https://github.com/PCRE2Project/pcre2/releases/download/pcre2-$version/pcre2-$version.tar.bz2"
    bramble_browser_run <<'IN'
bi_apk
bi_unpack "pcre2-$V.tar.bz2" "pcre2-$V"
bi_configure "$SRC/pcre2-$V" --enable-pcre2-16=no --enable-pcre2-32=no --disable-pcre2grep-libz --disable-pcre2grep-libbz2 --disable-jit
rm -rf "$ST/usr/bin"
bi_done "$SRC/pcre2-$V/LICENCE.md"
IN
    exit 0
fi
. "$dir/../lib.sh"
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp pcre2
rm -rf "$work/pcre2-$version"
bramble_fetch "$work" "pcre2-$version.tar.bz2" "$sha256" \
    "https://github.com/PCRE2Project/pcre2/releases/download/pcre2-$version/pcre2-$version.tar.bz2"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start pcre2 "$version"
cd "$work/pcre2-$version"
bramble_lib_configure --enable-pcre2-8 --disable-pcre2-16 --disable-pcre2-32 --disable-jit --disable-pcre2grep-libz \
    --disable-pcre2grep-libbz2 --disable-pcre2test-libreadline --disable-pcre2test-libedit
for f in include/pcre2.h lib/libpcre2-8.a lib/pkgconfig/libpcre2-8.pc; do
    [ -f "$stage/usr/$f" ] || { echo "!! pcre2 did not install $f" >&2; exit 1; }
done
rm -f "$stage/usr/lib/libpcre2-posix.a" "$stage/usr/lib/pkgconfig/libpcre2-posix.pc" "$stage/usr/include/pcre2posix.h"
bramble_lib_finish LICENCE.md
