#!/bin/sh
set -eu

version=1.9.2
sha256=b524fa21994b6e834200ceb8c27f1b84bda5982fe35706f058196c079db94d5d

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../net.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
ssl=$(bramble_abs "$5")
src=$work/ldns-$version
stage=$work/stage/drill
bramble_stamp "$work" drill "$0" "$out/drill.pkg"
[ -f "$ssl/lib/libssl.a" ] || { echo "!! no static OpenSSL in $ssl; run make libs" >&2; exit 1; }

rm -rf "$src"
bramble_fetch "$work" "ldns-$version.tar.gz" "$sha256" \
    "https://nlnetlabs.nl/downloads/ldns/ldns-$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
cd "$src"
./configure --host=$PORT_HOST --prefix=/usr --sysconfdir=/etc --disable-shared --with-drill \
    --with-ssl="$ssl" --disable-gost LDFLAGS=-static LIBS=-lpthread \
    >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
make -j8 >make.log 2>&1 || { tail -40 make.log; exit 1; }

rm -rf "$stage"
bramble_net_program "$src/drill/drill" "$stage" drill "$version"
bramble_man "$stage" "$src/drill/drill.1"
mkdir -p "$stage/usr/share/licenses/drill"
cp "$dir/LICENSE" "$stage/usr/share/licenses/drill/"
bramble_net_package "$stage" "$out" drill "$version"
echo "$bramble_new_stamp" > "$bramble_stamp_file"
