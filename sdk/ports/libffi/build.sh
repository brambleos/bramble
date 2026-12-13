#!/bin/sh
set -eu
version=3.8.3
sha256=ec4eced49619165c5a18a66b00a0a501250e74eb1b0e7b6547c8beabf95a98e2
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp libffi
rm -rf "$work/libffi-$version"
bramble_fetch "$work" "libffi-$version.tar.gz" "$sha256" \
    "https://github.com/libffi/libffi/releases/download/v$version/libffi-$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start libffi "$version"
cd "$work/libffi-$version"
bramble_lib_configure --with-pic --disable-docs --disable-multi-os-directory --disable-exec-static-tramp
bramble_lib_finish LICENSE
