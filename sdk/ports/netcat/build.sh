#!/bin/sh
set -eu

version=1.239
sha256=8a2e52ea411f68c89952c944c32e4e5efbe901a566fb5fc6bbe92844a49b2a8e
debian=1.239-1
debian_sha256=c0cd4380d674ef7e4dc96c2b970735b09a5e02741f50be96e6f5a2efc42e3119

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../net.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
src=$work/netcat-openbsd-$version
stage=$work/stage/netcat
bramble_stamp "$work" netcat "$0" "$out/netcat.pkg"

rm -rf "$src" "$work/netcat-debian/debian"
bramble_fetch "$work" "netcat-openbsd_$version.orig.tar.gz" "$sha256" \
    "https://deb.debian.org/debian/pool/main/n/netcat-openbsd/netcat-openbsd_$version.orig.tar.gz"
bramble_fetch "$(bramble_abs "$work/netcat-debian")" "netcat-openbsd_$debian.debian.tar.xz" "$debian_sha256" \
    "https://deb.debian.org/debian/pool/main/n/netcat-openbsd/netcat-openbsd_$debian.debian.tar.xz"
cd "$src"
for p in $(cat "$work/netcat-debian/debian/patches/series"); do
    patch -p1 -s < "$work/netcat-debian/debian/patches/$p"
done
cd "$work"
eval "$(bramble_tool)"
cd "$src"
"$CC" $(bramble_cflags -Os) -D_GNU_SOURCE -DDEBIAN_VERSION="\"$debian\"" -I"$dir/compat" -include "$dir/compat/prelude.h" \
    -Wno-macro-redefined -Wno-pointer-sign -static -o nc netcat.c atomicio.c socks.c "$dir/compat/compat.c" \
    >make.log 2>&1 || { tail -30 make.log; exit 1; }

# The Dell stick ships its own /usr/bin/nc in package wyse-usr, so a netcat package that asks for
# that name can never be installed there. The x86_64 package installs the program as nc.openbsd and
# takes the man page with the same name; the Pi's package keeps plain nc.
name=nc
packname=nc
if [ "$PORT_ARCH" = x86_64 ]; then name=nc.openbsd; packname=nc-openbsd; fi
rm -rf "$stage"
bramble_net_program "$src/nc" "$stage" "$packname" "$version" "" "$name"
bramble_man "$stage" "$src/nc.1=$name.1"
mkdir -p "$stage/usr/share/licenses/netcat"
cp "$dir/LICENSE" "$stage/usr/share/licenses/netcat/"
bramble_net_package "$stage" "$out" netcat "$version"
echo "$bramble_new_stamp" > "$bramble_stamp_file"
