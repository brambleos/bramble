#!/usr/bin/env python3
import importlib.util
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
TICK = "✓"
SHADOWED = "usr/include/ar.h"
ZPROG = r"""#include <stdio.h>
#include <string.h>
#include <zlib.h>
int main(void) {
    const char *msg = "Bramble layers /usr";
    unsigned char packed[128], back[64];
    uLongf plen = sizeof packed, blen = sizeof back;
    if (compress(packed, &plen, (const Bytef *)msg, strlen(msg)) != Z_OK) return 1;
    if (uncompress(back, &blen, packed, plen) != Z_OK || blen != strlen(msg) || memcmp(back, msg, blen)) return 2;
    printf("zlib %s crc %08lx round trip ok\n", zlibVersion(), crc32(0, (const Bytef *)msg, strlen(msg)));
    return 0;
}
"""
CRC_TEXT = b"Bramble layers /usr"


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


pt = load("preinstalltest", "preinstall-test.py")
lt = pt.lt
net = pt.net


def cpio_entries(path):
    out = {}
    with open(path, "rb") as f:
        at = 0
        while True:
            f.seek(at)
            head = f.read(110)
            if len(head) < 110 or head[:6] not in (b"070701", b"070702"):
                raise SystemExit(f"FAIL: {path} is not a newc cpio archive")
            field = lambda i: int(head[6 + 8 * i:14 + 8 * i], 16)
            mode, size, namesize = field(1), field(6), field(11)
            name = f.read(namesize)[:-1].decode()
            data = (at + 110 + namesize + 3) & ~3
            if name == "TRAILER!!!":
                return out
            out[name.lstrip("./")] = (mode, data, size)
            at = (data + size + 3) & ~3


def cpio_read(path, entry):
    with open(path, "rb") as f:
        f.seek(entry[1])
        return f.read(entry[2])


def package_paths(path):
    data = open(path, "rb").read()
    if struct.unpack_from("<H", data, 8)[0] != 2:
        return []
    at, size = struct.unpack_from("<II", data, 52)
    return [line.split(" ", 2)[2] for line in data[at:at + size].decode().splitlines()]


