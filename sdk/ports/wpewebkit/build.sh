#!/bin/sh
set -eu
version=2.54.4
sha256=1c26f099933666c14a87424907a67b0cb08263e8ea7c7065af644817c05051f7
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../browser.sh"
work=$(bramble_abs "$1")
bramble_browser_stamp wpewebkit "$dir"/*.patch
bramble_browser_get "wpewebkit-$version.tar.xz" "$sha256" "https://wpewebkit.org/releases/wpewebkit-$version.tar.xz"
bramble_browser_run <<'IN'
bi_apk cmake ruby ruby-full ruby-getoptlong gperf
BI_KEEP=$(sha256sum /ports/wpewebkit/*.patch | sha256sum | cut -c1-16)
bi_unpack "wpewebkit-$V.tar.xz" "wpewebkit-$V"
if [ ! -f "$SRC/wpewebkit-$V.$BI_KEEP" ]; then
    for p in /ports/wpewebkit/*.patch; do
        bi_patch "${p##*/}"
    done
    touch "$SRC/wpewebkit-$V.$BI_KEEP"
fi
J=$(( J > 9 ? 9 : J ))
O="-Os -g0 -fno-asynchronous-unwind-tables -fno-unwind-tables"
bi_cmake "$SRC/wpewebkit-$V" -DPORT=WPE -DCMAKE_INSTALL_LIBEXECDIR=libexec -DCMAKE_C_FLAGS_RELEASE="-DNDEBUG" \
    -DCMAKE_CXX_FLAGS_RELEASE="-DNDEBUG" -DCMAKE_C_FLAGS="$O" -DCMAKE_CXX_FLAGS="$O" \
    -DCMAKE_SHARED_LINKER_FLAGS="-Wl,-O1 -Wl,--gc-sections -Wl,--as-needed" -DCMAKE_EXE_LINKER_FLAGS="-Wl,-O1 -Wl,--as-needed" \
    -DENABLE_WPE_PLATFORM=ON -DENABLE_WPE_PLATFORM_WAYLAND=ON -DENABLE_WPE_PLATFORM_HEADLESS=ON -DENABLE_WPE_PLATFORM_DRM=OFF \
    -DENABLE_WPE_LEGACY_API=ON -DENABLE_WPE_QT_API=OFF -DUSE_GBM=OFF -DUSE_LIBDRM=OFF -DENABLE_GPU_PROCESS=OFF \
    -DENABLE_BUBBLEWRAP_SANDBOX=OFF -DUSE_ATK=OFF -DENABLE_GAMEPAD=OFF -DENABLE_JOURNALD_LOG=OFF -DENABLE_INTROSPECTION=OFF \
    -DENABLE_DOCUMENTATION=OFF -DENABLE_WEBDRIVER=OFF -DENABLE_WEBDRIVER_BIDI=OFF -DENABLE_VIDEO=OFF -DENABLE_WEB_AUDIO=OFF \
    -DENABLE_MEDIA_STREAM=OFF -DENABLE_WEB_RTC=OFF -DENABLE_ENCRYPTED_MEDIA=OFF -DENABLE_WEB_CODECS=OFF \
    -DENABLE_MEDIA_RECORDER=OFF -DENABLE_MEDIA_SESSION=OFF -DENABLE_THUNDER=OFF -DENABLE_SPEECH_SYNTHESIS=OFF -DUSE_FLITE=OFF \
    -DENABLE_SPELLCHECK=OFF -DENABLE_WEBGL=OFF -DENABLE_WEBXR=OFF -DENABLE_PDFJS=OFF -DENABLE_XSLT=OFF -DUSE_AVIF=OFF \
    -DUSE_LCMS=OFF -DUSE_JPEGXL=OFF -DUSE_WOFF2=OFF -DUSE_LIBHYPHEN=OFF -DUSE_LIBBACKTRACE=OFF -DUSE_SYSPROF_CAPTURE=OFF \
    -DUSE_VULKAN=OFF -DENABLE_REMOTE_INSPECTOR=OFF -DENABLE_MEMORY_SAMPLER=OFF -DENABLE_RESOURCE_USAGE=OFF \
    -DENABLE_MINIBROWSER=OFF -DENABLE_API_TESTS=OFF -DENABLE_LAYOUT_TESTS=OFF -DENABLE_COG=OFF -DUSE_SYSTEM_UNIFDEF=OFF \
    -DUSE_GSTREAMER=OFF -DUSE_SYSTEM_MALLOC=ON -DENABLE_JIT=ON
strip --strip-unneeded "$ST"/usr/lib/libWPE*.so.* "$ST"/usr/libexec/wpe-webkit-2.0/* 2>> "$L" || true
rm -rf "$ST/usr/bin"
mkdir -p /tmp/wk
cp "$SRC/wpewebkit-$V/Source/WebCore/LICENSE-LGPL-2" "$SRC/wpewebkit-$V/Source/WebCore/LICENSE-LGPL-2.1" \
    "$SRC/wpewebkit-$V/Source/WebCore/LICENSE-APPLE" /tmp/wk/
cp "$SRC/wpewebkit-$V/Source/ThirdParty/skia/LICENSE" /tmp/wk/LICENSE-skia
bi_done /tmp/wk/*
ls -la "$ST/usr/lib" "$ST/usr/libexec/wpe-webkit-2.0" >> "$L"
IN
