#!/bin/sh
set -eu
version=2.15.4
sha256=98087fd181d9070724f3fbc65c7377db03038eb92bd882374daff44940138821
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../cxx.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp libxml2
rm -rf "$work/libxml2-$version"
bramble_fetch "$work" "libxml2-$version.tar.xz" "$sha256" \
    "https://download.gnome.org/sources/libxml2/${version%.*}/libxml2-$version.tar.xz"
cd "$work"
eval "$("$tool" env)"
bramble_lib_start libxml2 "$version"
cd "$work/libxml2-$version"
./configure --host=aarch64-linux-musl --prefix=/usr --disable-shared --enable-static --with-pic --without-python \
    --without-modules --without-zlib --without-icu --without-readline --without-history --without-docs >configure.log 2>&1 \
    || { tail -40 configure.log; exit 1; }
make -j4 libxml2.la >make.log 2>&1 || { tail -40 make.log; exit 1; }
{ make install-libLTLIBRARIES install-pkgconfigDATA DESTDIR="$stage" && make -C include install DESTDIR="$stage"; } >>make.log 2>&1 \
    || { tail -20 make.log; exit 1; }
bramble_lib_abi
bramble_lib_finish Copyright
