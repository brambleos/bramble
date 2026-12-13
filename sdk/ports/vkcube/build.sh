#!/bin/sh
set -eu
version=1.4.363.0
sha256=6cbeb83294434e636a0c78760f1a6dfe3e50c1bab0cffa154603ce73e70508f1
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
mesa=$(bramble_abs "$5")
gcc_usr=$(bramble_abs "${BRAMBLE_GCC:-$dir/../../../build/gcc/out/usr}")
[ -f "$mesa/lib/libvulkan.a" ] || { echo "!! vkcube needs libvulkan.a from make gl" >&2; exit 1; }
[ -f "$gcc_usr/lib64/libstdc++.a" ] || { echo "!! vkcube links Bramble's libstdc++; run make devtools first" >&2; exit 1; }
src=$work/Vulkan-Tools-vulkan-sdk-$version
rm -rf "$src"
bramble_fetch "$work" "Vulkan-Tools-vulkan-sdk-$version.tar.gz" "$sha256" \
    "https://github.com/KhronosGroup/Vulkan-Tools/archive/refs/tags/vulkan-sdk-$version.tar.gz"
cd "$src"
patch -p1 < "$dir/bramble.patch" >/dev/null || { echo "!! bramble.patch does not apply to Vulkan-Tools $version" >&2; exit 1; }
eval "$(bramble_tool)"
"$CC" -O2 -Wall -Wno-unused-function -s -std=gnu11 -DVK_USE_PLATFORM_BRAMBLE -I"$dir/../../include" -I"$mesa/include" -Icube \
    cube/cube.c -o "$work/vkcube" -L"$mesa/lib" -lvulkan "$gcc_usr/lib64/libstdc++.a" \
    "$gcc_usr/lib/gcc/$PORT_HOST/16.2.0/libgcc.a" -lm -pthread >"$work/vkcube.log" 2>&1 \
    || { grep -v "warning:" "$work/vkcube.log" | head -40; exit 1; }
file "$work/vkcube" | grep -q "$PORT_FILE_ARCH" || { echo "!! vkcube is not an $PORT_ARCH binary" >&2; exit 1; }
"$pack" "$work/vkcube" "$out/vkcube.app" --name vkcube --version "$version" --title "Vulkan Cube" \
    --permissions window --group Utilities >/dev/null
ls -l "$out/vkcube.app"
