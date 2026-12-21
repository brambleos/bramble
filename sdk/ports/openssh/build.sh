#!/bin/sh
set -eu

version=10.6p2
pkgversion=10.6.2
sha256=9ae44872090cf2f06b3cf9ff147e7f16f309671340763ed2f99248398ae29d5b
programs="ssh scp sftp ssh-add ssh-agent ssh-keygen ssh-keyscan sftp-server"
pages="ssh.1 scp.1 sftp.1 ssh-add.1 ssh-agent.1 ssh-keygen.1 ssh-keyscan.1 ssh_config.5 sftp-server.8"

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
. "$dir/../fetch.sh"
. "$dir/../lib.sh"
. "$dir/../net.sh"

work=$(bramble_abs "$1")
tool=$2
pack=$3
out=$(bramble_abs "$4")
libs=$(bramble_abs "$5")
src=$work/openssh-$version
stage=$work/stage/openssh
crypto=$work/openssh-crypto
for f in lib/libcrypto.a lib/libz.a include/openssl/evp.h include/zlib.h; do
    [ -f "$libs/$f" ] || { echo "!! no $f in $libs; run make libs" >&2; exit 1; }
done
inputs=$work/openssh.inputs
cat "$dir/build.sh" "$dir/bramble.patch" > "$inputs"
for f in libcrypto.a libz.a; do
    bramble_sha256 "$libs/lib/$f" >> "$inputs"
done
bramble_stamp "$work" openssh "$inputs" "$out/openssh.pkg"

rm -rf "$src" "$crypto"
bramble_fetch "$work" "openssh-$version.tar.gz" "$sha256" \
    "https://cdn.openbsd.org/pub/OpenBSD/OpenSSH/portable/openssh-$version.tar.gz" \
    "https://ftp.openbsd.org/pub/OpenBSD/OpenSSH/portable/openssh-$version.tar.gz"
