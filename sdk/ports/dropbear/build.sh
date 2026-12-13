#!/bin/sh
set -eu
version=2026.94
sha256=e098034a843699200c8c977a991fff73159735bf795d5f72ef672c41a6b1ae81
url=https://matt.ucc.asn.au/dropbear/releases/dropbear-$version.tar.bz2
here=$(cd "$(dirname "$0")" && pwd)
. "$here/../fetch.sh"
. "$here/../lib.sh"
work=$1
tool=$2
pack=$3
out=$4
mkdir -p "$work" "$out"
tarball=$work/dropbear-$version.tar.bz2
if [ ! -f "$tarball" ]; then
    curl -sSfL -o "$tarball.part" "$url"
    mv "$tarball.part" "$tarball"
fi
if ! echo "$sha256  $tarball" | shasum -a 256 -c - >/dev/null 2>&1; then
    echo "dropbear: $tarball does not match the pinned SHA-256; deleted it"
    rm -f "$tarball"
    exit 1
fi
src=$work/dropbear-$version
rm -rf "$src"
tar -xjf "$tarball" -C "$work"
cp "$here/localoptions.h" "$src/"
cd "$src"
patch -s -p1 < "$here/empty-password.patch"
eval "$(bramble_tool)"
./configure --host=$PORT_HOST --disable-zlib --disable-lastlog --disable-utmp --disable-utmpx --disable-wtmp --disable-wtmpx --disable-pututline --disable-pututxline >configure.log 2>&1 || { tail -20 configure.log; exit 1; }
make -j8 PROGRAMS="dropbear dbclient dropbearkey" CC="$CC" AR="$AR" RANLIB="$RANLIB" >make.log 2>&1 || { tail -20 make.log; exit 1; }
"$pack" dropbear "$out/dropbear.app" --name dropbear --version "$version" --permissions network,home,accounts,shell --launchpad no --stack 1M
"$pack" dbclient "$out/dbclient.app" --name dbclient --version "$version" --permissions network,home --launchpad no --stack 1M
"$pack" dropbearkey "$out/dropbearkey.app" --name dropbearkey --version "$version" --permissions home --launchpad no --stack 1M
if [ -n "${5:-}" ]; then
    mkdir -p "$5/share/man/man1" "$5/share/man/man8"
    cp manpages/dbclient.1 manpages/dropbearkey.1 "$5/share/man/man1/"
    cp manpages/dropbear.8 "$5/share/man/man8/"
fi
