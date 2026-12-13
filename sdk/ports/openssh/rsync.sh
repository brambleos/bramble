#!/bin/sh
set -eu

version=3.5.2
sha256=a10d591825251e070f74c98df3daad195def4ed81b4a2de16169026aea33f6c8

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../net.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
src=$work/rsync-$version
stage=$work/stage/rsync
bramble_stamp "$work" rsync "$dir/rsync.sh" "$out/rsync.pkg"

rm -rf "$src"
bramble_fetch "$work" "rsync-$version.tar.gz" "$sha256" \
    "https://download.samba.org/pub/rsync/src/rsync-$version.tar.gz" \
    "https://rsync.samba.org/ftp/rsync/src/rsync-$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
cd "$src"
./configure --host=$PORT_HOST --prefix=/usr --disable-md2man --disable-openssl --disable-xxhash \
    --disable-zstd --disable-lz4 --disable-idn --disable-acl-support --disable-xattr-support --disable-openat2 \
    --disable-roll-simd --disable-md5-asm --disable-roll-asm --with-included-popt --with-included-zlib \
    CFLAGS="-O2 -g0" LDFLAGS=-static >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
make -j8 rsync >make.log 2>&1 || { tail -40 make.log; exit 1; }

rm -rf "$stage"
bramble_net_program "$src/rsync" "$stage" rsync "$version" home,drives,network,shell
mkdir -p "$stage/usr/share/licenses/rsync"
bramble_man "$stage" "$src/rsync.1" "$src/rsyncd.conf.5"
cp "$src/COPYING" "$stage/usr/share/licenses/rsync/COPYING"
printf 'rsync %s: GPL-3.0-or-later, COPYING; source: rsync-%s.tar.gz from download.samba.org, sha256 %s\nbundled in: popt (MIT) and zlib (Zlib) from the rsync tarball\n' \
    "$version" "$version" "$sha256" > "$stage/usr/share/licenses/rsync/SOURCE"
bramble_net_package "$stage" "$out" rsync "$version"
echo "$bramble_new_stamp" > "$bramble_stamp_file"
