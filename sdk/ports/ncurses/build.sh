#!/bin/sh
set -eu

version=6.6
sha256=355b4cbbed880b0381a04c46617b7656e362585d52e9cf84a67e2009b749ff11

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
src=$work/ncurses-$version
host=$work/ncurses-host-$version
cross=$work/ncurses-cross-$version
sysroot=$work/ncursesw-$version
bramble_stamp "$work" ncurses "$0" "$sysroot/lib/libncursesw.a" "$sysroot/bin/tic"

rm -rf "$src" "$host" "$cross" "$sysroot"
bramble_fetch "$work" "ncurses-$version.tar.gz" "$sha256" \
    "https://ftp.gnu.org/gnu/ncurses/ncurses-$version.tar.gz" \
    "https://invisible-island.net/archives/ncurses/ncurses-$version.tar.gz"
build=$(sh "$src/config.guess")
cp -R "$src" "$host"
mv "$src" "$cross"

cd "$host"
env -u CC -u CFLAGS -u LDFLAGS ./configure --without-shared --without-debug --without-ada --without-cxx --without-cxx-binding \
    --without-manpages --without-tests --enable-widec >configure.log 2>&1 || { tail -20 configure.log; exit 1; }
make -j8 -C include >make.log 2>&1 && make -j8 -C ncurses >>make.log 2>&1 && make -j8 -C progs tic infocmp >>make.log 2>&1 \
    || { tail -20 make.log; exit 1; }
mkdir -p "$sysroot/bin"
cp progs/tic progs/infocmp "$sysroot/bin/"

hostcc=$(command -v cc)
mkdir -p "$work/env"
cd "$work/env"
eval "$(bramble_tool)"
cd "$cross"
./configure --host=$PORT_HOST --build="$build" --prefix="$sysroot" \
    --without-shared --without-debug --without-ada --without-cxx --without-cxx-binding --without-manpages --without-progs \
    --without-tests --without-pkg-config --enable-widec --disable-database --disable-db-install --disable-home-terminfo \
    --disable-stripping --with-fallbacks=xterm-256color,xterm,linux,vt100,dumb,screen-256color,screen,tmux-256color,tmux \
    --with-tic-path="$sysroot/bin/tic" --with-infocmp-path="$sysroot/bin/infocmp" \
    --with-build-cc="$hostcc" >configure.log 2>&1 || { tail -20 configure.log; exit 1; }
make -j8 libs >make.log 2>&1 && make install.libs >>make.log 2>&1 || { tail -20 make.log; exit 1; }
for h in curses.h ncurses.h term.h termcap.h unctrl.h ncurses_dll.h; do
    if [ -f "$sysroot/include/ncursesw/$h" ]; then
        ln -sf "ncursesw/$h" "$sysroot/include/$h"
    fi
done
ln -sf libncursesw.a "$sysroot/lib/libncurses.a"
ln -sf libncursesw.a "$sysroot/lib/libcurses.a"
ln -sf libncursesw.a "$sysroot/lib/libtinfo.a"
echo "$bramble_new_stamp" > "$bramble_stamp_file"
echo "built static ncursesw $version for $PORT_ARCH"
