#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_pin
tag=$(sed -n 's/^tag=//p' "$dir/build.sh" | head -n 1)
bramble_browser_stamp sqlite "$dir/build.sh"
bramble_browser_get "sqlite-autoconf-$tag.tar.gz" "$sha256" "https://sqlite.org/2026/sqlite-autoconf-$tag.tar.gz"
bramble_browser_run <<'IN'
bi_apk
T=$(echo "$SOURCES" | sed 's/.*sqlite-autoconf-\([0-9]*\).tar.gz.*/\1/')
bi_unpack "sqlite-autoconf-$T.tar.gz" "sqlite-autoconf-$T"
rm -rf "$ST"
mkdir -p "$ST/usr/lib/pkgconfig" "$ST/usr/include"
log gcc -O2 -g0 -fPIC -shared -D_GNU_SOURCE -DSQLITE_THREADSAFE=1 -DSQLITE_ENABLE_MATH_FUNCTIONS -DSQLITE_ENABLE_FTS4 \
    -DSQLITE_ENABLE_FTS5 -DSQLITE_ENABLE_RTREE -DSQLITE_ENABLE_COLUMN_METADATA -DSQLITE_ENABLE_UNLOCK_NOTIFY -DHAVE_USLEEP=1 \
    -Wl,-soname,libsqlite3.so.0 -o "$ST/usr/lib/libsqlite3.so.0" sqlite3.c -lm
ln -s libsqlite3.so.0 "$ST/usr/lib/libsqlite3.so"
cp sqlite3.h sqlite3ext.h "$ST/usr/include/"
printf 'prefix=/usr\nlibdir=${prefix}/lib\nincludedir=${prefix}/include\n\nName: SQLite\nDescription: SQL database engine\nVersion: %s\nLibs: -L${libdir} -lsqlite3\nCflags: -I${includedir}\n' "$V" > "$ST/usr/lib/pkgconfig/sqlite3.pc"
printf 'The author disclaims copyright to this source code. SQLite is in the public domain.\n' > /tmp/PUBLIC-DOMAIN
bi_done /tmp/PUBLIC-DOMAIN
IN
