. "$dir/../hosttools/glslang.sh"
bramble_glslang_tool
llvm_config=$work/llvm/usr/bin/llvm-config
[ -x "$llvm_config" ] || { echo "!! llvmpipe and lavapipe need LLVM; run make llvm first" >&2; exit 1; }
llvm=$("$HOME/.cargo/bin/rustc" --print sysroot)/lib/rustlib/$("$HOME/.cargo/bin/rustc" -vV | sed -n 's/^host: //p')/bin
printf "[binaries]\nllvm-config = '%s'\n" "$llvm_config" > llvm.txt
options_for() {
    python3 -I - build-bramble/meson-private/cmd_line.txt "$1" <<'PY'
import configparser, shlex, sys
c = configparser.ConfigParser(interpolation=None)
c.read(sys.argv[1])
o = dict(c['options'])
o.update({'llvm': 'enabled', 'shared-llvm': 'disabled', 'llvm-orcjit': 'false'})
if sys.argv[2] == 'gl':
    o['gallium-drivers'] = ','.join([d for d in o.get('gallium-drivers', '').split(',') if d and d != 'llvmpipe'] + ['llvmpipe'])
else:
    o.pop('pkg_config_path', None)
    o.update({'gallium-drivers': 'llvmpipe', 'vulkan-drivers': 'swrast'})
print(' '.join(shlex.quote(f'-D{k}={v}') for k, v in o.items()))
PY
}
eval "set -- $(options_for gl)"
$MESON setup build-llvm --cross-file cross.txt --cross-file llvm.txt "$@" >configure-llvm.log 2>&1 || { tail -40 configure-llvm.log; exit 1; }
eval "set -- $(options_for vk)"
$MESON setup build-vk --cross-file cross.txt --cross-file llvm.txt "$@" >configure-vk.log 2>&1 || { tail -40 configure-vk.log; exit 1; }
gl_libs="$mesa_libs src/gallium/drivers/llvmpipe/libllvmpipe.a"
vk_whole="src/gallium/frontends/lavapipe/liblavapipe_st.a src/gallium/targets/lavapipe/libvulkan_lvp.so.p/lavapipe_target.c.o"
vk_libs="src/gallium/auxiliary/pipe-loader/libpipe_loader_static.a src/gallium/winsys/sw/null/libws_null.a
    src/gallium/winsys/sw/wrapper/libwsw.a src/vulkan/util/libvulkan_util.a src/gallium/auxiliary/libgallium.a
    src/gallium/drivers/llvmpipe/libllvmpipe.a src/compiler/nir/libnir.a src/compiler/spirv/libvtn.a src/compiler/libcompiler.a
    src/util/libmesa_util.a src/util/libmesa_util_simd.a src/util/libxmlconfig.a src/util/blake3/libblake3.a src/c11/impl/libmesa_util_c11.a"
"$NINJA" -C build-llvm -j4 $gl_libs >make-llvm.log 2>&1 || { tail -40 make-llvm.log; exit 1; }
"$NINJA" -C build-vk -j4 $vk_whole $vk_libs >make-vk.log 2>&1 || { tail -40 make-vk.log; exit 1; }
llvm_libs=$("$llvm_config" --libfiles --link-static bitwriter engine mcdisassembler core executionengine scalaropts transformutils \
    instcombine native mcjit coroutines lto)
[ -n "$llvm_libs" ] || { echo "!! llvm-config lists no LLVM libraries" >&2; exit 1; }

flags_of() {
    python3 -I - "$1" "$2" <<'PY'
import json, shlex, sys
for e in json.load(open(sys.argv[1])):
    if e['file'].endswith(sys.argv[2]):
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
}
llvm_stage=$work/stage/mesa-llvm
llvm_lib=$llvm_stage/usr/lib
rm -rf "$llvm_stage"
mkdir -p "$llvm_stage"
cp -R "$stage/usr" "$llvm_stage/"
rm -f "$llvm_lib/libEGL.a" "$llvm_lib/libvulkan.a"

cd build-llvm
mkdir -p bramble/egl
flags=$(flags_of compile_commands.json state_tracker/st_manager.c)
[ -n "$flags" ] || { echo "!! no compile flags for the EGL driver" >&2; exit 1; }
eval "set -- $flags"
"$CC" "$@" -UHAVE_LIBDRM -I../src/egl/main -I../src/egl -I../src/gallium/drivers -I"$dir/include" -I"$drm/include" -I"$drm/include/libdrm" \
    -DEGL_NO_X11 -DHAVE_LLVMPIPE -Wno-missing-prototypes \
    -c "$dir/egl_bramble.c" -o bramble/egl/egl_bramble.o >>../make-llvm.log 2>&1 || { tail -20 ../make-llvm.log; exit 1; }
