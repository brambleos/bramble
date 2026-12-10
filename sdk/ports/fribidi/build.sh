#!/bin/sh
set -eu
version=1.0.18
sha256=1de5e8073d035388b71d0b2d452b1da1f8caeea8a7702997b401fe1b6250727f
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../cxx.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp fribidi
rm -rf "$work/fribidi-$version"
bramble_fetch "$work" "fribidi-$version.tar.xz" "$sha256" \
    "https://github.com/fribidi/fribidi/releases/download/v$version/fribidi-$version.tar.xz"
cd "$work"
eval "$("$tool" env)"
bramble_lib_start fribidi "$version"
cd "$work/fribidi-$version"
./configure --host=aarch64-linux-musl --prefix=/usr --disable-shared --enable-static --with-pic --disable-docs >configure.log 2>&1 \
    || { tail -40 configure.log; exit 1; }
make -j4 -C lib >make.log 2>&1 || { tail -40 make.log; exit 1; }
{ make -C lib install DESTDIR="$stage" && make install-pkgconfigDATA DESTDIR="$stage"; } >>make.log 2>&1 || { tail -20 make.log; exit 1; }
bramble_lib_abi
bramble_lib_finish COPYING
