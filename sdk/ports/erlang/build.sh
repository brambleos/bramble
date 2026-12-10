#!/bin/sh
set -eu
version=28.5.0.10
sha256=b90f92a1be8a55b0c8ce02080ca76350214513817ee9f83e20a5a4c7f03bfe39
curses_version=6.6
apps="kernel stdlib compiler sasl crypto asn1 public_key ssl inets runtime_tools tools syntax_tools parsetools eunit erts"
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
libs=$(bramble_abs "$5")
lib_stamp=$(cat "$0" "$dir/erl.c" "$dir/../lib.sh" | shasum -a 256 | cut -c1-64)
if [ -f "$work/erlang.lib-built" ] && [ "$(cat "$work/erlang.lib-built")" = "$lib_stamp" ] && [ -f "$out/erlang.pkg" ] && [ -x "$work/otp-host-$version/bin/erl" ]; then
    exit 0
fi
rm -f "$work/erlang.lib-built"
[ -f "$libs/usr/lib/libcrypto.a" ] || { echo "!! erlang links the openssl library; run make libs first" >&2; exit 1; }
sh "$dir/../ncurses/build.sh" "$work" "$tool"
curses=$work/ncursesw-$curses_version
src=$work/otp_src_$version
host=$work/otp-host-$version
rm -rf "$src"
bramble_fetch "$work" "otp_src_$version.tar.gz" "$sha256" \
    "https://github.com/erlang/otp/releases/download/OTP-$version/otp_src_$version.tar.gz"

if [ "$(cat "$host/.built" 2>/dev/null)" != "$version" ]; then
    rm -rf "$host" "$work/otp-host-src"
    mkdir -p "$work/otp-host-src"
    tar -xzf "$work/dist/$sha256/otp_src_$version.tar.gz" -C "$work/otp-host-src"
    (
        cd "$work/otp-host-src/otp_src_$version"
        export ERL_TOP=$PWD
        env -u CC -u CXX -u AR -u RANLIB -u CFLAGS -u CPPFLAGS -u LDFLAGS ./configure --prefix="$host" \
            --without-javac --without-wx --without-odbc --without-ssl --without-observer --without-debugger --without-et \
            --without-megaco --without-jinterface --without-common_test --without-diameter --without-snmp --without-mnesia \
            --without-reltool --without-eldap --without-ftp --without-tftp
        make -j8
        make install
    ) >"$work/otp-host.log" 2>&1 || { tail -40 "$work/otp-host.log"; exit 1; }
    rm -rf "$work/otp-host-src"
    echo "$version" > "$host/.built"
fi
[ "$("$host/bin/erl" -noshell -eval 'io:put_chars(erlang:system_info(otp_release)), halt().')" = "${version%%.*}" ] \
    || { echo "!! the bootstrap Erlang in $host does not run" >&2; exit 1; }

mkdir -p "$work/env"
cd "$work/env"
eval "$("$tool" env)"
bramble_lib_start erlang "$version"
mkdir -p "$work/cc"
cat > "$work/cc/cc" <<WRAP
#!/bin/sh
dep=
for a in "\$@"; do
    case "\$a" in
        -shared) exec zig cc -target aarch64-linux-musl -fPIC "\$@" ;;
        -M|-MM) dep=1 ;;
    esac
done
[ -n "\$dep" ] || exec "$CC" "\$@"
flags=
files=
for a in "\$@"; do
    case "\$a" in
        -pie) ;;
        -M) flags="\$flags -MM" ;;
        *.c) files="\$files \$a" ;;
        *) flags="\$flags '\$(printf %s "\$a" | sed "s/'/'\\\\\\\\''/g")'" ;;
    esac
done
for f in \$files; do
    eval "zig cc -target aarch64-linux-musl \$flags \"\\\$f\"" || exit 1
done
WRAP
chmod 755 "$work/cc/cc"
CC=$work/cc/cc
PATH=$host/bin:$PATH
export CC PATH
cd "$src"
export ERL_TOP=$src
sed -i.orig 's/!defined(ADDRESS_SANITIZER))/!defined(ADDRESS_SANITIZER) \&\& !defined(BRAMBLE))/' erts/emulator/sys/common/erl_mmap.h
grep -q 'defined(BRAMBLE)' erts/emulator/sys/common/erl_mmap.h || { echo "!! erl_mmap.h did not take the Bramble patch" >&2; exit 1; }
sed -i.orig 's|^    \$value =~ s/"/\\\\"/g;|    $value =~ s{-[IL]/\\S+}{}g;\n&|' erts/emulator/utils/make_compiler_flags
grep -q 'IL' erts/emulator/utils/make_compiler_flags || { echo "!! make_compiler_flags did not take the Bramble patch" >&2; exit 1; }
without=
for a in wx odbc javac observer debugger et megaco jinterface diameter snmp eldap ftp tftp mnesia reltool common_test dialyzer edoc os_mon xmerl ssh; do
    without="$without --without-$a"
