#!/bin/sh
set -eu
version=3.0.11
sha256=d0cd841bc8e55b9da888106c00dc256d05b7d1d8e5a46f4be4eb4c5125bd2dc4
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp pkgconf
rm -rf "$work/pkgconf-$version"
bramble_fetch "$work" "pkgconf-$version.tar.xz" "$sha256" \
    "https://distfiles.ariadne.space/pkgconf/pkgconf-$version.tar.xz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start pkgconf "$version"
cd "$work/pkgconf-$version"
bramble_lib_configure --with-system-libdir=/usr/lib --with-system-includedir=/usr/include \
    --with-pkg-config-dir=/usr/lib/pkgconfig:/usr/share/pkgconfig
cp "$stage/usr/bin/pkgconf" "$stage/usr/bin/pkg-config"
rm -f "$stage/usr/bin/bomtool" "$stage/usr/bin/pccritic" "$stage/usr/bin/spdxtool"
bramble_tool_finish COPYING
