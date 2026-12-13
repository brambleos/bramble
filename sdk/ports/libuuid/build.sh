#!/bin/sh
set -eu
version=2.42.4
sha256=fbd62a100ab7bb8746ba0661255c3c48185b1e9021507c624da01fbc696330ec
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp libuuid
rm -rf "$work/util-linux-$version"
bramble_fetch "$work" "util-linux-$version.tar.xz" "$sha256" \
    "https://www.kernel.org/pub/linux/utils/util-linux/v${version%.*}/util-linux-$version.tar.xz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start libuuid "$version"
cd "$work/util-linux-$version"
bramble_lib_configure --disable-all-programs --enable-libuuid --disable-nls --without-python --without-systemd \
    --without-udev --without-tinfo --without-ncurses --without-ncursesw --disable-bash-completion --disable-asciidoc \
    --without-cryptsetup --without-readline --without-libmagic --without-econf
[ -f "$stage/usr/include/uuid/uuid.h" ] && [ -f "$stage/usr/lib/libuuid.a" ] || { echo "!! libuuid did not install" >&2; exit 1; }
find "$stage/usr/lib" -name '*.a' ! -name libuuid.a -exec rm -f {} +
find "$stage/usr/lib/pkgconfig" -name '*.pc' ! -name uuid.pc -exec rm -f {} +
find "$stage/usr/include" -mindepth 1 -maxdepth 1 ! -name uuid -exec rm -rf {} +
bramble_lib_finish Documentation/licenses/COPYING.BSD-3-Clause
