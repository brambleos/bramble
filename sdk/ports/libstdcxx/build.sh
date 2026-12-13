#!/bin/sh
set -eu
version=16.2.0
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_stamp libstdcxx "$dir/../gcc/sources"
rm -f "$work"/*.browser-built
while read -r sum file url; do
    case $file in
        gcc-*|binutils-*) bramble_browser_get "$file" "$sum" "$url" ;;
    esac
done < "$dir/../gcc/sources"
bramble_browser_run <<'IN'
log apk add --no-cache build-base gmp-dev mpfr-dev mpc1-dev perl xz tar file
T=aarch64-linux-musl
rm -rf "$SYS" "$BT" "$ST"
mkdir -p "$SYS/usr/include" "$SYS/usr/lib" "$SYS/lib" "$BT"
for e in /bramble/usr/include/*; do
    [ "$(basename "$e")" = c++ ] || cp -R "$e" "$SYS/usr/include/"
done
cp /bramble/usr/lib/*.o /bramble/usr/lib/*.a /bramble/usr/lib/libc.so "$SYS/usr/lib/"
cp /bramble/lib/ld-musl-aarch64.so.1 "$SYS/lib/"
for p in binutils-2.47 gcc-$V; do
    if [ ! -f "$SRC/$p.unpacked" ]; then
        rm -rf "$SRC/$p"
        log tar xf "$(bi_src "$p.tar.xz")" -C "$SRC"
        touch "$SRC/$p.unpacked"
    fi
done
rm -rf /v/b/binutils /v/b/gcc
mkdir -p /v/b/binutils /v/b/gcc
cd /v/b/binutils
log "$SRC/binutils-2.47/configure" --prefix="$BT" --build=$T --host=$T --target=$T --with-sysroot="$SYS" --disable-nls \
    --disable-werror --disable-gprofng --disable-gdb --disable-gdbserver --disable-sim --disable-plugins --disable-shared \
    --enable-deterministic-archives --without-zstd --without-debuginfod --without-msgpack CFLAGS=-O2 CXXFLAGS=-O2
log make -j"$J"
log make install-strip
cd /v/b/gcc
log "$SRC/gcc-$V/configure" --prefix="$BT" --build=$T --host=$T --target=$T --with-sysroot="$SYS" \
    --with-native-system-header-dir=/usr/include --with-as="$BT/bin/as" --with-ld="$BT/bin/ld" --enable-languages=c,c++ \
    --disable-bootstrap --disable-nls --disable-multilib --enable-shared --disable-lto --disable-plugin \
    --disable-libsanitizer --disable-libssp --disable-libquadmath --disable-libvtv --disable-libgomp --disable-libitm \
    --disable-libstdcxx-pch --enable-default-pie --enable-threads=posix --enable-tls --without-isl --without-zstd \
    --with-arch=armv8-a CFLAGS=-O2 CXXFLAGS=-O2
log make -j"$J"
log make install-strip
lib=$(dirname "$("$BT/bin/g++" -print-file-name=libstdc++.so.6)")
mkdir -p "$ST/usr/lib"
cp -L "$lib/libstdc++.so.6" "$lib/libgcc_s.so.1" "$ST/usr/lib/"
cp "$SRC/gcc-$V/COPYING3" "$SRC/gcc-$V/COPYING.RUNTIME" /tmp/
bi_done /tmp/COPYING3 /tmp/COPYING.RUNTIME
printf 'int main(void){return 0;}\n' > /tmp/t.c
log "$BT/bin/gcc" /tmp/t.c -o /tmp/t
file /tmp/t >> "$L"
file /tmp/t | grep -q "dynamically linked, interpreter /lib/ld-musl-aarch64.so.1" || { echo "!! the new gcc does not link dynamically against musl" >> "$L"; exit 1; }
IN
