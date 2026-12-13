#!/bin/sh
set -eu
version=2.11.0
sha256=61e7614b602201c28a189dafee78f5bceaee192bbde46a930752ff09cf5542fa
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp expat
rm -rf "$work/expat-$version"
bramble_fetch "$work" "expat-$version.tar.xz" "$sha256" \
    "https://github.com/libexpat/libexpat/releases/download/R_$(echo "$version" | tr . _)/expat-$version.tar.xz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start expat "$version"
cd "$work/expat-$version"
bramble_lib_configure --with-pic --without-docbook --without-examples --without-tests --without-xmlwf
bramble_lib_finish COPYING