done
./configure --host=aarch64-unknown-linux-musl --build="$(sh make/autoconf/config.guess)" --prefix=/usr \
    --disable-jit --enable-static-nifs --enable-static-drivers --enable-builtin-zlib --disable-sctp \
    --disable-dynamic-ssl-lib --with-ssl="$libs/usr" --with-termcap $without erl_xcomp_sysroot="$libs" \
    CFLAGS="-O2 -g0 -DBRAMBLE" CPPFLAGS="-I$curses/include" LDFLAGS="-L$curses/lib" LIBS="$libs/usr/lib/libcrypto.a" \
    >configure.log 2>&1 || { tail -40 configure.log; exit 1; }
grep -q "static crypto library in" configure.log || { echo "!! crypto is not linked with the static openssl" >&2; exit 1; }
make -j8 >make.log 2>&1 || { tail -40 make.log; exit 1; }
rm -rf "$work/install"
make install DESTDIR="$work/install" >install.log 2>&1 || { tail -20 install.log; exit 1; }

root=$work/install/usr/lib/erlang
erts=$(cd "$root" && ls -d erts-* | head -1)
mkdir -p "$stage/usr/lib/erlang/bin" "$stage/usr/lib/erlang/lib"
cp -R "$root/releases" "$stage/usr/lib/erlang/"
rm -f "$stage/usr/lib/erlang/releases/RELEASES.src"
for f in start.boot start_clean.boot start_sasl.boot no_dot_erlang.boot; do
    cp "$root/bin/$f" "$stage/usr/lib/erlang/bin/"
done
for a in $apps; do
    d=$(cd "$root/lib" && ls -d "$a"-[0-9]* | head -1)
    [ -n "$d" ] && [ -d "$root/lib/$d/ebin" ] || { echo "!! $a was not built" >&2; exit 1; }
    mkdir -p "$stage/usr/lib/erlang/lib/$d"
    for sub in ebin include priv; do
        [ ! -d "$root/lib/$d/$sub" ] || cp -R "$root/lib/$d/$sub" "$stage/usr/lib/erlang/lib/$d/"
    done
done
find "$stage/usr/lib/erlang/lib" \( -name '*.so' -o -name '*.a' -o -name '*.css' \) -exec rm -f {} +
find "$stage" -type d -empty -delete
"$host/bin/erl" -noshell -eval '
    [Lib] = init:get_plain_arguments(),
    Fs = filelib:wildcard(Lib ++ "/*/ebin/*.beam"),
    [{ok, _} = beam_lib:strip(F, ["Attr"]) || F <- Fs],
    io:format("stripped ~b modules~n", [length(Fs)]),
    halt().' -extra "$stage/usr/lib/erlang/lib"

strip_tool=$(ls "$("$HOME/.cargo/bin/rustc" --print sysroot)"/lib/rustlib/*/bin/llvm-strip | head -1)
program() {
    file -b "$1" | grep -q "ARM aarch64.*static" || { echo "!! $1 is not a static aarch64 program" >&2; exit 1; }
    "$strip_tool" --strip-all -o "$work/strip.tmp" "$1"
    mkdir -p "$(dirname "$2")"
    "$pack" "$work/strip.tmp" "$2" --name "$3" --version "$version" --permissions home,drives,network,shell --launchpad no --stack 8M >/dev/null
    chmod 755 "$2"
    rm -f "$work/strip.tmp"
}
for p in beam.smp:beam erlexec:erlexec erl_child_setup:erl-child-setup inet_gethost:inet-gethost epmd:epmd; do
    program "$root/$erts/bin/${p%%:*}" "$stage/usr/lib/erlang/$erts/bin/${p%%:*}" "${p##*:}"
done
program "$root/$erts/bin/erlc" "$stage/usr/bin/erlc" erlc
program "$root/$erts/bin/escript" "$stage/usr/bin/escript" escript
zig cc -target aarch64-linux-musl -fPIE -pie -O2 -DERTS="\"${erts#erts-}\"" -o "$work/erl" "$dir/erl.c"
program "$work/erl" "$stage/usr/bin/erl" erl
cp "$stage/usr/bin/erl" "$stage/usr/lib/erlang/bin/erl"
grep -rlF "$work" "$stage" >/dev/null 2>&1 && { echo "!! build paths leaked into the erlang tree: $(grep -rlF "$work" "$stage" | head -3)" >&2; exit 1; }
mkdir -p "$stage/usr/share/licenses/erlang"
cp LICENSE.txt "$stage/usr/share/licenses/erlang/"
"$pack" --kind files "$stage" "$out/erlang.pkg" --name erlang --version "$version"
echo "$version" > "$out/erlang.version"
echo "$lib_stamp" > "$work/erlang.lib-built"
