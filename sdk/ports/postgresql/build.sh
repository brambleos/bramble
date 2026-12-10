#!/bin/sh
set -eu
version=18.7
sha256=441dfae4280cae3e0425e5f876f80559fb0731c140f1aae22b3e5a54d0411bfd
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
libs=$(bramble_abs "$5")
lib_stamp=$(cat "$0" "$dir/bramble.patch" "$dir/builtin.c" "$dir/../lib.sh" | shasum -a 256 | cut -c1-64)
if [ -f "$work/postgresql.lib-built" ] && [ "$(cat "$work/postgresql.lib-built")" = "$lib_stamp" ] && [ -f "$out/postgresql.pkg" ] && [ -f "$out/postgresql-client.pkg" ]; then
    exit 0
fi
rm -f "$work/postgresql.lib-built"
for f in libcrypto.a libssl.a libz.a; do
    [ -f "$libs/usr/lib/$f" ] || { echo "!! postgresql links $f; run make libs first" >&2; exit 1; }
done
src=$work/postgresql-$version
zic=$work/pg-host-$version/zic
rm -rf "$src"
bramble_fetch "$work" "postgresql-$version.tar.bz2" "$sha256" \
    "https://ftp.postgresql.org/pub/source/v$version/postgresql-$version.tar.bz2"

if [ ! -x "$zic" ]; then
    rm -rf "$work/pg-host-src" "$work/pg-host-$version"
    mkdir -p "$work/pg-host-src" "$work/pg-host-$version"
    tar -xjf "$work/dist/$sha256/postgresql-$version.tar.bz2" -C "$work/pg-host-src"
    (
        cd "$work/pg-host-src/postgresql-$version"
        env -u CC -u CFLAGS -u CPPFLAGS -u LDFLAGS ./configure --without-icu --without-readline --without-zlib --without-openssl
        make -C src/timezone zic
    ) >"$work/pg-host.log" 2>&1 || { tail -40 "$work/pg-host.log"; exit 1; }
    cp "$work/pg-host-src/postgresql-$version/src/timezone/zic" "$zic"
    rm -rf "$work/pg-host-src"
fi

mkdir -p "$work/env"
cd "$work/env"
eval "$("$tool" env)"
mkdir -p "$work/pgcc"
cat > "$work/pgcc/cc" <<WRAP
#!/bin/sh
link=1
for a in "\$@"; do
    case "\$a" in
        -shared) exec zig cc -target aarch64-linux-musl -fPIC "\$@" ;;
        -c|-S|-E|-M|-MM) link= ;;
    esac
done
[ -z "\$link" ] || exec "$CC" -static "\$@"
exec "$CC" "\$@"
WRAP
chmod 755 "$work/pgcc/cc"
PATH=$work/pgcc:$PATH
PKG_CONFIG_LIBDIR=$libs/usr/lib/pkgconfig
PKG_CONFIG_PATH=
export PKG_CONFIG_LIBDIR PKG_CONFIG_PATH
export PATH
cd "$src"
patch -p1 < "$dir/bramble.patch" >/dev/null
without=
for a in icu readline llvm perl python tcl zstd lz4 libxml libxslt gssapi ldap pam selinux systemd bonjour libcurl liburing libnuma; do
    without="$without --without-$a"
done
./configure --host=aarch64-linux-musl --build="$(sh config/config.guess)" --prefix=/usr --sysconfdir=/etc \
    --with-openssl --with-zlib $without --disable-nls --disable-rpath \
    --with-includes="$libs/usr/include" --with-libraries="$libs/usr/lib" \
    ac_cv_have_decl_preadv=no ac_cv_have_decl_pwritev=no CC=cc AR="$AR" RANLIB="$RANLIB" CFLAGS="-O2 -g0 -DBRAMBLE -DWAIT_USE_SELF_PIPE" CPPFLAGS= LDFLAGS= \
    >configure.log 2>&1 || { tail -40 configure.log; exit 1; }
sed -i.orig 's|^#define CONFIGURE_ARGS .*|#define CONFIGURE_ARGS " '"'"'--prefix=/usr'"'"' '"'"'--with-openssl'"'"' '"'"'--with-zlib'"'"'"|' src/include/pg_config.h
sed -i.orig -e 's|-DVAL_CC="\\"$(CC)\\""|-DVAL_CC="\\"cc\\""|' \
    -e 's|"\\"$(\([A-Z_]*\))\\""|"\\"$(filter-out -I/% -L/%,$(\1))\\""|' src/common/Makefile
