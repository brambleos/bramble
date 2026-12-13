#!/bin/sh
set -eu

version=5.4.9
sha256=2335b6c582a52654f94612bf10d2f4672805d05329aa6568b1d8cd9e5c6fb8e6

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$4
mkdir -p "$out"
src=$work/lua-$version

pack_lua() {
    "$pack" "$src/src/lua" "$out/lua.app" --name lua --version "$version" --permissions home,drives,shell --launchpad no --stack 4M
    "$pack" "$src/src/luac" "$out/luac.app" --name luac --version "$version" --permissions home,drives --launchpad no --stack 1M
    echo "$version" > "$out/lua.version"
    echo "$version" > "$out/luac.version"
}

stamp=$(cat "$0" "$dir/../compat/shcwd.c" | shasum -a 256 | cut -c1-64)
if [ "$(cat "$work/lua.built" 2>/dev/null)" = "$stamp" ] && [ -x "$src/src/lua" ] && [ -f "$work/usr/share/man/man1/lua.1" ]; then
    pack_lua
    exit 0
fi
rm -f "$work/lua.built"
rm -rf "$src"
bramble_fetch "$work" "lua-$version.tar.gz" "$sha256" "https://www.lua.org/ftp/lua-$version.tar.gz"
mkdir -p "$work/env"
cd "$work/env"
eval "$(bramble_tool)"
"$CC" -O2 -c "$dir/../compat/shcwd.c" -o "$work/compat-shcwd.o"
cd "$src/src"
make -j8 posix CC="$CC -std=gnu99" AR="$AR rc" RANLIB="$RANLIB" MYLDFLAGS="$(bramble_program_ldflags -Wl,--strip-all)" MYLIBS="$work/compat-shcwd.o" >make.log 2>&1 \
    || { tail -30 make.log; exit 1; }
for b in lua luac; do
    file "$b" | grep -q "$PORT_FILE_ARCH" || { echo "!! $b is not an $PORT_ARCH binary" >&2; exit 1; }
done
bramble_man "$work" "$src/doc/lua.1" "$src/doc/luac.1"
pack_lua
echo "$stamp" > "$work/lua.built"