cd "$src"
patch -p1 -s < "$dir/bramble.patch"
cd "$work"
eval "$(bramble_tool)"
strip_tool=$(bramble_net_strip)
nm_tool=${strip_tool%/*}/llvm-nm

# On aarch64 the programs share one trimmed libcrypto.so.3 through the dynamic linker the Pi's card
# carries. The Wyse stick has no /lib/ld-musl-x86_64.so.1, so there each program is linked
# static-pie against libcrypto.a: it runs on every stick, and it starts without a loader pass.
case $PORT_ARCH in
    x86_64) linkage=static ;;
    *) linkage=dynamic ;;
esac
mkdir -p "$crypto/lib"
ln -s "$libs/include" "$crypto/include"
cp "$libs/lib/libz.a" "$crypto/lib/"
if [ "$linkage" = static ]; then
    cp "$libs/lib/libcrypto.a" "$crypto/lib/"
    ssh_cflags=$(bramble_program_cflags -O2 -g0 -ffunction-sections -fdata-sections)
    ssh_ldflags=$(bramble_program_ldflags -Wl,--gc-sections)
else
    ssh_cflags="-O2 -g0"
    ssh_ldflags="-dynamic -Wl,-rpath,/usr/lib/openssh"
    "$CC" -shared -o "$crypto/full.so" -Wl,-soname,libcrypto.so.3 -Wl,--whole-archive "$libs/lib/libcrypto.a" -Wl,--no-whole-archive
    ln -s ../full.so "$crypto/lib/libcrypto.so"
fi

cd "$src"
./configure --host=$PORT_HOST --prefix=/usr --sysconfdir=/etc/ssh --libexecdir=/usr/libexec \
    --with-ssl-dir="$crypto" --with-zlib="$crypto" --disable-security-key --disable-pkcs11 \
    --without-ldns --without-libedit --with-sandbox=no --disable-lastlog --disable-utmp --disable-utmpx \
    --disable-wtmp --disable-wtmpx --disable-pututline --disable-pututxline --with-privsep-path=/var/empty \
    --with-pid-dir=/run --disable-strip CFLAGS="$ssh_cflags" LDFLAGS="$ssh_ldflags" \
    >configure.log 2>&1 || { tail -30 configure.log; exit 1; }
grep -q '^#define WITH_OPENSSL 1' config.h || { echo "!! configure did not take OpenSSL" >&2; exit 1; }
grep -q 'whether OpenSSL has ECC support... yes' configure.log || { echo "!! configure found no ECDSA in OpenSSL" >&2; exit 1; }
make -j8 $programs ssh_config.out $(for p in $pages; do printf '%s.out ' "$p"; done) >make.log 2>&1 || { tail -40 make.log; exit 1; }

if [ "$linkage" = dynamic ]; then
    "$nm_tool" -D --undefined-only $programs | awk '{print $NF}' | sort -u > "$crypto/wanted"
    "$nm_tool" -D --defined-only "$crypto/full.so" | awk '{print $NF}' | sort -u > "$crypto/offered"
    comm -12 "$crypto/wanted" "$crypto/offered" > "$crypto/needed"
    [ "$(wc -l < "$crypto/needed")" -gt 100 ] || { echo "!! OpenSSH asked libcrypto for too few symbols" >&2; exit 1; }
    { echo "{ global:"; sed 's/$/;/' "$crypto/needed"; echo "local: *; };"; } > "$crypto/exports"
    "$CC" -shared -o "$crypto/libcrypto.so.3" -Wl,-soname,libcrypto.so.3 -Wl,--version-script,"$crypto/exports" \
        -Wl,--gc-sections $(sed 's/^/-Wl,-u,/' "$crypto/needed") "$libs/lib/libcrypto.a"
    rm -f "$crypto/lib/libcrypto.so" $programs
    ln -s ../libcrypto.so.3 "$crypto/lib/libcrypto.so"
    make -j8 $programs >>make.log 2>&1 || { tail -40 make.log; exit 1; }
    for p in $programs; do
        file "$p" | grep -q "$PORT_FILE_ARCH.*interpreter /lib/ld-musl-$PORT_ARCH.so.1" || { echo "!! $p is not a dynamic $PORT_ARCH musl program" >&2; exit 1; }
    done
else
    for p in $programs; do
        file "$p" | grep -q "$PORT_FILE_PROGRAM" || { echo "!! $p is not a static-pie $PORT_ARCH program" >&2; exit 1; }
        if file "$p" | grep -q interpreter; then echo "!! $p asks for a dynamic linker" >&2; exit 1; fi
    done
fi

rm -rf "$stage"
mkdir -p "$stage/usr/bin" "$stage/usr/libexec" "$stage/usr/etc/ssh" "$stage/usr/share/licenses/openssh"
packed() {
    "$strip_tool" --strip-all -o "$stage/$2.strip" "$src/$1"
    "$pack" "$stage/$2.strip" "$stage/$2" --name "$1" --version "$pkgversion" --permissions "$3" --launchpad no --stack 2M >/dev/null
    rm -f "$stage/$2.strip"
    chmod 755 "$stage/$2"
}
packed ssh usr/bin/ssh home,drives,network,shell
packed scp usr/bin/scp home,drives,network,shell
packed sftp usr/bin/sftp home,drives,network,shell
packed ssh-add usr/bin/ssh-add home,drives,shell
packed ssh-agent usr/bin/ssh-agent home,drives,network,shell
packed ssh-keygen usr/bin/ssh-keygen home,drives,shell
packed ssh-keyscan usr/bin/ssh-keyscan home,drives,network
packed sftp-server usr/libexec/sftp-server home,drives,shell
crypto_place=
if [ "$linkage" = dynamic ]; then
    mkdir -p "$stage/usr/lib/openssh"
    "$strip_tool" --strip-all -o "$stage/usr/lib/openssh/libcrypto.so.3" "$crypto/libcrypto.so.3"
    chmod 755 "$stage/usr/lib/openssh/libcrypto.so.3"
    crypto_place=" (in /usr/lib/openssh)"
fi
cp contrib/ssh-copy-id "$stage/usr/bin/ssh-copy-id"
chmod 755 "$stage/usr/bin/ssh-copy-id"
cp ssh_config.out "$stage/usr/etc/ssh/ssh_config"
for p in $pages; do
    bramble_man "$stage" "$src/$p.out=$p"
done
bramble_man "$stage" "$src/contrib/ssh-copy-id.1"
cp LICENCE "$stage/usr/share/licenses/openssh/LICENCE"
cp "$libs/share/licenses/openssl/LICENSE.txt" "$stage/usr/share/licenses/openssh/openssl-LICENSE.txt"
cp "$libs/share/licenses/zlib/LICENSE" "$stage/usr/share/licenses/openssh/zlib-LICENSE"
sed -n '/^# Copyright/,/^# THIS SOFTWARE, EVEN IF ADVISED/p' contrib/ssh-copy-id | sed 's/^# \{0,1\}//' > "$stage/usr/share/licenses/openssh/ssh-copy-id-LICENSE"
printf 'OpenSSH %s: BSD and more permissive licences, LICENCE; ssh-copy-id: BSD-2-Clause, ssh-copy-id-LICENSE\nlinked in: OpenSSL %s libcrypto%s, Apache-2.0, openssl-LICENSE.txt; zlib %s, Zlib, zlib-LICENSE\n' \
    "$version" "$(cat "$libs/../../pkg/openssl.version")" "$crypto_place" "$(cat "$libs/../../pkg/zlib.version")" \
    > "$stage/usr/share/licenses/openssh/COMPONENTS"
bramble_net_package "$stage" "$out" openssh "$pkgversion"
echo "$bramble_new_stamp" > "$bramble_stamp_file"
