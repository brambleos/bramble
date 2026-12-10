set -eu
T=aarch64-linux-musl
V=16.2.0
J=$(nproc)
O=/work/out
S=/src
apk add --no-cache build-base bash perl m4 xz tar file curl > /dev/null
mkdir -p "$S"
cd "$S"
for f in musl-1.2.6.tar.gz binutils-2.47.tar.xz gcc-$V.tar.xz; do
    d=${f%.tar.*}
    [ -d "$d" ] || tar xf "/work/dl/$f"
done
if [ ! -f "$S/musl-shared.done" ]; then
    rm -rf "$S/b-musl" "$S/musl-shared-root"
    mkdir "$S/b-musl" && cd "$S/b-musl"
    ../musl-1.2.6/configure --prefix=/usr --syslibdir=/lib CFLAGS=-O2 > /work/musl.log
    make -j"$J" >> /work/musl.log 2>&1
    make install DESTDIR="$S/musl-shared-root" >> /work/musl.log 2>&1
    touch "$S/musl-shared.done"
fi
if [ ! -f "$S/binutils.done" ]; then
    rm -rf "$S/b-bin" "$S/bin-root"
    mkdir "$S/b-bin" && cd "$S/b-bin"
    ../binutils-2.47/configure --prefix=/usr --build=$T --host=$T --target=$T --disable-nls --disable-werror \
        --disable-gprofng --disable-gdb --disable-gdbserver --disable-sim --disable-shared --enable-static \
        --disable-plugins --enable-deterministic-archives --without-zstd --without-debuginfod --without-msgpack \
        CFLAGS=-O2 CXXFLAGS=-O2 LDFLAGS=-static-pie > /work/binutils.log
    make -j"$J" >> /work/binutils.log 2>&1
    make install-strip DESTDIR="$S/bin-root" >> /work/binutils.log 2>&1
    touch "$S/binutils.done"
fi
if [ ! -f "$S/gcc.done" ]; then
    rm -rf "$S/b-gcc"
    cd "$S/gcc-$V"
    [ -d gmp ] || ./contrib/download_prerequisites --no-isl > /work/prereq.log 2>&1
    mkdir "$S/b-gcc" && cd "$S/b-gcc"
    ../gcc-$V/configure --prefix=/usr --build=$T --host=$T --target=$T --enable-languages=c,c++ \
        --disable-bootstrap --disable-nls --disable-multilib --disable-shared --disable-lto --disable-plugin \
        --disable-libsanitizer --disable-libssp --disable-libquadmath --disable-libvtv --disable-libgomp \
        --disable-libitm --without-static-standard-libraries --enable-host-pie --enable-default-pie \
        --enable-threads=posix --enable-tls --without-isl --without-zstd \
        --with-as=/usr/bin/as --with-ld=/usr/bin/ld --with-native-system-header-dir=/usr/include \
        --with-arch=armv8-a --with-specs='%{!shared:%{!static-pie:%<static -static-pie}}' \
        CFLAGS=-O2 CXXFLAGS=-O2 LDFLAGS=-static-pie > /work/gcc.log
    make -j"$J" >> /work/gcc.log 2>&1
    touch "$S/gcc.done"
fi
rm -rf "$S/gcc-root"
cd "$S/b-gcc"
make install-strip DESTDIR="$S/gcc-root" > /work/gcc-install.log 2>&1
rm -rf "$O"
mkdir -p "$O/usr/bin" "$O/lib"
cp -R "$S/musl-shared-root/usr/." "$O/usr/"
"$S/bin-root/usr/bin/strip" "$O/usr/lib/libc.so"
cp "$O/usr/lib/libc.so" "$O/lib/ld-musl-aarch64.so.1"
for p in addr2line ar as c++filt ld nm objcopy objdump ranlib readelf size strings strip; do
    cp "$S/bin-root/usr/bin/$p" "$O/usr/bin/$p"
done
cd "$S/gcc-root/usr"
rm -rf share bin/$T-* bin/gcov-dump bin/gcov-tool bin/lto-dump lib/*.la lib64/*.la lib64/*.py \
    libexec/gcc/$T/$V/install-tools libexec/gcc/$T/$V/g++-mapper-server libexec/gcc/$T/$V/lto-wrapper \
    lib/gcc/$T/$V/install-tools lib/gcc/$T/$V/plugin
cp -R . "$O/usr/"
"$O/usr/bin/gcc" -dumpspecs > "$O/usr/lib/gcc/$T/$V/specs"
printf '*self_spec:\n+ %%{dynamic:%%<static-pie} %%<dynamic\n\n' >> "$O/usr/lib/gcc/$T/$V/specs"
cd "$O/usr/bin"
rm -f c++ && ln -s g++ c++ && ln -s gcc cc
cd "$O"
find . -type f | sort > /work/files.txt
du -sh "$O/usr" > /work/size.txt
file usr/bin/* usr/libexec/gcc/$T/$V/* | sed 's/, BuildID[^,]*//' > /work/kinds.txt
