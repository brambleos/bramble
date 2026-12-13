#!/bin/sh
set -eu
version=26.3.1
sha256=4e4e438eac7b840a9383988cbb7c08dad8041da544b9319fc26d319fa7348961
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../cxx.sh"
. "$dir/../hosttools/meson.sh"
. "$dir/../hosttools/bison.sh"
. "$dir/../hosttools/mako.sh"
work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
lib_stamp=$(cat "$0" "$dir/../lib.sh" "$dir/bramble.patch" "$dir/egl_bramble.c" "$dir/include/EGL/eglbramble.h" "$dir/drm/drm_bramble.c" \
    "$dir/drm/include/xf86drm.h" "$dir/drm/include/xf86drmMode.h" "$dir/drm/include/linux/types.h" "$dir/drm/include/asm/ioctl.h" "$dir/drm/include/libsync.h" "$dir/../../include/bramble.h" \
    | shasum -a 256 | cut -c1-64)
lib_stamp=$({ echo "$lib_stamp"; cat "$dir/llvm.sh" "$dir/vulkan.patch" "$dir/vk_bramble_gen.py" "$dir/include/vulkan/vulkan_bramble.h" \
    "$dir/../hosttools/glslang.sh" "$work/llvm.built" 2>/dev/null || true; } | shasum -a 256 | cut -c1-64)
if [ -f "$work/mesa.lib-built" ] && [ "$(cat "$work/mesa.lib-built")" = "$lib_stamp" ] && [ -f "$out/mesa.pkg" ] && [ -d "$work/stage/mesa/usr" ] \
    && [ -d "$work/stage/mesa-llvm/usr" ]; then
    mkdir -p "$work/root/usr"
    cp -R "$work/stage/mesa/usr/." "$work/root/usr/"
    cp -R "$work/stage/mesa-llvm/usr/." "$work/root/usr/"
    exit 0
fi
rm -f "$work/mesa.lib-built"
bramble_meson_tools
bramble_bison_tool
bramble_mako_tools
rm -rf "$work/mesa-$version"
bramble_fetch "$work" "mesa-$version.tar.xz" "$sha256" "https://archive.mesa3d.org/mesa-$version.tar.xz"
cd "$work"
eval "$(bramble_tool)"
bramble_lib_start mesa "$version"
cd "$work/mesa-$version"
bramble_lib_cxx

patch -p1 < "$dir/bramble.patch" >/dev/null || { echo "!! bramble.patch does not apply to Mesa $version" >&2; exit 1; }
patch -p1 < "$dir/vulkan.patch" >/dev/null || { echo "!! vulkan.patch does not apply to Mesa $version" >&2; exit 1; }
cp "$dir/include/vulkan/vulkan_bramble.h" include/vulkan/

drm=$root/../mesa-drm
rm -rf "$drm"
mkdir -p "$drm/include/libdrm" "$drm/lib/pkgconfig" "$drm/obj"
cp -R "$dir/drm/include/." "$drm/include/"
cp include/drm-uapi/drm.h include/drm-uapi/drm_mode.h "$drm/include/libdrm/"
"$CC" $CFLAGS -I"$drm/include" -I"$drm/include/libdrm" -c "$dir/drm/drm_bramble.c" -o "$drm/obj/drm_bramble.o" >>make.log 2>&1 \
    || { tail -20 make.log; exit 1; }
"$AR" rcs "$drm/lib/libdrm.a" "$drm/obj/drm_bramble.o"
cat > "$drm/lib/pkgconfig/libdrm.pc" <<PC
prefix=$drm
Name: libdrm
Description: Bramble's stand-in for libdrm, for Mesa's vc4 and v3d drivers
Version: 2.4.124
Libs: -L\${prefix}/lib -ldrm
Cflags: -I\${prefix}/include -I\${prefix}/include/libdrm
PC

