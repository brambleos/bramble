#!/bin/sh
set -eu
nano_version=9.3
nano_sha256=a9affc52c9596ee0682bcdd4ceb3c0b235eb221d83d733dfd9b0dff45897cb0d
curses_version=6.6

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$4
mkdir -p "$out"
sysroot=$work/ncursesw-$curses_version
src=$work/nano-$nano_version
stamp=$(cat "$0" "$dir/../ncurses/build.sh" | shasum -a 256 | cut -c1-64)
if [ "$(cat "$work/nano.built" 2>/dev/null)" = "$stamp" ] && [ -x "$src/src/nano" ] && [ -f "$work/usr/share/man/man1/nano.1" ]; then
    "$pack" "$src/src/nano" "$out/nano.app" --name nano --version "$nano_version" --permissions home,drives --launchpad no --stack 1M
    echo "$nano_version" > "$out/nano.version"
    exit 0
fi
rm -f "$work/nano.built"
sh "$dir/../ncurses/build.sh" "$work" "$tool" "$pack" "$out"
rm -rf "$src"
bramble_fetch "$work" "nano-$nano_version.tar.xz" "$nano_sha256" "https://ftp.gnu.org/gnu/nano/nano-$nano_version.tar.xz"
build=$(sh "$work/ncurses-cross-$curses_version/config.guess")
mkdir -p "$work/env"
cd "$work/env"
eval "$(bramble_tool)"
cd "$src"
./configure --host=$PORT_HOST --build="$build" --prefix=/usr --sysconfdir=/etc \
    --disable-nls --disable-libmagic --enable-utf8 \
    NCURSESW_CFLAGS="-I$sysroot/include/ncursesw -I$sysroot/include" NCURSESW_LIBS="$sysroot/lib/libncursesw.a" \
    CPPFLAGS="-I$sysroot/include/ncursesw -I$sysroot/include" LDFLAGS="-L$sysroot/lib" >configure.log 2>&1 || { tail -20 configure.log; exit 1; }
make -j8 CC="$CC" AR="$AR" RANLIB="$RANLIB" >make.log 2>&1 || { tail -20 make.log; exit 1; }
bramble_man "$work" "$src/doc/nano.1" "$src/doc/nanorc.5"
"$pack" src/nano "$out/nano.app" --name nano --version "$nano_version" --permissions home,drives --launchpad no --stack 1M
echo "$nano_version" > "$out/nano.version"
echo "$stamp" > "$work/nano.built"
