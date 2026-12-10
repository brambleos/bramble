glslang_version=16.7.0
glslang_sha256=68b6beb0d4575fdac61b0530a46a427993543124f751fd08954048b4bf6ec04e

bramble_glslang_tool() {
    if [ ! -x "$work/glslang-host/bin/glslangValidator" ]; then
        rm -rf "$work/glslang-$glslang_version"
        bramble_fetch "$work" "glslang-$glslang_version.tar.gz" "$glslang_sha256" \
            "https://github.com/KhronosGroup/glslang/archive/refs/tags/$glslang_version.tar.gz"
        ( cd "$work/glslang-$glslang_version" && env -u CC -u CXX -u CFLAGS -u CXXFLAGS -u LDFLAGS -u CPPFLAGS \
            -u PKG_CONFIG_LIBDIR -u PKG_CONFIG_SYSROOT_DIR CC=/usr/bin/cc CXX=/usr/bin/c++ cmake -S . -B build-host -DCMAKE_BUILD_TYPE=Release \
            -DCMAKE_INSTALL_PREFIX="$work/glslang-host" -DENABLE_OPT=OFF -DGLSLANG_TESTS=OFF -DBUILD_SHARED_LIBS=OFF \
            -DENABLE_HLSL=OFF -DBUILD_EXTERNAL=OFF >configure.log 2>&1 \
            && env CC=/usr/bin/cc CXX=/usr/bin/c++ cmake --build build-host --parallel 4 --target glslang-standalone >make.log 2>&1 \
            && mkdir -p "$work/glslang-host/bin" && cp build-host/StandAlone/glslang "$work/glslang-host/bin/glslangValidator" ) \
            || { tail -20 "$work/glslang-$glslang_version/configure.log" "$work/glslang-$glslang_version/make.log" 2>/dev/null; exit 1; }
    fi
    PATH=$work/glslang-host/bin:$PATH
    export PATH
}
