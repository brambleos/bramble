bramble_wayland_scanner() {
    host=$work/wayland-host
    if [ ! -x "$host/bin/wayland-scanner" ] || [ "$("$host/bin/wayland-scanner" --version 2>&1)" != "wayland-scanner $version" ]; then
        rm -rf "$host"
        mkdir -p "$host/bin" "$host/include" "$host/lib/pkgconfig"
        src=$work/wayland-$version/src
        python3 "$src/embed.py" "$work/wayland-$version/protocol/wayland.dtd" wayland_dtd > "$host/include/wayland.dtd.h"
        printf '#define PACKAGE "wayland"\n#define PACKAGE_VERSION "%s"\n' "$version" > "$host/include/config.h"
        sed -e "s/@WAYLAND_VERSION@/$version/" -e "s/@WAYLAND_VERSION_MAJOR@/${version%%.*}/" \
            -e "s/@WAYLAND_VERSION_MINOR@/$(echo "$version" | cut -d. -f2)/" -e "s/@WAYLAND_VERSION_MICRO@/${version##*.}/" \
            "$src/wayland-version.h.in" > "$host/include/wayland-version.h"
        env -u CFLAGS -u CPPFLAGS -u LDFLAGS /usr/bin/cc -O2 -std=c99 -include "$host/include/config.h" -I"$host/include" -I"$src" \
            "$src/scanner.c" "$src/wayland-util.c" -lexpat -o "$host/bin/wayland-scanner" \
            || { echo "!! the host wayland-scanner did not build" >&2; exit 1; }
        {
            echo "prefix=$host"
            echo "wayland_scanner=$host/bin/wayland-scanner"
            echo "pkgdatadir=$work/wayland-$version/protocol"
            echo
            echo "Name: Wayland Scanner"
            echo "Description: Wayland scanner for the build machine"
            echo "Version: $version"
        } > "$host/lib/pkgconfig/wayland-scanner.pc"
    fi
    PATH=$host/bin:$PATH
    export PATH
}
