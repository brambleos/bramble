bramble_lib_stamp() {
    lib_stamp=$(cat "$0" "$dir/../lib.sh" | shasum -a 256 | cut -c1-64)
    if [ -f "$work/$1.lib-built" ] && [ "$(cat "$work/$1.lib-built")" = "$lib_stamp" ] && [ -f "$out/$1.pkg" ] && [ -d "$work/stage/$1/usr" ]; then
        mkdir -p "$work/root/usr"
        cp -R "$work/stage/$1/usr/." "$work/root/usr/"
        exit 0
    fi
    rm -f "$work/$1.lib-built"
}

bramble_lib_start() {
    lib_name=$1
    lib_version=$2
    lib_depends=${3:-}
    root=$work/root
    stage=$work/stage/$lib_name
    rm -rf "$stage"
    mkdir -p "$stage" "$root/usr/include" "$root/usr/lib/pkgconfig"
    PKG_CONFIG_LIBDIR=$root/usr/lib/pkgconfig
    PKG_CONFIG_SYSROOT_DIR=$root
    PKG_CONFIG_PATH=
    CPPFLAGS="-I$root/usr/include"
    LDFLAGS="-L$root/usr/lib"
    CFLAGS="-O2 -g0 -fPIC"
    CXXFLAGS="-O2 -g0 -fPIC"
    export PKG_CONFIG_LIBDIR PKG_CONFIG_SYSROOT_DIR PKG_CONFIG_PATH CPPFLAGS LDFLAGS CFLAGS CXXFLAGS
}

bramble_lib_cmake() {
    cmake -S . -B build-bramble -G "Unix Makefiles" \
        -DCMAKE_SYSTEM_NAME=Linux -DCMAKE_SYSTEM_PROCESSOR=aarch64 \
        -DCMAKE_C_COMPILER="$CC" -DCMAKE_CXX_COMPILER="$CXX" -DCMAKE_AR="$AR" -DCMAKE_RANLIB="$RANLIB" \
        -DCMAKE_C_FLAGS="$CFLAGS" -DCMAKE_CXX_FLAGS="$CXXFLAGS" \
        -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_INSTALL_LIBDIR=lib \
        -DCMAKE_POSITION_INDEPENDENT_CODE=ON -DBUILD_SHARED_LIBS=OFF \
        -DCMAKE_FIND_ROOT_PATH="$root" -DCMAKE_FIND_ROOT_PATH_MODE_PROGRAM=NEVER \
        -DCMAKE_FIND_ROOT_PATH_MODE_LIBRARY=ONLY -DCMAKE_FIND_ROOT_PATH_MODE_INCLUDE=ONLY \
        -DCMAKE_FIND_ROOT_PATH_MODE_PACKAGE=ONLY "$@" >configure.log 2>&1 || { tail -40 configure.log; exit 1; }
    cmake --build build-bramble --parallel 4 >make.log 2>&1 || { tail -40 make.log; exit 1; }
    DESTDIR="$stage" cmake --install build-bramble >>make.log 2>&1 || { tail -20 make.log; exit 1; }
}

bramble_lib_configure() {
    ./configure --host=aarch64-linux-musl --prefix=/usr --disable-shared --enable-static "$@" >configure.log 2>&1 \
        || { tail -40 configure.log; exit 1; }
    make -j4 >make.log 2>&1 || { tail -40 make.log; exit 1; }
    make install DESTDIR="$stage" >>make.log 2>&1 || { tail -20 make.log; exit 1; }
}

