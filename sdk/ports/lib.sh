# One variable says which machine the ports are built for: PORT_ARCH, aarch64 (the default, every
# Raspberry Pi) or x86_64 (the Dell Wyse 5070). The Makefile sets it from BOARD next to PACK_ARCH.
# Everything below derives from it: the musl triple configure is told, the processor CMake is told,
# the zig target, the `file` strings the checks look for, the strip tool and the tuning flags. The
# per-arch names live in the `case` below rather than in the port scripts, so a port stays a port.
PORT_ARCH=${PORT_ARCH:-aarch64}
# pack reads the same variable and refuses a program whose machine is not the one it packs, so it is
# exported here rather than left to the caller to remember.
PACK_ARCH=$PORT_ARCH
export PORT_ARCH PACK_ARCH
case $PORT_ARCH in
    aarch64)
        PORT_HOST=aarch64-linux-musl
        PORT_RUST_TRIPLE=aarch64-unknown-linux-musl
        PORT_CMAKE_PROCESSOR=aarch64
        PORT_CPU=aarch64
        # mpg123 spells the x86_64 machine with a hyphen; every other port wants x86_64.
        PORT_CPU_MPG123=aarch64
        PORT_CPU_FAMILY=aarch64
        PORT_CPU_MODEL=armv8-a
        PORT_GDB_SYSCALLS=aarch64
        PORT_FILE_ARCH="ARM aarch64"
        PORT_FILE_PROGRAM="pie executable, ARM aarch64"
        PORT_FILE_OBJECT="ARM aarch64"
        PORT_TUNE=
        PORT_PIE_FLAGS=
        PORT_PIE_LINK=
        PORT_STRIP_ARCH=aarch64
        ;;
    x86_64)
        # Gemini Lake: SSE4.2 and POPCNT, no AVX. -march=goldmont is the tuning for the J5005 and the
        # J4105; zig has no goldmont-plus CPU model and reads 'plus' as a feature it does not know.
        # The tuning rides in the C flags; a port that sets CFLAGS itself gets it from bramble_cflags.
        PORT_HOST=x86_64-linux-musl
        PORT_RUST_TRIPLE=x86_64-unknown-linux-musl
        PORT_CMAKE_PROCESSOR=x86_64
        PORT_CPU=x86_64
        PORT_CPU_MPG123=x86-64
        PORT_CPU_FAMILY=x86_64
        PORT_CPU_MODEL=goldmont
        PORT_GDB_SYSCALLS=amd64
        PORT_FILE_ARCH="x86-64"
        PORT_FILE_PROGRAM="pie executable, x86-64"
        PORT_FILE_OBJECT="x86-64"
        PORT_TUNE="-march=goldmont -mtune=goldmont"
        # zig's x86_64 link of -static alone is ET_EXEC, which pack refuses, so the x86_64 ports ask
        # for a PIE explicitly; aarch64 already links static-pie from -static and needs nothing added.
        PORT_PIE_FLAGS="-fPIE"
        PORT_PIE_LINK="-pie"
        PORT_STRIP_ARCH=x86_64
        ;;
    *)
        echo "!! PORT_ARCH must be aarch64 or x86_64, not '$PORT_ARCH'" >&2
        exit 1
        ;;
esac

# PORT_CPU is the architecture's name in the spelling a port's own configure wants (git's uname_M,
# mpg123's --with-cpu, ffmpeg's --arch); PORT_GDB_SYSCALLS is gdb's name for the machine in its
# syscall tables.

# The C flags for a program that has to come out static-pie: the arch's tuning, the PIE flags that
# arch needs (none on aarch64, -fPIE on x86_64) and the port's own flags last.
bramble_program_cflags() {
    echo "${PORT_TUNE:+$PORT_TUNE }${PORT_PIE_FLAGS:+$PORT_PIE_FLAGS }$*"
}

# The same for the linker line: -static always, the arch's -pie where it needs one, and the port's
# own -Wl flags.
bramble_program_ldflags() {
    echo "-static${PORT_PIE_LINK:+ $PORT_PIE_LINK} $*"
}

# The tuning to put in front of a port's own -O flags: -O2 is not a flag the compiler lacks, so the
# tuning goes first and the port's own flags still decide optimisation.
bramble_cflags() {
    echo "${PORT_TUNE:+$PORT_TUNE }$*"
}

