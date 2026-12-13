set -eu
J=${J:-8}
S=/src
P=node-v$V
O=/work
apk add --no-cache python3 make file > /dev/null
ln -sf /bramble/usr/bin/as /usr/bin/as
ln -sf /bramble/usr/bin/ld /usr/bin/ld
cd "$S"
if [ ! -f "$S/$P.unpacked" ]; then
    rm -rf "$S/$P"
    tar xf "/dist/$P.tar.xz"
    touch "$S/$P.unpacked"
fi
cd "$S/$P"
sys="--sysroot=/bramble -idirafter /port/include"
CC="/bramble/usr/bin/gcc $sys"
CXX="/bramble/usr/bin/g++ $sys"
$CC -c /port/jitnote.S -o "$S/jitnote.o"
export CC CXX CC_host="$CC" CXX_host="$CXX" AR=/bramble/usr/bin/ar RANLIB=/bramble/usr/bin/ranlib
export CFLAGS="-fPIE -g0" CXXFLAGS="-fPIE -g0" LDFLAGS="-static-pie $S/jitnote.o"
if [ ! -f "$S/$P.configured" ]; then
    ./configure --prefix=/usr --dest-cpu=arm64 --dest-os=linux --with-intl=small-icu > "$O/configure.log" 2>&1 \
        || { tail -40 "$O/configure.log"; exit 1; }
    touch "$S/$P.configured"
fi
make -j"$J" > "$O/build.log" 2>&1 || { tail -60 "$O/build.log"; exit 1; }
rm -rf "$O/stage"
make install DESTDIR="$O/stage" PREFIX=/usr > "$O/install.log" 2>&1 || { tail -40 "$O/install.log"; exit 1; }
cp LICENSE "$O/LICENSE"
file "$O/stage/usr/bin/node" > "$O/kind.txt"
ls -l "$O/stage/usr/bin/node" > "$O/size.txt"
