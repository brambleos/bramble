bramble_lib_cxx() {
    gcc_usr=${BRAMBLE_GCC:-$dir/../../../build/gcc/out/usr}
    # Bramble's devtools are built for aarch64, so an x86_64 port needs a devtools tree of its own:
    # the headers and the libgcc for this arch have to sit beside each other under the same prefix.
    if [ ! -f "$gcc_usr/include/c++/16.2.0/string" ] \
        || { [ "$PORT_ARCH" != aarch64 ] && [ ! -f "$gcc_usr/lib/gcc/$PORT_HOST/16.2.0/libgcc.a" ]; }; then
        echo "!! $lib_name compiles against Bramble's libstdc++ for $PORT_ARCH; run make devtools for that arch first ($gcc_usr)" >&2
        exit 1
    fi
    gcc_usr=$(bramble_abs "$gcc_usr")
    mkdir -p "$work/cxx"
    cat > "$work/cxx/g++" <<WRAP
#!/bin/sh
link=-pie
for a in "\$@"; do case "\$a" in -c|-S|-E|-M|-MM) link= ;; esac; done
inc="-nostdinc++ -isystem $gcc_usr/include/c++/16.2.0 -isystem $gcc_usr/include/c++/16.2.0/$PORT_HOST -isystem $gcc_usr/include/c++/16.2.0/backward -isystem $gcc_usr/include"
if [ -z "\$link" ]; then
    exec zig c++ -target $PORT_HOST -fPIE \$inc "\$@"
fi
exec zig c++ -target $PORT_HOST -fPIE -pie -nostdlib++ \$inc "\$@" $gcc_usr/lib64/libstdc++.a $gcc_usr/lib/gcc/$PORT_HOST/16.2.0/libgcc.a
WRAP
    chmod 755 "$work/cxx/g++"
    CXX=$work/cxx/g++
    export CXX
}

bramble_lib_abi() {
    for a in $(find "$stage/usr/lib" -name '*.a'); do
        bad=$(nm -u "$a" 2>/dev/null | awk '{print $NF}' | grep -E '^(__ubsan_|__zig_|_ZNSt3__1|_ZNKSt3__1|_ZTVNSt3__1)' | sort -u | head -5 || true)
        [ -z "$bad" ] || { echo "!! $(basename "$a") needs symbols Bramble's gcc does not have: $bad" >&2; exit 1; }
    done
}
