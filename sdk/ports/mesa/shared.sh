#!/bin/sh
set -eu
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
browser_mount=$(bramble_abs "$2")
version=$(sed -n 's/^version=//p' "$dir/build.sh" | head -n 1)
[ -f "$browser_mount/usr/lib/libEGL.a" ] || { echo "!! no Mesa in $browser_mount; run make gl first" >&2; exit 1; }
bramble_browser_stamp mesa "$browser_mount/usr/lib/libEGL.a" "$browser_mount/usr/lib/libGLESv2.a"
bramble_browser_run <<'IN'
bi_apk
rm -rf "$ST"
mkdir -p "$ST/usr/lib/pkgconfig" "$ST/usr/include"
cp -R /in/usr/include/EGL /in/usr/include/GLES2 /in/usr/include/GLES3 /in/usr/include/KHR "$ST/usr/include/"
printf '{\n\tglobal: egl*; gl*;\n\tlocal: *;\n};\n' > /tmp/egl.map
printf 'void *drm_gem_cma_create(void *dev, unsigned long size) { return 0; }\n' > /tmp/cma.c
log gcc -shared -o "$ST/usr/lib/libEGL.so.1" /tmp/cma.c -Wl,-soname,libEGL.so.1 -Wl,--version-script=/tmp/egl.map -Wl,-z,defs \
    -Wl,--whole-archive /in/usr/lib/libEGL.a /in/usr/lib/libGLESv2.a -Wl,--no-whole-archive -lstdc++ -lm -pthread
printf 'int bramble_glesv2;\n' > /tmp/glesv2.c
log gcc -shared -fPIC -o "$ST/usr/lib/libGLESv2.so.2" -Wl,-soname,libGLESv2.so.2 -Wl,--no-as-needed /tmp/glesv2.c \
    -L"$ST/usr/lib" -l:libEGL.so.1
ln -s libEGL.so.1 "$ST/usr/lib/libEGL.so"
ln -s libGLESv2.so.2 "$ST/usr/lib/libGLESv2.so"
printf 'prefix=/usr\nlibdir=${prefix}/lib\nincludedir=${prefix}/include\n\nName: egl\nDescription: Mesa EGL\nVersion: %s\nLibs: -L${libdir} -lEGL\nCflags: -I${includedir}\n' "$V" > "$ST/usr/lib/pkgconfig/egl.pc"
printf 'prefix=/usr\nlibdir=${prefix}/lib\nincludedir=${prefix}/include\n\nName: glesv2\nDescription: Mesa OpenGL ES 2\nVersion: %s\nLibs: -L${libdir} -lGLESv2\nCflags: -I${includedir}\n' "$V" > "$ST/usr/lib/pkgconfig/glesv2.pc"
bi_done /in/usr/share/licenses/mesa/*
IN
