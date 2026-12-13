meson_version=1.12.1
meson_sha256=ab0a6ca09f8ef70c564c8241fb5a23957886a0b53fb58412b5e07eaf07dba743
ninja_version=1.13.2
ninja_sha256=974d6b2f4eeefa25625d34da3cb36bdcebe7fbce40f4c16ac0835fd1c0cbae17

bramble_meson_tools() {
    if [ ! -f "$work/meson-$meson_version/meson.py" ]; then
        bramble_fetch "$work" "meson-$meson_version.tar.gz" "$meson_sha256" \
            "https://github.com/mesonbuild/meson/releases/download/$meson_version/meson-$meson_version.tar.gz"
    fi
    if [ ! -x "$work/ninja-$ninja_version/ninja" ]; then
        bramble_fetch "$work" "ninja-$ninja_version.tar.gz" "$ninja_sha256" \
            "https://github.com/ninja-build/ninja/archive/refs/tags/v$ninja_version.tar.gz"
        ( cd "$work/ninja-$ninja_version" && env -u CC -u CXX -u CFLAGS -u CXXFLAGS -u LDFLAGS -u CPPFLAGS \
            CXX=/usr/bin/c++ python3 configure.py --bootstrap >bootstrap.log 2>&1 ) || { tail -20 "$work/ninja-$ninja_version/bootstrap.log"; exit 1; }
    fi
    MESON="python3 $work/meson-$meson_version/meson.py"
    NINJA=$work/ninja-$ninja_version/ninja
    export NINJA
}

bramble_lib_meson() {
    cat > cross.txt <<CROSS
[binaries]
c = '$CC'
cpp = '${CXX:-c++}'
ar = '$AR'
pkg-config = 'pkg-config'

[properties]
sys_root = '$root'
pkg_config_libdir = '$root/usr/lib/pkgconfig'

[host_machine]
system = 'linux'
cpu_family = '$PORT_CPU_FAMILY'
cpu = '$PORT_CPU_MODEL'
endian = 'little'
CROSS
    $MESON setup build-bramble --cross-file cross.txt --prefix=/usr --libdir=lib --buildtype=release \
        --default-library=static -Db_staticpic=true "$@" >configure.log 2>&1 || { tail -40 configure.log; exit 1; }
    "$NINJA" -C build-bramble -j4 >make.log 2>&1 || { tail -40 make.log; exit 1; }
    DESTDIR="$stage" $MESON install -C build-bramble --no-rebuild >>make.log 2>&1 || { tail -20 make.log; exit 1; }
}
