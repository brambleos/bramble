#!/bin/sh
set -eu
# The shared libc and the dynamic linker for the Wyse: /lib/ld-musl-x86_64.so.1.
#
# The toolchain is zig cc. zig 0.17 links its x86_64-linux-musl programs against the musl 1.2.5
# that ships in its own tree, and a dynamically linked program is only as good as the libc its
# dynamic linker speaks, so this port builds that very version: the official 1.2.5 release, the
# same source the Pi's aarch64 loader is built from (sdk/ports/gcc does 1.2.6 the same way), with
# `zig cc -target x86_64-linux-musl` as compiler and assembler - exactly the toolchain every
# other x86_64 program on the stick is made with. (zig's bundled copy of the tree is a stripped
# derivative with no build system of its own, so the official release is the buildable form of
# the same source; the two differ only in a handful of cosmetic patches.)
#
# The one deviation from a plain `make`: the link's last input. musl's Makefile ends the libc.so
# link with LIBCC = -lgcc -lgcc_eh, and zig cc answers both names with its own runtime - a
# single-member libcompiler_rt whose object defines roughly 460 libc names (strlen, memcpy,
# memset, the whole math library, ...) as WEAK HIDDEN. lld's symbol merge takes that hidden
# visibility into the merged result, so every one of those names drops out of the .dynsym of a
# libc.so it touches - and a dynamic linker cannot hand symbols to its dependents that are not
# in its dynamic symbol table. The only things musl actually takes from that runtime are three
# complex-multiply helpers the compiler emits an unconditional NaN-fallback call to from cpow
# and friends, so they are written here (cmul.c, checked against the compiler's own on 10,000
# products) and the build links them in as the whole of LIBCC: the same zig cc link, the same
# objects, none of the hidden copies.

version=1.2.5
sha256=a9a118bbe84d8764da0ea0d28b3ab3fae8477fc7e4085d90102b8596fc7c75e4

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
out=$(bramble_abs "$1")
src=$out/musl-$version

inputs=$out/muslx86.inputs
cat "$dir/build.sh" > "$inputs"
cat "$dir/cmul.c" >> "$inputs"
zig version >> "$inputs" 2>/dev/null || true
bramble_stamp "$out" muslx86 "$inputs" "$out/lib/ld-musl-x86_64.so.1"

rm -rf "$src"
bramble_fetch "$out" "musl-$version.tar.gz" "$sha256" \
    "https://musl.libc.org/releases/musl-$version.tar.gz"
cd "$src"

# zig cc through a wrapper is the cross toolchain: every check configure does is compile-only,
# none of them needs to run the target.
cat > "$out/zig-cc" <<EOF
#!/bin/sh
exec zig cc -target x86_64-linux-musl "\$@"
EOF
chmod 755 "$out/zig-cc"
CC="$out/zig-cc" ./configure --target=x86_64-linux-musl --prefix=/usr --syslibdir=/lib \
    --disable-static CFLAGS=-O2 > "$out/configure.log" 2>&1 \
    || { tail -30 "$out/configure.log"; exit 1; }
grep -q "^ARCH = x86_64$" config.mak || { echo "!! configure picked $(grep '^ARCH = ' config.mak)" >&2; exit 1; }

# The complex-multiply helpers as LIBCC, standing in for -lgcc -lgcc_eh.
"$out/zig-cc" -O2 -fPIC -ffreestanding -fno-stack-protector -c -o cmul.o "$dir/cmul.c" \
    || { echo "!! cmul.c will not compile" >&2; exit 1; }
make -j4 LIBCC="$src/cmul.o" lib/libc.so > "$out/make.log" 2>&1 \
    || { tail -40 "$out/make.log"; exit 1; }

# The proof the hidden-copy hazard is gone: the names it used to hide must be exported.
# nm's letter case is the binding: lowercase is local, uppercase (but undefined) is external.
sysroot=$("$HOME/.cargo/bin/rustc" --print sysroot)
nm=$(ls "$sysroot"/lib/rustlib/*/bin/llvm-nm 2>/dev/null | head -1 || true)
[ -n "$nm" ] || { echo "!! no llvm-nm in the rust sysroot" >&2; exit 1; }
for s in strlen memcpy memmove memset sin floor sqrt; do
    "$nm" -D lib/libc.so | awk -v s="$s" '{t=$(NF-1); if ($NF==s && t ~ /^[A-Z]$/ && t != "U") found=1} END {exit !found}' \
        || { echo "!! $s is not an external dynamic symbol of lib/libc.so" >&2; exit 1; }
done

file lib/libc.so | grep -q "ELF 64-bit LSB" || { echo "!! lib/libc.so is not an x86_64 ELF" >&2; exit 1; }
# The .symtab goes; the loader resolves by name through the .dynsym the strip keeps.
mkdir -p "$out/lib" "$out/usr/share/licenses/musl"
"$(bramble_strip)" --strip-all -o "$out/lib/libc.so" lib/libc.so
cp "$out/lib/libc.so" "$out/lib/ld-musl-x86_64.so.1"
chmod 755 "$out/lib/libc.so" "$out/lib/ld-musl-x86_64.so.1"
install -m 644 COPYRIGHT "$out/usr/share/licenses/musl/COPYRIGHT"
bramble_built "$out" muslx86 "$inputs"
echo "==> musl $version x86_64: lib/libc.so ($(wc -c < "$out/lib/ld-musl-x86_64.so.1") bytes)"