bramble_lib_finish() {
    rm -rf "$stage/usr/bin" "$stage/usr/sbin" "$stage/usr/share/man" "$stage/usr/share/doc" "$stage/usr/share/info" \
        "$stage/usr/share/aclocal" "$stage/usr/lib/cmake" "$stage/usr/share/gettext" "$stage/usr/share/locale" "$stage/etc" "$stage/var"
    find "$stage" -name '*.la' -exec rm -f {} +
    find "$stage" -type d -empty -delete
    mkdir -p "$stage/usr/share/licenses/$lib_name"
    for f in "$@"; do
        cp "$f" "$stage/usr/share/licenses/$lib_name/"
    done
    strip_tool=$(ls "$("$HOME/.cargo/bin/rustc" --print sysroot)"/lib/rustlib/*/bin/llvm-strip 2>/dev/null | head -1 || true)
    check=$(mktemp -d)
    for a in $(find "$stage/usr/lib" -name '*.a'); do
        if [ -n "$strip_tool" ]; then
            "$strip_tool" --strip-debug "$a"
        fi
        first=$("$AR" t "$a" | grep '\.o$' | head -1)
        ( cd "$check" && "$AR" x "$a" "$first" && file "$first" ) | grep -q "ARM aarch64" \
            || { echo "!! $a holds no aarch64 objects" >&2; exit 1; }
    done
    rm -rf "$check"
    leaks=$(grep -rlF "$work" "$stage" --include='*.pc' --include='*.h' --include='*.conf' 2>/dev/null || true)
    [ -z "$leaks" ] || { echo "!! build paths leaked into: $leaks" >&2; exit 1; }
    [ -n "$(find "$stage/usr/lib/pkgconfig" -name '*.pc' 2>/dev/null)" ] || { echo "!! $lib_name installed no .pc file" >&2; exit 1; }
    "$pack" --kind files "$stage" "$out/$lib_name.pkg" --name "$lib_name" --version "$lib_version" ${lib_depends:+--depends "$lib_depends"}
    echo "$lib_version" > "$out/$lib_name.version"
    cp -R "$stage/usr/." "$root/usr/"
    echo "$lib_stamp" > "$work/$lib_name.lib-built"
}

bramble_tool_finish() {
    rm -rf "$stage/usr/include" "$stage/usr/lib/pkgconfig" "$stage/usr/share/man" "$stage/usr/share/doc" "$stage/usr/share/info" \
        "$stage/usr/share/aclocal" "$stage/usr/share/locale" "$stage/usr/share/bash-completion" "$stage/usr/share/emacs" \
        "$stage/usr/share/vim" "$stage/usr/share/zsh" "$stage/etc" "$stage/var"
    find "$stage" \( -name '*.a' -o -name '*.la' \) -exec rm -f {} +
    find "$stage" -type d -empty -delete
    mkdir -p "$stage/usr/share/licenses/$lib_name"
    for f in "$@"; do
        cp "$f" "$stage/usr/share/licenses/$lib_name/"
    done
    strip_tool=$(ls "$("$HOME/.cargo/bin/rustc" --print sysroot)"/lib/rustlib/*/bin/llvm-strip | head -1)
    for b in $(find "$stage/usr/bin" "$stage/usr/libexec" -type f 2>/dev/null); do
        case "$(file -b "$b")" in
            *"pie executable, ARM aarch64"*static-pie*) "$strip_tool" --strip-all "$b" ;;
            *ELF*) echo "!! $b is not a static aarch64 program" >&2; exit 1 ;;
        esac
    done
    [ -n "$(find "$stage/usr/bin" -type f 2>/dev/null)" ] || { echo "!! $lib_name installed no programs" >&2; exit 1; }
    host=$(hostname 2>/dev/null || true)
    leaks=$(grep -rlF -e "$HOME/" -e "$work" ${host:+-e "$host"} "$stage" 2>/dev/null || true)
    [ -z "$leaks" ] || { echo "!! build paths or the host name leaked into: $leaks" >&2; exit 1; }
    "$pack" --kind files "$stage" "$out/$lib_name.pkg" --name "$lib_name" --version "$lib_version" ${lib_depends:+--depends "$lib_depends"}
    echo "$lib_version" > "$out/$lib_name.version"
    echo "$lib_stamp" > "$work/$lib_name.lib-built"
}