bramble_lib_meson -Dpkg_config_path="$drm/lib/pkgconfig" -Dplatforms= -Degl=disabled -Dglx=disabled -Dgbm=disabled -Dglvnd=disabled \
    -Dgallium-drivers=softpipe,vc4,v3d -Dvulkan-drivers= -Dllvm=disabled -Dopengl=true -Dgles1=disabled -Dgles2=enabled \
    -Dshader-cache=disabled -Dzstd=disabled -Dzlib=disabled -Dexpat=disabled -Dxmlconfig=disabled -Dvalgrind=disabled \
    -Dlibunwind=disabled -Dlmsensors=disabled -Dbuild-tests=false -Dvideo-codecs= -Dgallium-va=disabled \
    -Dspirv-tools=disabled -Dperfetto=false -Ddisplay-info=disabled -Dselinux=false
mesa_libs="src/mesa/libmesa.a src/gallium/auxiliary/libgallium.a src/gallium/drivers/softpipe/libsoftpipe.a
    src/compiler/glsl/libglsl.a src/compiler/glsl/glcpp/libglcpp.a src/compiler/nir/libnir.a src/compiler/spirv/libvtn.a
    src/compiler/libcompiler.a src/util/libmesa_util.a src/util/libmesa_util_simd.a src/util/libxmlconfig.a
    src/util/blake3/libblake3.a src/c11/impl/libmesa_util_c11.a src/mesa/glapi/shared-glapi/libglapi.a
    src/gallium/drivers/vc4/libvc4.a src/broadcom/libbroadcom_v3d.a src/broadcom/libv3d_neon.a src/broadcom/cle/libbroadcom_cle.a
    src/gallium/drivers/v3d/libv3d.a src/gallium/drivers/v3d/libv3d-v42.a src/gallium/drivers/v3d/libv3d-v71.a
    src/broadcom/perfcntrs/libbroadcom_perfcntrs.a src/broadcom/perfcntrs/libv3d-perfcntrs-v42.a src/broadcom/perfcntrs/libv3d-perfcntrs-v71.a"
"$NINJA" -C build-bramble -j4 $mesa_libs >>make.log 2>&1 || { tail -40 make.log; exit 1; }

cd build-bramble
mkdir -p bramble/egl bramble/objs
flags=$(python3 -I - <<'PY'
import json, shlex
for e in json.load(open('compile_commands.json')):
    if e['file'].endswith('state_tracker/st_manager.c'):
        args, out, skip = shlex.split(e['command'])[1:], [], False
        for a in args:
            if skip:
                skip = False
            elif a in ('-MQ', '-MF', '-o'):
                skip = True
            elif a not in ('-MD', '-c', e['file']):
                out.append(a)
        print(' '.join(shlex.quote(a) for a in out))
        break
PY
)
[ -n "$flags" ] || { echo "!! no compile flags for the EGL driver" >&2; exit 1; }
eval "set -- $flags"
for f in eglapi eglarray eglconfig eglconfigdebug eglcontext eglcurrent egldevice egldisplay eglglobals eglimage egllog eglsurface eglsync; do
    "$CC" "$@" -UHAVE_LIBDRM -I../src/egl/main -I../src/egl -DEGL_NO_X11 -D_EGL_NATIVE_PLATFORM=_EGL_PLATFORM_BRAMBLE -DHAVE_MINCORE \
        -c "../src/egl/main/$f.c" -o "bramble/egl/$f.o" >>../make.log 2>&1 || { tail -20 ../make.log; exit 1; }
done
"$CC" "$@" -UHAVE_LIBDRM -I../src/egl/main -I../src/egl -I../src/gallium/drivers -I"$dir/include" -I"$drm/include" -I"$drm/include/libdrm" \
    -DEGL_NO_X11 -Wno-missing-prototypes \
    -c "$dir/egl_bramble.c" -o bramble/egl/egl_bramble.o >>../make.log 2>&1 || { tail -20 ../make.log; exit 1; }
python3 ../src/mesa/glapi/new/gen_gldispatch_mapi.py glesv2 ../src/mesa/glapi/glapi/registry/gl.xml > bramble/es2_glapi_mapi_tmp.h
python3 ../src/mesa/glapi/mapi_abi.py --printer glapi --gl_symbols ../src/glx/libgl-symbols.txt \
    ../src/mesa/glapi/glapi/gen/gl_and_es_API.xml > bramble/glapi_mapi_tmp.h
"$CC" "$@" -Ibramble -c ../src/mesa/glapi/es2api/libgles2_public.c -o bramble/glesv2.o >>../make.log 2>&1 || { tail -20 ../make.log; exit 1; }
"$CC" "$@" -Ibramble -c ../src/mesa/glapi/glapi/libgl_public.c -o bramble/gl.o >>../make.log 2>&1 || { tail -20 ../make.log; exit 1; }

