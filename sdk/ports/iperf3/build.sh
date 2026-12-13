#!/bin/sh
set -eu

version=3.22.1
sha256=de018b5252e2a7068c89fac8b35a295d83334f2b7814aa9532a2a8107b04a4a9

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../net.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
src=$work/iperf-$version
stage=$work/stage/iperf3
bramble_stamp "$work" iperf3 "$0" "$out/iperf3.pkg"

rm -rf "$src"
bramble_fetch "$work" "iperf-$version.tar.gz" "$sha256" \
    "https://downloads.es.net/pub/iperf/iperf-$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
cd "$src"
./configure --host=$PORT_HOST --prefix=/usr --disable-shared --enable-static-bin --without-openssl \
    --without-sctp >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
make -j8 >make.log 2>&1 || { tail -40 make.log; exit 1; }

rm -rf "$stage"
bramble_net_program "$src/src/iperf3" "$stage" iperf3 "$version" home,drives,network
bramble_man "$stage" "$src/src/iperf3.1"
mkdir -p "$stage/usr/share/licenses/iperf3"
cp "$dir/LICENSE" "$stage/usr/share/licenses/iperf3/"
bramble_net_package "$stage" "$out" iperf3 "$version"
echo "$bramble_new_stamp" > "$bramble_stamp_file"
