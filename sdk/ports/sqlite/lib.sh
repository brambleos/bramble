#!/bin/sh
set -eu

# The SQLite library, from the same amalgamation the shell in build.sh is made from, so the two
# cannot drift. Static only, like every other library here, and read by Python's _sqlite3.
version=3.55.0
tag=3550000
sha256=1d9c4569215c99f8e8e1c4a8aa405a89105de45bb1ce010a6bfba9dfa74049e8

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
src=$work/sqlite-autoconf-$tag

bramble_lib_stamp sqlite
rm -rf "$src"
bramble_fetch "$work" "sqlite-autoconf-$tag.tar.gz" "$sha256" "https://sqlite.org/2026/sqlite-autoconf-$tag.tar.gz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start sqlite "$version"
cd "$src"
# THREADSAFE=1 because every caller is a program with threads; the load-extension hook is off, as
# nothing here opens a shared library. FTS and RTREE are left out: they are most of the size and no
# caller in Bramble asks for them.
"$CC" -c -O2 -g0 -fPIC -I. -D_GNU_SOURCE -DSQLITE_THREADSAFE=1 -DSQLITE_OMIT_LOAD_EXTENSION \
    -DSQLITE_ENABLE_MATH_FUNCTIONS -DSQLITE_OMIT_DEPRECATED -DHAVE_USLEEP=1 \
    -o sqlite3.o sqlite3.c >build.log 2>&1 || { tail -30 build.log; exit 1; }
"$AR" rcs libsqlite3.a sqlite3.o
"$RANLIB" libsqlite3.a
mkdir -p "$stage/usr/lib" "$stage/usr/include" "$stage/usr/lib/pkgconfig"
cp libsqlite3.a "$stage/usr/lib/"
cp sqlite3.h sqlite3ext.h "$stage/usr/include/"
cat > "$stage/usr/lib/pkgconfig/sqlite3.pc" <<PC
prefix=/usr
exec_prefix=\${prefix}
libdir=\${exec_prefix}/lib
includedir=\${prefix}/include

Name: SQLite
Description: SQL database engine
Version: $version
Libs: -L\${libdir} -lsqlite3 -lm
Libs.private: -lm
Cflags: -I\${includedir}
PC
bramble_lib_finish "$dir/../sqlite/PUBLIC-DOMAIN"
