#!/bin/sh
set -eu
version=5.4.9
sha256=2335b6c582a52654f94612bf10d2f4672805d05329aa6568b1d8cd9e5c6fb8e6
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../cxx.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
bramble_lib_stamp liblua
rm -rf "$work/lua-$version"
bramble_fetch "$work" "lua-$version.tar.gz" "$sha256" \
    "https://www.lua.org/ftp/lua-$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start liblua "$version"
cd "$work/lua-$version"
make -C src -j4 liblua.a CC="$CC" AR="$AR rc" RANLIB="$RANLIB" MYCFLAGS="$CFLAGS -DLUA_USE_POSIX" >make.log 2>&1 \
    || { tail -40 make.log; exit 1; }
mkdir -p "$stage/usr/include" "$stage/usr/lib/pkgconfig"
cp src/lua.h src/luaconf.h src/lualib.h src/lauxlib.h src/lua.hpp "$stage/usr/include/"
cp src/liblua.a "$stage/usr/lib/"
for pc in lua lua5.4; do
    printf 'prefix=/usr\nlibdir=${prefix}/lib\nincludedir=${prefix}/include\n\nName: Lua\nDescription: Lua %s library\nVersion: %s\nLibs: -L${libdir} -llua\nLibs.private: -lm\nCflags: -I${includedir}\n' "$version" "$version" > "$stage/usr/lib/pkgconfig/$pc.pc"
done
sed -n '/Copyright (C) 1994/,/^\*\*\*\*\*\*\*\*/p' src/lua.h | sed 's/^\* *//' > LICENSE
grep -q "Permission is hereby granted" LICENSE || { echo "!! no licence text in lua.h" >&2; exit 1; }
bramble_lib_abi
bramble_lib_finish LICENSE