def main():
    pre, cpio, config, devtools, pack = (os.path.abspath(a) for a in sys.argv[1:6])
    qemu = sys.argv[6:]
    bundle, cache = os.path.join(pre, "bundle"), os.path.join(pre, "cache")
    wanted = [line.split("\t")[:2] for line in open(os.path.join(bundle, "installed")).read().splitlines() if line]
    serial = re.search(r"^serial (\d+)$", open(os.path.join(bundle, "index")).read(), re.M)[1]
    listed = len(re.findall(r"^package ", open(os.path.join(cache, "index")).read(), re.M))
    names = dict(wanted)
    tools = cpio_entries(devtools)
    if SHADOWED[4:] not in tools:
        raise SystemExit(f"FAIL: the developer tools have no /{SHADOWED} to shadow")
    lower_head = cpio_read(devtools, tools[SHADOWED[4:]]).decode().splitlines()[0]
    upper_paths = {n for n in cpio_entries(cpio) if n.startswith("usr/")}
    for n, v in wanted:
        upper_paths.update(package_paths(os.path.join(bundle, f"{n}-{v}.app")))
    def merged(dir):
        lower = {n[len(dir) + 1:].split("/")[0] for n in tools if n.startswith(dir + "/")}
        upper = {p[len("usr/" + dir) + 1:].split("/")[0] for p in upper_paths if p.startswith(f"usr/{dir}/")}
        return lower, upper
    bin_lower, bin_upper = merged("bin")
    inc_lower, inc_upper = merged("include")
    if not bin_lower & {"gcc", "ld"} or not bin_upper & {"python3", "psql"}:
        raise SystemExit("FAIL: the card image does not have the files this test expects in /usr/bin")
    work = tempfile.mkdtemp(prefix="bramble-usroverlay-")
    www = os.path.join(work, "www")
    os.makedirs(www)
    for f in ("index", "index.sig"):
        shutil.copyfile(os.path.join(cache, f), os.path.join(www, f))
    os.symlink(os.path.join(cache, "pool"), os.path.join(www, "pool"))
    key = os.path.join(work, "test.key")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True, capture_output=True)
    public = lt.repo.public_key(lt.repo.read_key(key)).hex()
    shadow = lt.files_package(pack, work, "devshadow", "1.0", {SHADOWED: b"#define BRAMBLE_SHADOW 2\n", "usr/share/devshadow/note": b"layered\n"})
    lt.publish(work, os.path.join(www, "shadow"), key, [("devshadow", "1.0", shadow)], 7)
    httpd = net.serve(www)
    url = f"http://10.0.2.2:{httpd.server_address[1]}/"
    sd = os.path.join(work, "sd.img")
    pt.CARD = 2 << 30
    pt.make_card(sd, [("bramble-firmware.cpio", cpio), ("config.txt", config), ("bramble-devtools.cpio", devtools), (pt.PACKS, os.path.join(pre, pt.PACKS))])
    qemu = qemu + ["-drive", f"if=sd,format=raw,file={sd}", "-netdev", "user,id=n0", "-device", "usb-net,netdev=n0,mac=52:54:00:12:34:56"]
    results = []
    crc = f"{zlib.crc32(CRC_TEXT):08x}"
    zline = f"zlib {names['zlib']} crc {crc} round trip ok"

    def boot(name, body, first=False):
        g = net.Guest(qemu)
        g.deadline = time.time() + 900
        r = lt.Run(g)
        start = time.time()
        try:
            if not g.pump("the developer tools in bramble-devtools.cpio are in /usr", 300):
                g.fail("the developer tools on the card were not mounted under /usr")
            if first:
                if not g.pump(f"pkg: installing {len(wanted)} packages from the card image", 300):
                    g.fail("the first start did not install the packages in the card image")
                if not g.pump(f"pkg: installed {len(wanted)} of {len(wanted)} packages from the card image", 600):
                    g.fail("not every package in the card image was installed next to the developer tools")
                results.append(f"with the developer tools on the card, the first start installed all {len(wanted)} packages from the card image in {time.time() - start:.0f} s")
            if not g.pump("bramble login: ", 600):
                g.fail("no login prompt")
            if b"read-only here" in g.out or b"cannot take packages" in g.out:
                g.fail("a package was refused because /usr was read-only")
            if not first and b"from the card image" in g.out:
                g.fail("a later start installed the card image's packages again")
            if not g.pump("received an acknowledgement", 60):
                g.fail("no DHCP lease")
            time.sleep(0.5)
            g.write("root\r")
            g.pump("Password: ", 10)
            g.write("root\r")
            if not g.pump("root@bramble:~# ", 20):
                g.fail("root could not log in")
            prompt = time.time()
            body(g, r)
            if time.time() - prompt > 85:
                print(f"\nnote: round {name} took {time.time() - prompt:.0f} s at the prompt; the test kernel stops after 90 s")
            g.finish()
        finally:
            g.close()
        print(f"\n== round {name} passed in {time.time() - start:.0f} s")

    def count(r, command):
        text = r.ok(command)
        found = re.findall(r"^\s*(\d+)\s*$", text, re.M)
        if not found:
            r.g.fail(f"{command} printed no count")
        return int(found[-1])

    def ticks(r, have, gone=()):
        text = r.ok("pkg list", [f"{listed} packages, {len(have)} installed ({TICK})."])
        for n, v in names.items():
            line = re.search(rf"^(.) {re.escape(n)} (\S+)  ", text, re.M)
            if not line:
                r.g.fail(f"pkg list has no line for {n}")
            if n in have and (line[1] != TICK or line[2] != v):
                r.g.fail(f"pkg list shows {line[1]} {n} {line[2]}, expected {TICK} {n} {v}")
            if n in gone and line[1] == TICK:
                r.g.fail(f"pkg list still ticks {n} after it was removed")

    def first(g, r):
        ticks(r, names)
        r.ok("pkg installed | wc -l", [f"\n{len(wanted)}"])
        r.ok("ls /usr/bin", ["gcc", "ld", "python3", "psql", "pkg-config", "erl"])
        for dir, want in (("bin", bin_lower | bin_upper), ("include", inc_lower | inc_upper)):
            got = count(r, f"ls -1 /usr/{dir} | wc -l")
            if got != len(want):
                g.fail(f"/usr/{dir} lists {got} names, expected {len(want)}")
        r.ok("ls -l /usr/bin/cc", ["cc -> gcc"])
        results.append(f"pkg list ticked all {len(wanted)}; /usr/bin lists {len(bin_lower | bin_upper)} names once each ({len(bin_lower)} from the tools, {len(bin_upper)} from packages and the image, {len(bin_lower & bin_upper)} in both) and /usr/include {len(inc_lower | inc_upper)}")

    def smoke(g, r):
        if not re.search(rb"pkg: put \d+ files of \d+ packages back in /usr|pkg: \d+ packages are read in place from the card", g.out):
            g.fail("a later start did not put the package files back in /usr")
        r.ok("python3 -c 'import sys, zlib; print(\"py\", sys.version.split()[0], zlib.crc32(b\"bramble\"))'", ["py 3.15.3 ", str(zlib.crc32(b"bramble"))], seconds=60)
        r.ok("erl -noshell -eval 'io:format(\"erl ~s~n\", [erlang:system_info(otp_release)]), halt().'", ["erl 28"], seconds=60)
        r.ok("psql --version", [f"psql (PostgreSQL) {names['postgresql-client']}"])
        r.ok("pkg-config --libs zlib", ["-lz"])
        results.append("after a restart python3 -c, erl -eval, psql --version and pkg-config --libs zlib ran from the layer in memory")

    def tools_round(g, r):
        r.put("/root/z.c", ZPROG.encode())
        start = time.time()
        r.ok("gcc -O2 -Wall /root/z.c -o /root/z -lz", why="gcc could not build a program with zlib", seconds=80)
        took = time.time() - start
        r.ok("/root/z", [zline])
        names_before = count(r, "ls -1 /usr/include | wc -l")
        r.ok(f"head -n 1 /{SHADOWED}", [lower_head])
        r.ok(f"echo '#define BRAMBLE_SHADOW 1' > /{SHADOWED}")
        r.ok(f"cat /{SHADOWED}", ["#define BRAMBLE_SHADOW 1"])
        if count(r, "ls -1 /usr/include | wc -l") != names_before:
            g.fail("a file written over one of the tools' files was listed twice")
        r.ok(f"rm /{SHADOWED}")
        r.ok(f"head -n 1 /{SHADOWED}", [lower_head])
        r.ok(f"rm /{SHADOWED}", ["Read-only file system"], status=1)
        r.ok("rm /usr/bin/gcc", ["Read-only file system"], status=1)
        r.ok("rmdir /usr/libexec", status=1)
        r.ok("mkdir -p /usr/include/bramble && echo 'int layer = 7;' > /usr/include/bramble/layer.h && ls /usr/include/bramble", ["layer.h"])
        r.ok("echo x > /usr/bin/new && cat /usr/bin/new && rm /usr/bin/new", ["\nx"])
        results.append(f"gcc from the archive compiled and linked a program against zlib's header and library from the layer in {took:.0f} s and it ran; a file written over the tools' {SHADOWED} hid it once in the listing, removing it showed the tools' copy again, and removing the tools' own files was refused as read-only")

    def manage(g, r):
        r.ok(f"pkg repo {url}", ["Repository set."])
        r.ok("pkg update", [f"{listed} packages (serial {serial}), 0 can be upgraded."], seconds=60)
        r.ok("pkg remove libwebp", ["Removed libwebp."])
        r.ok("test -e /usr/lib/libwebp.a", status=1)
        r.ok("test -e /usr/include/webp/decode.h", status=1)
        r.ok(f"pkg repo {url}shadow/ {public}", ["Repository set."])
        r.ok("pkg update", ["1 packages (serial 7)"], seconds=60)
        r.ok("pkg install devshadow", ["Installed devshadow 1.0. (2 files in /usr)"], seconds=60)
        r.ok(f"cat /{SHADOWED}", ["#define BRAMBLE_SHADOW 2"])
        r.ok(f"pkg repo {url}", ["Repository set."])
        r.ok("pkg update", [f"{listed} packages (serial {serial})"], seconds=60)
        ticks(r, [n for n in names if n != "libwebp"], ("libwebp",))
        results.append(f"pkg remove libwebp took its files out of the layer, and pkg install put a package whose /{SHADOWED} the tools also have over theirs")

    def after(g, r):
        r.ok(f"cat /{SHADOWED}", ["#define BRAMBLE_SHADOW 2"])
        r.ok("test -e /usr/lib/libwebp.a", status=1)
        ticks(r, [n for n in names if n != "libwebp"], ("libwebp",))
        r.ok("pkg verify", [f"{len(wanted)} checked, 0 damaged."], seconds=75)
        results.append(f"after a restart libwebp stayed removed, the package's /{SHADOWED} was put back over the tools' copy, and pkg verify passed all {len(wanted)}")

    def last(g, r):
        r.ok("pkg remove devshadow", ["Removed devshadow."])
        r.ok(f"head -n 1 /{SHADOWED}", [lower_head])
        r.ok("test -e /usr/share/devshadow/note", status=1)
        r.ok("gcc -O2 /root/z.c -o /root/z2 -lz && /root/z2", [zline], seconds=80)
        results.append(f"pkg remove showed the tools' /{SHADOWED} again, and gcc still built and ran the zlib program")

    try:
        only = os.environ.get("ROUNDS")
        rounds = (("first", first, True), ("smoke", smoke, False), ("tools", tools_round, False), ("manage", manage, False), ("after", after, False), ("last", last, False))
        for name, body, is_first in rounds:
            if only and name not in only.split(","):
                continue
            boot(name, body, is_first)
        pt.fsck(sd, work)
    finally:
        httpd.shutdown()
        shutil.rmtree(work, ignore_errors=True)
    print("\nPASS:\n- " + "\n- ".join(results))
    return 0


if __name__ == "__main__":
    sys.exit(main())