# bramble-app writes the compiler wrappers for its default target, so a port building for the other
# arch gets wrappers written here, in the work folder, that name the zig target this build wants.
# They are real files rather than flags because CMake wants a compiler it can name by path.
bramble_tool() {
    if [ "$PORT_ARCH" = aarch64 ]; then
        printf '%s\n' "$("$tool" env)"
        return 0
    fi
    _bin=$work/.bramble/bin
    mkdir -p "$_bin"
    for _cc in cc c++; do
        printf '#!/bin/sh\nlink=-pie\npic=-fPIE\nfor a in "$@"; do case "$a" in -c|-S|-E) link= ;; -shared) link= pic=-fPIC ;; esac; done\nexec zig %s -target %s $pic $link "$@"\n' \
            "$_cc" "$PORT_HOST" > "$_bin/$_cc"
        chmod 755 "$_bin/$_cc"
    done
    printf '#!/bin/sh\nexec zig ar "$@"\n' > "$_bin/ar"
    printf '#!/bin/sh\nexec zig ranlib "$@"\n' > "$_bin/ranlib"
    chmod 755 "$_bin/ar" "$_bin/ranlib"
    printf "export CC='%s' CXX='%s' AR='%s' RANLIB='%s'\n" "$_bin/cc" "$_bin/c++" "$_bin/ar" "$_bin/ranlib"
    printf "export PATH='%s'\n" "$_bin:$PATH"
}

# The archive zig writes carries an archive symbol index that the macOS `ar` reads as a member of
# its own, so `ar x member` there extracts the wrong member. The zig archiver reads its own format,
# so the checks extract with that.
bramble_ar() {
    printf '%s\n' "$AR"
}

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
    CFLAGS="${PORT_TUNE:+$PORT_TUNE }-O2 -g0 -fPIC"
    CXXFLAGS="${PORT_TUNE:+$PORT_TUNE }-O2 -g0 -fPIC"
    export PKG_CONFIG_LIBDIR PKG_CONFIG_SYSROOT_DIR PKG_CONFIG_PATH CPPFLAGS LDFLAGS CFLAGS CXXFLAGS
}

bramble_lib_cmake() {
    bramble_dry_run cmake -S . -B build-bramble -G "Unix Makefiles" \
        -DCMAKE_SYSTEM_NAME=Linux -DCMAKE_SYSTEM_PROCESSOR=$PORT_CMAKE_PROCESSOR \
        -DCMAKE_C_COMPILER="$CC" -DCMAKE_CXX_COMPILER="$CXX" -DCMAKE_AR="$AR" -DCMAKE_RANLIB="$RANLIB" \
        -DCMAKE_C_FLAGS="$CFLAGS" -DCMAKE_CXX_FLAGS="$CXXFLAGS" \
        -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_INSTALL_LIBDIR=lib \
        -DCMAKE_POSITION_INDEPENDENT_CODE=ON -DBUILD_SHARED_LIBS=OFF \
        -DCMAKE_FIND_ROOT_PATH="$root" -DCMAKE_FIND_ROOT_PATH_MODE_PROGRAM=NEVER \
        -DCMAKE_FIND_ROOT_PATH_MODE_LIBRARY=ONLY -DCMAKE_FIND_ROOT_PATH_MODE_INCLUDE=ONLY \
        -DCMAKE_FIND_ROOT_PATH_MODE_PACKAGE=ONLY "$@" && return 0
    cmake -S . -B build-bramble -G "Unix Makefiles" \
        -DCMAKE_SYSTEM_NAME=Linux -DCMAKE_SYSTEM_PROCESSOR=$PORT_CMAKE_PROCESSOR \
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
    bramble_dry_run ./configure --host=$PORT_HOST --prefix=/usr --disable-shared --enable-static "$@" && return 0
    ./configure --host=$PORT_HOST --prefix=/usr --disable-shared --enable-static "$@" >configure.log 2>&1 \
        || { tail -40 configure.log; exit 1; }
    make -j4 >make.log 2>&1 || { tail -40 make.log; exit 1; }
    make install DESTDIR="$stage" >>make.log 2>&1 || { tail -20 make.log; exit 1; }
}

# llvm-strip for the target. It is LLVM's own binutils, installed once for the host, and it strips
# any ELF architecture, so both arches share it; the arch variable is kept beside the others for the
# ports that need to name it themselves.
bramble_strip() {
    _s=$(ls "$("$HOME/.cargo/bin/rustc" --print sysroot)"/lib/rustlib/*/bin/llvm-strip 2>/dev/null | head -1 || true)
    [ -n "$_s" ] || { echo "!! no llvm-strip in the rust sysroot" >&2; exit 1; }
    printf '%s\n' "$_s"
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
    strip_tool=$(bramble_strip)
    check=$(mktemp -d)
    for a in $(find "$stage/usr/lib" -name '*.a'); do
        if [ -n "$strip_tool" ]; then
            "$strip_tool" --strip-debug "$a"
        fi
        ar=$(bramble_ar "$a")
        first=$("$ar" t "$a" | grep '\.o$' | head -1)
        ( cd "$check" && "$ar" x "$a" "$first" && file "$first" ) | grep -q "$PORT_FILE_OBJECT" \
            || { echo "!! $a holds no $PORT_ARCH objects" >&2; exit 1; }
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
    strip_tool=$(bramble_strip)
    for b in $(find "$stage/usr/bin" "$stage/usr/libexec" -type f 2>/dev/null); do
        case "$(file -b "$b")" in
            *"$PORT_FILE_PROGRAM"*static-pie*) "$strip_tool" --strip-all "$b" ;;
            *ELF*) echo "!! $b is not a static $PORT_ARCH program" >&2; exit 1 ;;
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