sed -i.orig '/USE_PRIVATE_ENCODING_FUNCS/d' src/common/Makefile
sed -i.orig 's/-DUSE_PRIVATE_ENCODING_FUNCS //' src/bin/initdb/Makefile
grep -q 'filter-out -I/%' src/common/Makefile || { echo "!! src/common/Makefile did not take the Bramble change" >&2; exit 1; }
sed -i.orig 's/-e __tsan_func_exit/-e __tsan_func_exit -e atexit -e pthread_exit/' src/interfaces/libpq/Makefile
make -C src/backend generated-headers >make.log 2>&1 || { tail -40 make.log; exit 1; }
make -C src/pl/plpgsql/src COPT="-DPg_magic_func=plpgsql_Pg_magic_func -D_PG_init=plpgsql__PG_init" >>make.log 2>&1 || { tail -40 make.log; exit 1; }
make -C src/backend/snowball COPT="-DPg_magic_func=dict_snowball_Pg_magic_func" >>make.log 2>&1 || { tail -40 make.log; exit 1; }
cc -O2 -g0 -c "$dir/builtin.c" -o src/backend/bramble_builtin.o
extra="$src/src/backend/bramble_builtin.o $(ls "$src"/src/pl/plpgsql/src/*.o "$src"/src/backend/snowball/*.o | tr '\n' ' ')"
be=$(sed -n 's/^LDFLAGS_EX_BE = //p' src/Makefile.global)
make -j8 LDFLAGS_EX_BE="$be $extra" >>make.log 2>&1 || { tail -40 make.log; exit 1; }
rm -rf "$work/pg-install"
make install DESTDIR="$work/pg-install" ZIC="$zic" LDFLAGS_EX_BE="$be $extra" >install.log 2>&1 || { tail -40 install.log; exit 1; }
inst=$work/pg-install

strip_tool=$(ls "$("$HOME/.cargo/bin/rustc" --print sysroot)"/lib/rustlib/*/bin/llvm-strip | head -1)
program() {
    file -b "$inst/usr/bin/$1" | grep -q "ARM aarch64.*static" || { echo "!! $1 is not a static aarch64 program" >&2; exit 1; }
    "$strip_tool" --strip-all -o "$work/strip.tmp" "$inst/usr/bin/$1"
    mkdir -p "$2/usr/bin"
    "$pack" "$work/strip.tmp" "$2/usr/bin/$1" --name "$(echo "$1" | tr _ -)" --version "$version" --permissions home,drives,network,shell --launchpad no --stack 8M >/dev/null
    chmod 755 "$2/usr/bin/$1"
    rm -f "$work/strip.tmp"
}
server=$work/stage/postgresql
client=$work/stage/postgresql-client
rm -rf "$server" "$client"
for p in postgres initdb pg_ctl; do
    program "$p" "$server"
done
for p in psql pg_dump; do
    program "$p" "$client"
done
mkdir -p "$server/usr/share" "$client/usr/lib/pkgconfig" "$client/usr/include/libpq"
cp -R "$inst/usr/share/postgresql" "$server/usr/share/"
rm -rf "$server/usr/share/postgresql/extension"
mkdir -p "$server/usr/share/postgresql/extension"
cp "$inst"/usr/share/postgresql/extension/plpgsql* "$server/usr/share/postgresql/extension/"
mkdir -p "$server/usr/lib/postgresql"
echo "plpgsql and dict_snowball are linked into postgres; Bramble cannot load other modules." > "$server/usr/lib/postgresql/README"
cp "$inst/usr/lib/libpq.a" "$inst/usr/lib/libpgcommon.a" "$inst/usr/lib/libpgport.a" "$client/usr/lib/"
sed -e "s|^prefix=.*|prefix=/usr|" -e "s| -L/[^ ]*||g" "$inst/usr/lib/pkgconfig/libpq.pc" > "$client/usr/lib/pkgconfig/libpq.pc"
for h in libpq-fe.h libpq-events.h postgres_ext.h pg_config_ext.h; do
    [ ! -f "$inst/usr/include/$h" ] || cp "$inst/usr/include/$h" "$client/usr/include/"
done
cp "$inst/usr/include/libpq/libpq-fs.h" "$client/usr/include/libpq/"
for s in "$server" "$client"; do
    if grep -rlF "$HOME" "$s" >/dev/null 2>&1; then
        echo "!! build paths leaked into $(grep -rlF "$HOME" "$s" | head -3)" >&2
        exit 1
    fi
    mkdir -p "$s/usr/share/licenses/$(basename "$s")"
    cp COPYRIGHT "$s/usr/share/licenses/$(basename "$s")/"
done
"$pack" --kind files "$client" "$out/postgresql-client.pkg" --name postgresql-client --version "$version"
"$pack" --kind files "$server" "$out/postgresql.pkg" --name postgresql --version "$version" --depends postgresql-client
echo "$version" > "$out/postgresql-client.version"
echo "$version" > "$out/postgresql.version"
echo "$lib_stamp" > "$work/postgresql.lib-built"
