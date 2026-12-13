#!/bin/sh
set -eu
version=2.32.10
sha256=5f5993c530f084535c65a6879e9b26ad441169b3e25d789d83287040a9ca5165
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../wayland/scanner.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
lib_stamp=$(cat "$0" "$dir/../lib.sh" "$dir/bramble.patch" "$dir/SDL_waylandframebuffer.c" "$dir/SDL_waylandframebuffer.h" | shasum -a 256 | cut -c1-64)
if [ -f "$work/sdl2.lib-built" ] && [ "$(cat "$work/sdl2.lib-built")" = "$lib_stamp" ] && [ -f "$out/sdl2.pkg" ] && [ -d "$work/stage/sdl2/usr" ]; then
    mkdir -p "$work/root/usr"
    cp -R "$work/stage/sdl2/usr/." "$work/root/usr/"
    exit 0
fi
rm -f "$work/sdl2.lib-built"
[ -f "$work/root/usr/lib/pkgconfig/wayland-client.pc" ] || { echo "!! build the wayland port first" >&2; exit 1; }
[ -f "$work/root/usr/lib/pkgconfig/xkbcommon.pc" ] || { echo "!! build the libxkbcommon port first" >&2; exit 1; }
wayland_version=$(sed -n 's/^Version: //p' "$work/root/usr/lib/pkgconfig/wayland-client.pc")
( version=$wayland_version; [ -d "$work/wayland-$version" ] || { echo "!! the wayland $version source is missing from $work" >&2; exit 1; }; bramble_wayland_scanner )
PATH=$work/wayland-host/bin:$PATH
export PATH
rm -rf "$work/SDL2-$version"
bramble_fetch "$work" "SDL2-$version.tar.gz" "$sha256" \
    "https://github.com/libsdl-org/SDL/releases/download/release-$version/SDL2-$version.tar.gz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start sdl2 "$version" "wayland, libxkbcommon"
cd "$work/SDL2-$version"
patch -p1 < "$dir/bramble.patch" >/dev/null || { echo "!! bramble.patch does not apply to SDL $version" >&2; exit 1; }
cp "$dir/SDL_waylandframebuffer.c" "$dir/SDL_waylandframebuffer.h" src/video/wayland/
bramble_lib_cmake -DSDL_SHARED=OFF -DSDL_STATIC=ON -DSDL_STATIC_PIC=ON -DSDL_TEST=ON -DSDL_TESTS=OFF \
    -DSDL_WAYLAND=ON -DSDL_WAYLAND_SHARED=OFF -DSDL_WAYLAND_LIBDECOR=OFF -DSDL_WAYLAND_QT_TOUCH=OFF \
    -DSDL_X11=OFF -DSDL_KMSDRM=OFF -DSDL_OPENGL=OFF -DSDL_OPENGLES=OFF -DSDL_VULKAN=OFF -DSDL_DIRECTFB=OFF \
    -DSDL_RPI=OFF -DSDL_VIVANTE=OFF -DSDL_OFFSCREEN=ON -DSDL_DUMMYVIDEO=ON \
    -DSDL_OSS=ON -DSDL_ALSA=OFF -DSDL_JACK=OFF -DSDL_ESD=OFF -DSDL_PIPEWIRE=OFF -DSDL_PULSEAUDIO=OFF \
    -DSDL_ARTS=OFF -DSDL_NAS=OFF -DSDL_SNDIO=OFF -DSDL_FUSIONSOUND=OFF -DSDL_LIBSAMPLERATE=OFF \
    -DSDL_DISKAUDIO=ON -DSDL_DUMMYAUDIO=ON -DSDL_DBUS=OFF -DSDL_IBUS=OFF -DSDL_LIBUDEV=OFF \
    -DSDL_HIDAPI=OFF -DSDL_RPATH=OFF -DSDL_ASSERTIONS=release -DSDL_LIBICONV=OFF -DSDL_SYSTEM_ICONV=ON \
    -DSDL2_DISABLE_SDL2MAIN=OFF -DSDL_CCACHE=OFF -DSDL_WERROR=OFF
config=build-bramble/include-config-release/SDL2/SDL_config.h
grep -q '#define SDL_VIDEO_DRIVER_WAYLAND 1' "$config" || { echo "!! SDL was configured without its Wayland driver" >&2; exit 1; }
grep -q '#define SDL_AUDIO_DRIVER_OSS 1' "$config" || { echo "!! SDL was configured without its OSS driver" >&2; exit 1; }
! grep -q '#define SDL_VIDEO_DRIVER_WAYLAND_DYNAMIC ' "$config" || { echo "!! SDL would load Wayland with dlopen" >&2; exit 1; }
sed -i.orig -e "s|$work/root||g" "$stage/usr/lib/pkgconfig/sdl2.pc" "$stage/usr/bin/sdl2-config" 2>/dev/null || true
rm -f "$stage/usr/lib/pkgconfig/sdl2.pc.orig" "$stage/usr/bin/sdl2-config.orig"
bramble_lib_finish LICENSE.txt
