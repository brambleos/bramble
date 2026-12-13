#!/bin/sh
set -eu
version=2.18.4
sha256=95013637eff5f81d4871dd16cd098c273264c16d0f9f0b27cc43b81b2794bee3
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp fontconfig
rm -rf "$work/fontconfig-$version"
bramble_fetch "$work" "fontconfig-$version.tar.xz" "$sha256" \
    "https://gitlab.freedesktop.org/api/v4/projects/890/packages/generic/fontconfig/$version/fontconfig-$version.tar.xz" \
    "https://www.freedesktop.org/software/fontconfig/release/fontconfig-$version.tar.xz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start fontconfig "$version" "freetype,expat"
cd "$work/fontconfig-$version"
bramble_lib_configure --with-pic --sysconfdir=/etc --localstatedir=/var --disable-docs --disable-cache-build \
    --disable-nls --with-default-fonts=/System/Library/Fonts --with-baseconfigdir=/usr/share/fontconfig \
    --with-configdir=/usr/share/fontconfig/conf.d --with-templatedir=/usr/share/fontconfig/conf.avail \
    --with-cache-dir=/var/cache/fontconfig ac_cv_va_copy=C99 fc_cv_c99_vsnprintf=yes
test -f "$stage/usr/share/fontconfig/fonts.conf" || { echo "!! fontconfig installed no fonts.conf" >&2; exit 1; }
bramble_lib_finish COPYING
