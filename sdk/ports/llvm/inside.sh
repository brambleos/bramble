set -eu
J=$(nproc)
S=/src
P=llvm-project-$V.src
B=$S/b-llvm-$V-minsize
O=/work
apk add --no-cache cmake samurai python3 xz tar file patch > /dev/null
ln -sf /bramble/usr/bin/as /usr/bin/as
ln -sf /bramble/usr/bin/ld /usr/bin/ld
cd "$S"
if [ ! -f "$S/$P.unpacked" ]; then
    rm -rf "$S/$P"
    tar xf "/dist/$P.tar.xz" "$P/llvm" "$P/cmake" "$P/third-party" "$P/LICENSE.TXT"
    touch "$S/$P.unpacked"
fi
tar xf "/dist/$P.tar.xz" "$P/llvm/lib/Support/Unix/DynamicLibrary.inc"
(cd "$P" && patch -p1 < /port/static.patch > /dev/null) || { echo "!! static.patch does not apply to LLVM $V"; exit 1; }
if [ ! -f "$B/build.ninja" ]; then
    rm -rf "$B"
    cmake -G Ninja -S "$S/$P/llvm" -B "$B" \
        -DCMAKE_BUILD_TYPE=MinSizeRel -DCMAKE_INSTALL_PREFIX=/usr \
        -DCMAKE_C_COMPILER=/bramble/usr/bin/gcc -DCMAKE_CXX_COMPILER=/bramble/usr/bin/g++ \
        -DCMAKE_AR=/bramble/usr/bin/ar -DCMAKE_RANLIB=/bramble/usr/bin/ranlib -DCMAKE_SYSROOT=/bramble \
        -DCMAKE_C_FLAGS="-g0" -DCMAKE_CXX_FLAGS="-g0" \
        -DLLVM_HOST_TRIPLE=aarch64-unknown-linux-musl -DLLVM_DEFAULT_TARGET_TRIPLE=aarch64-unknown-linux-musl \
        -DLLVM_TARGETS_TO_BUILD=AArch64 -DLLVM_ENABLE_PROJECTS= -DLLVM_ENABLE_RUNTIMES= \
        -DLLVM_ENABLE_RTTI=ON -DLLVM_ENABLE_EH=OFF -DLLVM_ENABLE_ASSERTIONS=OFF -DLLVM_ENABLE_PIC=ON \
        -DLLVM_ENABLE_THREADS=ON -DLLVM_ENABLE_BACKTRACES=OFF -DLLVM_ENABLE_CRASH_OVERRIDES=OFF \
        -DLLVM_ENABLE_ZLIB=OFF -DLLVM_ENABLE_ZSTD=OFF -DLLVM_ENABLE_LIBXML2=OFF -DLLVM_ENABLE_LIBEDIT=OFF \
        -DLLVM_ENABLE_LIBPFM=OFF -DLLVM_ENABLE_CURL=OFF -DLLVM_ENABLE_HTTPLIB=OFF -DLLVM_ENABLE_FFI=OFF \
        -DLLVM_ENABLE_BINDINGS=OFF -DLLVM_ENABLE_OCAMLDOC=OFF -DLLVM_ENABLE_TELEMETRY=OFF \
        -DLLVM_BUILD_LLVM_DYLIB=OFF -DLLVM_LINK_LLVM_DYLIB=OFF -DBUILD_SHARED_LIBS=OFF \
        -DLLVM_BUILD_TOOLS=OFF -DLLVM_BUILD_UTILS=OFF -DLLVM_INCLUDE_TESTS=OFF -DLLVM_INCLUDE_EXAMPLES=OFF \
        -DLLVM_INCLUDE_BENCHMARKS=OFF -DLLVM_INCLUDE_DOCS=OFF \
        > "$O/configure.log" 2>&1 || { tail -40 "$O/configure.log"; exit 1; }
fi
ninja -C "$B" -j"$J" llvm-config > "$O/build.log" 2>&1
mods="bitwriter engine mcdisassembler core executionengine scalaropts transformutils instcombine native mcjit coroutines lto bitreader"
names=
for i in 1 2 3; do
    if names=$("$B/bin/llvm-config" --link-static --libnames $mods 2>"$O/missing.txt"); then
        break
    fi
    want=$(sed -n 's|.*missing: .*/lib\(LLVM[A-Za-z0-9_]*\)\.a$|\1|p' "$O/missing.txt")
    [ -n "$want" ] || { cat "$O/missing.txt"; exit 1; }
    ninja -C "$B" -j"$J" $want >> "$O/build.log" 2>&1
    names=
done
[ -n "$names" ] || { echo "!! llvm-config still misses libraries" >&2; cat "$O/missing.txt" >&2; exit 1; }
rm -f "$O/missing.txt"
libs=$(echo "$names" | sed 's/lib\(LLVM[A-Za-z0-9_]*\)\.a/\1/g')
ninja -C "$B" -j"$J" llvm-headers >> "$O/build.log" 2>&1
rm -rf "$O/usr"
DESTDIR="$O" cmake --install "$B" --component llvm-headers >> "$O/build.log" 2>&1
mkdir -p "$O/usr/lib" "$O/usr/share" "$O/probe/bin" "$O/probe/lib"
for l in $libs; do
    cp "$B/lib/lib$l.a" "$O/usr/lib/"
    ln -sf "$O/usr/lib/lib$l.a" "$O/probe/lib/lib$l.a"
done
cp "$B/bin/llvm-config" "$O/probe/bin/llvm-config"
ln -sf "$O/usr/include" "$O/probe/include"
q="$O/probe/bin/llvm-config"
{
    echo "version=$("$q" --version)"
    echo "components=$("$q" --components)"
    echo "targets-built=$("$q" --targets-built)"
    echo "host-target=$("$q" --host-target)"
    echo "has-rtti=$("$q" --has-rtti)"
    echo "assertion-mode=$("$q" --assertion-mode)"
    echo "build-mode=$("$q" --build-mode)"
    echo "shared-mode=$("$q" --shared-mode $mods)"
    echo "cppflags=$("$q" --cppflags)"
    echo "cflags=$("$q" --cflags)"
    echo "cxxflags=$("$q" --cxxflags)"
    echo "ldflags=$("$q" --ldflags)"
    echo "system-libs=$("$q" --link-static --system-libs $mods)"
    echo "libs=$("$q" --link-static --libs $mods)"
    echo "libnames=$("$q" --link-static --libnames $mods)"
    echo "libfiles=$("$q" --link-static --libfiles $mods)"
} | sed "s|$O/probe|@PREFIX@|g" > "$O/usr/share/llvm-config.txt"
rm -rf "$O/probe"
cp "$S/$P/LICENSE.TXT" "$O/LICENSE.TXT"
du -sh "$O/usr/lib" | cut -f1 > "$O/size.txt"
du -sh "$O/usr/include" | cut -f1 > "$O/include-size.txt"
ls "$O/usr/lib" | wc -l > "$O/count.txt"
file "$O/usr/lib/libLLVMCore.a" > "$O/kind.txt"
