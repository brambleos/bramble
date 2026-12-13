#!/bin/sh
set -eu

version=0.8.15
sha256=44e2bab43dfe2c171743297631ce558c6d9ed38b87a66fd751cef617574b375e

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../net.sh"

work=$(bramble_abs "$1/traceroute")
tool=$2
pack=$3
out=$(bramble_abs "$4")
src=$work/toybox-$version
stage=$work/stage
bramble_stamp "$work" traceroute "$0" "$out/traceroute.pkg"

rm -rf "$src"
bramble_fetch "$work" "toybox-$version.tar.gz" "$sha256" \
    "https://landley.net/toybox/downloads/toybox-$version.tar.gz"
cd "$src"
sh scripts/prereq/build.sh >prereq.log 2>&1 || { tail -20 prereq.log; exit 1; }
mkdir -p prereq bramble-out
cp toybox-prereq prereq/toybox
for i in $(prereq/toybox); do
    ln -sf toybox "prereq/$i"
done
cd "$work"
eval "$(bramble_tool)"
cd "$src"
PATH=$src/prereq:$PATH
HOSTCC=$(PATH=/usr/bin:/bin command -v cc)
LDOPTIMIZE=-Wl,--gc-sections
LDFLAGS="$(bramble_program_ldflags -Wl,--strip-all)"
NOSTRIP=1
CPUS=4
PREFIX=$src/bramble-out/
OPTIMIZE="$(bramble_cflags -Os -ffunction-sections -fdata-sections -fno-asynchronous-unwind-tables -fno-strict-aliasing)"
export PATH HOSTCC LDOPTIMIZE LDFLAGS NOSTRIP CPUS PREFIX OPTIMIZE
make defconfig >config.log 2>&1 || { tail -20 config.log; exit 1; }
bash scripts/single.sh traceroute >make.log 2>&1 || { tail -40 make.log; exit 1; }

rm -rf "$stage"
bramble_net_program "$src/bramble-out/traceroute" "$stage" traceroute "$version"
mkdir -p "$stage/usr/share/licenses/traceroute"
cp "$dir/LICENSE" "$stage/usr/share/licenses/traceroute/"
bramble_net_package "$stage" "$out" traceroute "$version"
echo "$bramble_new_stamp" > "$bramble_stamp_file"
