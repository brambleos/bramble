#!/bin/sh
set -eu
tz_version=2026f
code_sha256=5a18da01393679ef2559214dc687563f7f3d05691f6f58b7fbc0166f3e796cd6
data_sha256=01b4a91cec5167ed48c11e8ab78f2048cead78ce94b0cafcad0ae8c5a3044d3d
regions="africa antarctica asia australasia europe northamerica southamerica etcetera backward"

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
script=$dir/build.sh
. "$dir/../fetch.sh"

work=$(bramble_abs "$1")
out=$work/usr/share/zoneinfo
src=$work/tzdb-$tz_version
if bramble_current "$work" tzdata "$script" "$out/zone.tab" "$out/Europe/London"; then
    exit 0
fi
rm -rf "$out.new"
mkdir -p "$src"
bramble_fetch "$src" "tzcode$tz_version.tar.gz" "$code_sha256" "https://data.iana.org/time-zones/releases/tzcode$tz_version.tar.gz"
bramble_fetch "$src" "tzdata$tz_version.tar.gz" "$data_sha256" "https://data.iana.org/time-zones/releases/tzdata$tz_version.tar.gz"
cd "$src"
make CC="${HOSTCC:-cc}" zic >make.log 2>&1 || { tail -20 make.log; exit 1; }
mkdir -p "$out.new"
./zic -b slim -d "$out.new" $regions
awk '$1 == "Link" { print $2, $3 }' $regions | while read -r target name; do
    up=$(printf '%s' "$name" | sed 's|[^/]*$||; s|[^/]*/|../|g')
    rm -f "$out.new/$name"
    ln -s "$up$target" "$out.new/$name"
done
cp zone.tab zone1970.tab iso3166.tab "$out.new/"
cp version "$out.new/+VERSION"
rm -rf "$out"
mv "$out.new" "$out"
bramble_built "$work" tzdata "$script"
echo "tzdata $tz_version: $(find "$out" -type f | wc -l | tr -d ' ') files and $(find "$out" -type l | wc -l | tr -d ' ') links, $(find "$out" -type f -exec cat {} + | wc -c | tr -d ' ') bytes, in $out"