for f in ../build-bramble/bramble/egl/*.o; do
    [ "$(basename "$f")" = egl_bramble.o ] || cp "$f" bramble/egl/
done
for a in $gl_libs; do
    ( cd "$(dirname "$a")" && "$AR" t "$(basename "$a")" | sed "s|^|$(pwd -P)/|" )
done > bramble/members
rm -f bramble/libEGL.a
"$AR" qc bramble/libEGL.a bramble/egl/*.o "$drm/obj/drm_bramble.o" $(cat bramble/members)
{
    echo "create $llvm_lib/libEGL.a"
    echo "addlib bramble/libEGL.a"
    for a in $llvm_libs; do echo "addlib $a"; done
    echo "save"
    echo "end"
} > bramble/egl.mri
"$AR" -M < bramble/egl.mri && "$RANLIB" "$llvm_lib/libEGL.a"
cd ..

cd build-vk
mkdir -p bramble/vk
python3 "$dir/vk_bramble_gen.py" ../src/vulkan/util ../src/vulkan/registry/vk.xml bramble/vk/vulkan_entry.c >/dev/null
flags=$(flags_of compile_commands.json lavapipe/lvp_device.c)
[ -n "$flags" ] || { echo "!! no compile flags for lavapipe" >&2; exit 1; }
eval "set -- $flags"
"$CC" "$@" -Wno-missing-prototypes -c bramble/vk/vulkan_entry.c -o bramble/vk/vulkan_entry.o >>../make-vk.log 2>&1 \
    || { tail -20 ../make-vk.log; exit 1; }
"$llvm/rust-lld" -flavor gnu -r --whole-archive $vk_whole -o bramble/vk/lavapipe.o
"$llvm/llvm-nm" -u bramble/vk/lavapipe.o | awk '$2 ~ /^vk[A-Z]/ { print $2 }' > bramble/vk/public-refs
[ ! -s bramble/vk/public-refs ] || { echo "!! lavapipe calls public Vulkan entry points: $(head -3 bramble/vk/public-refs)" >&2; exit 1; }
{
    echo "create $llvm_lib/libvulkan.a"
    echo "addmod bramble/vk/lavapipe.o"
    echo "addmod bramble/vk/vulkan_entry.o"
    for a in $vk_libs $llvm_libs; do echo "addlib $a"; done
    echo "save"
    echo "end"
} > bramble/vk/vulkan.mri
"$AR" -M < bramble/vk/vulkan.mri && "$RANLIB" "$llvm_lib/libvulkan.a"
cd ..

mkdir -p "$llvm_stage/usr/include/vulkan" "$llvm_stage/usr/include/vk_video" "$llvm_stage/usr/share/licenses/mesa"
cp include/vulkan/vulkan.h include/vulkan/vk_platform.h include/vulkan/vulkan_core.h include/vulkan/vulkan_beta.h \
    "$dir/include/vulkan/vulkan_bramble.h" "$llvm_stage/usr/include/vulkan/"
cp include/vk_video/*.h "$llvm_stage/usr/include/vk_video/"
cp "$work/llvm/LICENSE.TXT" "$llvm_stage/usr/share/licenses/mesa/LICENSE.LLVM"
for name in egl glesv2 gl; do
    sed 's/ or softpipe$/, llvmpipe or softpipe/' "$llvm_lib/pkgconfig/$name.pc" > "$llvm_lib/pkgconfig/$name.pc.new"
    mv "$llvm_lib/pkgconfig/$name.pc.new" "$llvm_lib/pkgconfig/$name.pc"
done
{
    echo "prefix=/usr"
    echo "libdir=\${prefix}/lib"
    echo "includedir=\${prefix}/include"
    echo
    echo "Name: vulkan"
    echo "Description: Mesa lavapipe, Vulkan drawn on the CPU with llvmpipe, linked in without a loader"
    echo "Version: $version"
    echo "Libs: -L\${libdir} -lvulkan"
    echo "Libs.private: -lstdc++ -lm -pthread"
    echo "Cflags: -I\${includedir}"
} > "$llvm_lib/pkgconfig/vulkan.pc"
( stage=$llvm_stage; bramble_lib_abi )
