#!/bin/sh
set -eu

version=3.55.0
tag=3550000
sha256=1d9c4569215c99f8e8e1c4a8aa405a89105de45bb1ce010a6bfba9dfa74049e8

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$4
mkdir -p "$out"
src=$work/sqlite-autoconf-$tag

pack_sqlite() {
    "$pack" "$src/sqlite3" "$out/sqlite3.app" --name sqlite3 --version "$version" --permissions home,drives --launchpad no --stack 4M
    echo "$version" > "$out/sqlite3.version"
}

stamp=$(shasum -a 256 < "$0" | cut -c1-64)
if [ "$(cat "$work/sqlite.built" 2>/dev/null)" = "$stamp" ] && [ -x "$src/sqlite3" ] && [ -f "$work/usr/share/man/man1/sqlite3.1" ]; then
    pack_sqlite
    exit 0
fi
rm -f "$work/sqlite.built"
rm -rf "$src"
bramble_fetch "$work" "sqlite-autoconf-$tag.tar.gz" "$sha256" "https://sqlite.org/2026/sqlite-autoconf-$tag.tar.gz"
mkdir -p "$work/env"
cd "$work/env"
eval "$(bramble_tool)"
cd "$src"
"$CC" -O2 -I. -D_GNU_SOURCE -DSQLITE_THREADSAFE=0 -DSQLITE_OMIT_LOAD_EXTENSION -DSQLITE_ENABLE_MATH_FUNCTIONS \
    -DSQLITE_ENABLE_FTS4 -DSQLITE_ENABLE_FTS5 -DSQLITE_ENABLE_RTREE -DSQLITE_ENABLE_DBSTAT_VTAB \
    -DSQLITE_ENABLE_STMTVTAB -DSQLITE_ENABLE_BYTECODE_VTAB -DSQLITE_ENABLE_EXPLAIN_COMMENTS -DHAVE_USLEEP=1 \
    -static -Wl,--strip-all \
    -o sqlite3 shell.c sqlite3.c -lm >build.log 2>&1 \
    || { tail -30 build.log; exit 1; }
file sqlite3 | grep -q "$PORT_FILE_ARCH" || { echo "!! sqlite3 is not an $PORT_ARCH binary" >&2; exit 1; }
bramble_man "$work" "$src/sqlite3.1"
pack_sqlite
echo "$stamp" > "$work/sqlite.built"
