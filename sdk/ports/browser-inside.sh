set -eu
L=/logs/$N.log
PORT_ARCH=${PORT_ARCH:-aarch64}
: > "$L"
BT=/v/opt/bt
SYS=/v/sysroot
SRC=/v/src
B=/v/b/$N
ST=/v/stage/$N
mkdir -p "$SRC" /v/b /v/stage "$SYS"

log() {
    echo "+ $*" >> "$L"
    "$@" >> "$L" 2>&1
}

bi_apk() {
    log apk add --no-cache gmp mpfr4 mpc1 make pkgconf file xz tar patch perl python3 samurai "$@"
    cp "$SYS/usr/lib/libstdc++.so.6" "$SYS/usr/lib/libgcc_s.so.1" /usr/lib/
    echo "/lib:/usr/local/lib:/usr/lib:$SYS/usr/lib" > "/etc/ld-musl-$PORT_ARCH.path"
    if [ -d "$SYS/usr/share/glib-2.0" ] && [ ! -e /usr/share/glib-2.0 ]; then
        ln -s "$SYS/usr/share/glib-2.0" /usr/share/glib-2.0
    fi
    for t in "$SYS"/usr/bin/*; do
        if [ -e "$t" ] && [ ! -e "/usr/bin/${t##*/}" ]; then
            ln -s "$t" "/usr/bin/${t##*/}"
        fi
    done
    export PATH="$BT/bin:$PATH"
    export CC=gcc CXX=g++ AR=ar RANLIB=ranlib NM=nm STRIP=strip OBJCOPY=objcopy
    export PKG_CONFIG_LIBDIR="$SYS/usr/lib/pkgconfig:$SYS/usr/share/pkgconfig" PKG_CONFIG_SYSROOT_DIR="$SYS" PKG_CONFIG_PATH=
    . /ports/lib.sh
    export CFLAGS="${PORT_TUNE:+$PORT_TUNE }-O2 -g0" CXXFLAGS="${PORT_TUNE:+$PORT_TUNE }-O2 -g0"
    export LDFLAGS="-Wl,-O1"
}

bi_src() {
    for s in $SOURCES; do
        case "$s" in
            */"$1") echo "/dist/$s"; return 0 ;;
        esac
    done
    echo "!! $1 is not among this port's sources" >> "$L"
    exit 1
}

bi_unpack() {
    if [ -n "${BI_KEEP:-}" ] && [ -f "$SRC/$2.$BI_KEEP" ]; then
        cd "$SRC/$2"
        return 0
    fi
    rm -rf "${SRC:?}/$2" "$SRC/$2".*
    log tar xf "$(bi_src "$1")" -C "$SRC"
    [ -d "$SRC/$2" ] || { echo "!! $1 did not unpack into $2" >> "$L"; exit 1; }
    cd "$SRC/$2"
}

bi_patch() {
    log patch -p1 -i "/ports/$N/$1"
}

bi_meson() {
    _s=$1
    shift
    rm -rf "$B" "$ST"
    log meson setup "$B" "$_s" --prefix=/usr --libdir=lib --sysconfdir=/etc --localstatedir=/var --buildtype=release \
        --default-library=shared --wrap-mode=nodownload -Db_pie=true "$@"
    log samu -C "$B" -j"$J"
    DESTDIR="$ST" log meson install -C "$B" --no-rebuild
}

bi_cmake() {
    _s=$1
    shift
    [ -n "${BI_KEEP:-}" ] || rm -rf "$B"
    rm -rf "$ST"
    log cmake -G Ninja -S "$_s" -B "$B" -DCMAKE_MAKE_PROGRAM=samu -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=/usr \
        -DCMAKE_INSTALL_LIBDIR=lib -DCMAKE_SYSROOT="$SYS" -DCMAKE_FIND_ROOT_PATH_MODE_PROGRAM=NEVER \
        -DCMAKE_FIND_ROOT_PATH_MODE_LIBRARY=ONLY -DCMAKE_FIND_ROOT_PATH_MODE_INCLUDE=ONLY -DCMAKE_FIND_ROOT_PATH_MODE_PACKAGE=ONLY \
        -DCMAKE_C_FLAGS="$CFLAGS" -DCMAKE_CXX_FLAGS="$CXXFLAGS" -DCMAKE_POSITION_INDEPENDENT_CODE=ON -DBUILD_SHARED_LIBS=ON "$@"
    log samu -C "$B" -j"$J"
    DESTDIR="$ST" log cmake --install "$B"
}

bi_configure() {
    _s=$1
    shift
    rm -rf "$B" "$ST"
    mkdir -p "$B"
    cd "$B"
    log "$_s/configure" --prefix=/usr --libdir=/usr/lib --sysconfdir=/etc --localstatedir=/var --with-sysroot="$SYS" \
        --disable-static --enable-shared "$@"
    log make -j"$J"
    log make install DESTDIR="$ST"
}

bi_done() {
    if [ -d "$ST$SYS" ]; then
        cp -a "$ST$SYS/." "$ST/"
        rm -rf "${ST:?}/v"
    fi
    [ -d "$ST/usr" ] || { echo "!! $N installed nothing" >> "$L"; exit 1; }
    find "$ST" -name '*.la' -exec rm -f {} +
    rm -rf "$ST/usr/share/man" "$ST/usr/share/doc" "$ST/usr/share/info" "$ST/usr/share/gtk-doc" "$ST/usr/share/locale"
    mkdir -p "$ST/usr/share/licenses/$N"
    for f in "$@"; do
        cp "$f" "$ST/usr/share/licenses/$N/"
    done
    cp -a "$ST/." "$SYS/"
    rm -rf "/stage/$N"
    cp -a "$ST" "/stage/$N"
}