lib=$stage/usr/lib
mkdir -p "$lib/pkgconfig" "$stage/usr/include/EGL"
rm -f "$lib/libEGL.a" "$lib/libGLESv2.a" "$lib/libGL.a"
for a in $mesa_libs; do
    ( cd "$(dirname "$a")" && "$AR" t "$(basename "$a")" | sed "s|^|$(pwd -P)/|" )
done > bramble/members
[ -s bramble/members ] || { echo "!! the Mesa archives list no objects" >&2; exit 1; }
"$AR" qc "$lib/libEGL.a" bramble/egl/*.o "$drm/obj/drm_bramble.o" $(cat bramble/members)
"$RANLIB" "$lib/libEGL.a"
"$AR" rcs "$lib/libGLESv2.a" bramble/glesv2.o
"$AR" rcs "$lib/libGL.a" bramble/gl.o
cd ..

cp include/EGL/egl.h include/EGL/eglext.h include/EGL/eglplatform.h include/EGL/eglmesaext.h "$dir/include/EGL/eglbramble.h" \
    "$stage/usr/include/EGL/"
for name in egl glesv2 gl; do
    case $name in
        egl) desc="EGL for Bramble windows, pbuffers and surfaceless contexts"; libs="-lEGL"; private="Libs.private: -lstdc++ -lm -pthread"; req= ;;
        glesv2) desc="OpenGL ES 2.0 and 3.x entry points"; libs="-lGLESv2"; private=; req="Requires.private: egl" ;;
        gl) desc="OpenGL entry points"; libs="-lGL"; private=; req="Requires.private: egl" ;;
    esac
    {
        echo "prefix=/usr"
        echo "libdir=\${prefix}/lib"
        echo "includedir=\${prefix}/include"
        echo
        echo "Name: $name"
        echo "Description: Mesa $desc, drawn by v3d on a Pi 4 or Pi 5 GPU, vc4 on a Pi 3 GPU or softpipe"
        echo "Version: $version"
        [ -z "$req" ] || echo "$req"
        echo "Libs: -L\${libdir} $libs"
        [ -z "$private" ] || echo "$private"
        echo "Cflags: -I\${includedir}"
    } > "$lib/pkgconfig/$name.pc"
done
cp licenses/MIT LICENSE.MIT
cp licenses/Apache-2.0 LICENSE.Apache-2.0
cp licenses/BSL-1.0 LICENSE.BSL-1.0
cp docs/license.rst license.rst
sed -n '2,35s/^ \* \{0,1\}//p' src/util/softfloat.c > LICENSE.softfloat
grep -q "Regents of the" LICENSE.softfloat || { echo "!! could not take SoftFloat's licence from softfloat.c" >&2; exit 1; }
sed -n '2,22s/^ \* \{0,1\}//p' src/gallium/drivers/vc4/kernel/vc4_validate.c > LICENSE.vc4
grep -q "Broadcom" LICENSE.vc4 && grep -q "Permission is hereby granted" LICENSE.vc4 \
    || { echo "!! could not take the vc4 driver's licence from vc4_validate.c" >&2; exit 1; }
sed -n '2,22s/^ \* \{0,1\}//p' include/drm-uapi/vc4_drm.h > LICENSE.vc4_drm
grep -q "Permission is hereby granted" LICENSE.vc4_drm || { echo "!! could not take vc4_drm.h's licence" >&2; exit 1; }
sed -n '2,22s/^ \* \{0,1\}//p' include/drm-uapi/v3d_drm.h > LICENSE.v3d_drm
grep -q "Permission is hereby granted" LICENSE.v3d_drm || { echo "!! could not take v3d_drm.h's licence" >&2; exit 1; }
bramble_lib_abi
. "$dir/llvm.sh"
bramble_lib_finish license.rst LICENSE.MIT LICENSE.Apache-2.0 LICENSE.BSL-1.0 LICENSE.softfloat LICENSE.vc4 LICENSE.vc4_drm LICENSE.v3d_drm
cp -R "$work/stage/mesa-llvm/usr/." "$root/usr/"
