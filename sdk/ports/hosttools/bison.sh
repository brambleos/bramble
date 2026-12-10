bison_version=3.8.2
bison_sha256=9bba0214ccf7f1079c5d59210045227bcf619519840ebfa80cd3849cff5a5bf2

bramble_bison_tool() {
    if [ ! -x "$work/bison-host/bin/bison" ]; then
        bramble_fetch "$work" "bison-$bison_version.tar.xz" "$bison_sha256" \
            "https://ftp.gnu.org/gnu/bison/bison-$bison_version.tar.xz"
        ( cd "$work/bison-$bison_version" && env -u CC -u CXX -u CFLAGS -u CXXFLAGS -u LDFLAGS -u CPPFLAGS \
            ./configure --prefix="$work/bison-host" --disable-nls >configure.log 2>&1 && make -j4 >make.log 2>&1 \
            && make install >>make.log 2>&1 ) || { tail -20 "$work/bison-$bison_version/make.log" 2>/dev/null; exit 1; }
    fi
    PATH=$work/bison-host/bin:$PATH
    export PATH
}
