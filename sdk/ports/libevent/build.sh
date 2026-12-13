#!/bin/sh
set -eu

version=2.1.13-stable
sha256=f7e9383b8c0baa81b687e5b5eecc01beefaf1b19b64151d95ed61647fe7a315c

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
src=$work/libevent-$version
inst=$work/libevent-inst-$version
bramble_stamp "$work" libevent "$0" "$inst/lib/libevent_core.a"

rm -rf "$src" "$inst"
bramble_fetch "$work" "libevent-$version.tar.gz" "$sha256" \
    "https://github.com/libevent/libevent/releases/download/release-$version/libevent-$version.tar.gz"
mkdir -p "$work/env"
cd "$work/env"
eval "$(bramble_tool)"
cd "$src"
./configure --host=$PORT_HOST --prefix="$inst" --disable-shared --enable-static --disable-openssl \
    --disable-samples --disable-libevent-regress --disable-debug-mode --disable-thread-support --with-pic \
    >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
make -j8 >make.log 2>&1 && make install >>make.log 2>&1 || { tail -40 make.log; exit 1; }
echo "$bramble_new_stamp" > "$bramble_stamp_file"
echo "built static libevent $version for $PORT_ARCH"
