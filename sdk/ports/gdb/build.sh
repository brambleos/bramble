#!/bin/sh
set -eu

version=17.2
gmp_version=6.3.0
mpfr_version=4.2.2
curses_version=6.6

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$4
mkdir -p "$out"
src=$work/gdb-$version
obj=$work/gdb-build
deps=$work/gdb-deps
curses=$work/ncursesw-$curses_version
data=$work/usr/share/gdb

pack_gdb() {
    rm -rf "$data"
    mkdir -p "$data/syscalls"
    cp "$src/COPYING" "$src/COPYING.LIB" "$data/"
    cp "$src/gdb/syscalls/gdb-syscalls.dtd" "$src/gdb/syscalls/$PORT_GDB_SYSCALLS-linux.xml" "$data/syscalls/"
    mkdir -p "$work/usr/share/man/man1"
    cp "$src/gdb/doc/gdb.1" "$work/usr/share/man/man1/gdb.1"
    "$pack" "$obj/gdb/gdb" "$out/gdb.app" --name gdb --version "$version" --permissions home,drives,shell --launchpad no --stack 8M
    echo "$version" > "$out/gdb.version"
}

stamp=$(cat "$0" "$dir/sources" "$dir/../ncurses/build.sh" | shasum -a 256 | cut -c1-64)
if [ "$(cat "$work/gdb.built" 2>/dev/null)" = "$stamp" ] && [ -x "$obj/gdb/gdb" ]; then
    pack_gdb
    exit 0
fi
rm -f "$work/gdb.built"
sh "$dir/../ncurses/build.sh" "$work" "$tool" "$pack" "$out"
rm -rf "$src" "$obj" "$deps" "$work/gmp-$gmp_version" "$work/mpfr-$mpfr_version"
while read -r sum file url; do
    bramble_fetch "$work" "$file" "$sum" "$url"
done < "$dir/sources"
build=$(sh "$src/config.guess")
mkdir -p "$work/env"
cd "$work/env"
eval "$(bramble_tool)"

cd "$work/gmp-$gmp_version"
./configure --host=$PORT_HOST --build="$build" --prefix="$deps" --disable-shared --enable-static --disable-assembly \
    CC_FOR_BUILD=/usr/bin/cc >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
make -j8 >make.log 2>&1 && make install >>make.log 2>&1 || { tail -40 make.log; exit 1; }

cd "$work/mpfr-$mpfr_version"
./configure --host=$PORT_HOST --build="$build" --prefix="$deps" --disable-shared --enable-static --with-gmp="$deps" \
    >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
make -j8 >make.log 2>&1 && make install >>make.log 2>&1 || { tail -40 make.log; exit 1; }

sed -i.orig 's/^bool startup_with_shell = true;/bool startup_with_shell = false;/' "$src/gdbsupport/common-inferior.cc"
sed -i.orig 's|^      warning (_("opening /proc/|      if (errno != ENOENT \&\& errno != EACCES) warning (_("opening /proc/|' "$src/gdb/linux-nat.c"
sed -i.orig -e 's|^      warning (_("Could not open %s."), pathname);$|      if (errno != ENOENT) warning (_("Could not open %s."), pathname);|' -e 's|^    warning (_("/proc is not accessible."));$|    return;|' "$src/gdb/nat/linux-procfs.c"
sed -i.orig 's|^  if (!pex_run_in_environment (child, flags,$|  if (false \&\& !pex_run_in_environment (child, flags,|' "$src/gdb/charset.c"
grep -q '^bool startup_with_shell = false;' "$src/gdbsupport/common-inferior.cc" || { echo "!! could not turn off startup-with-shell" >&2; exit 1; }
[ "$(grep -c 'if (errno != ENOENT && errno != EACCES) warning (_("opening /proc/' "$src/gdb/linux-nat.c")" = 2 ] || { echo "!! could not quiet the /proc/PID/mem warnings" >&2; exit 1; }
grep -q 'if (errno != ENOENT) warning (_("Could not open %s."), pathname);' "$src/gdb/nat/linux-procfs.c" && ! grep -q '/proc is not accessible' "$src/gdb/nat/linux-procfs.c" || { echo "!! could not quiet the /proc warnings" >&2; exit 1; }
grep -q '^  if (false && !pex_run_in_environment (child, flags,$' "$src/gdb/charset.c" || { echo "!! could not stop gdb running iconv -l" >&2; exit 1; }

mkdir -p "$obj"
cd "$obj"
"$src/configure" --host=$PORT_HOST --target=$PORT_HOST --build="$build" --prefix=/usr \
    --disable-nls --disable-werror --disable-sim --disable-gdbserver --disable-inprocess-agent --disable-tui \
    --disable-ld --disable-gas --disable-binutils --disable-gold --disable-gprofng --disable-libctf --disable-source-highlight \
    --without-python --without-guile --without-expat --without-lzma --without-zstd --without-debuginfod --without-babeltrace \
    --without-intel-pt --without-xxhash --without-libunwind-ia64 --with-system-zlib=no \
    --with-gmp="$deps" --with-mpfr="$deps" --with-curses \
    CC_FOR_BUILD=/usr/bin/cc CXX_FOR_BUILD=/usr/bin/c++ \
    CFLAGS="-g -O2 -D__STDC_ISO_10646__=201206L -I$curses/include" CXXFLAGS="-g -O2 -D__STDC_ISO_10646__=201206L -I$curses/include" LDFLAGS="$(bramble_program_ldflags "-Wl,--strip-all -L$curses/lib")" \
    >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
make -j12 all-gdb >make.log 2>&1 || { grep -n "error" make.log | head -20; tail -40 make.log; exit 1; }
file gdb/gdb | grep -q "$PORT_FILE_ARCH" || { echo "!! gdb is not an $PORT_ARCH binary" >&2; exit 1; }
pack_gdb
echo "$stamp" > "$work/gdb.built"
