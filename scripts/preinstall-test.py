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

HERE = os.path.dirname(os.path.abspath(__file__))
START = 2048
CARD = 2 << 30
PACKS = "bramble-packages.cpio"
BROWSER = ("webkit-libs", "icu", "wpewebkit", "web-fonts", "cog", "browser")
TICK = "✓"
PUT = rb"pkg: put (\d+) files of (\d+) packages back in /usr|pkg: (\d+) packages are read in place from the card \((\d+) files in /usr"


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


lt = load("libstest", "libs-test.py")
net = lt.net


def make_card(path, files):
    sectors = CARD // 512 - START
    part = path + ".part"
    with open(part, "wb") as f:
        f.truncate(sectors * 512)
    subprocess.run(["newfs_msdos", "-F", "32", "-v", "BOOTFS", "-S", "512", "-s", str(sectors), part], check=True, capture_output=True)
    mbr = bytearray(512)
    mbr[446:462] = bytes([0, 0, 0, 0, 0x0C, 0, 0, 0]) + struct.pack("<II", START, sectors)
    mbr[510:512] = b"\x55\xaa"
    with open(path, "wb") as f, open(part, "rb") as p:
        f.write(mbr)
        f.write(bytes((START - 1) * 512))
        shutil.copyfileobj(p, f, 1 << 24)
        f.truncate(CARD)
    os.remove(part)
    for name, source in files:
        subprocess.run([sys.executable, "-I", os.path.join(HERE, "fatput.py"), path, str(START), os.path.abspath(source), name], check=True, capture_output=True)


def upstream(version):
    parts = version.split(".")
    return ".".join(parts[:3]) if len(parts) > 3 else version


def remove(path, name):
    if not load("fatput", "fatput.py").remove(path, START, name):
        raise SystemExit(f"FAIL: {name} is not on the card image")


def fsck(path, work):
    part = os.path.join(work, "check.img")
    with open(path, "rb") as f, open(part, "wb") as out:
        f.seek(START * 512)
        shutil.copyfileobj(f, out, 1 << 24)
    done = subprocess.run(["fsck_msdos", "-n", part], capture_output=True, text=True)
    os.remove(part)
    if done.returncode != 0:
        raise SystemExit(f"FAIL: fsck_msdos found problems on the card:\n{done.stdout}{done.stderr}")


def memory(r):
    text = r.ok("free -m", ["Mem:"])
    used, free = re.search(r"Mem:\s+\d+\s+(\d+)\s+(\d+)", text).groups()
    return f"{used} MB used, {free} MB free"


def ramfs(r):
    size, used = re.search(r"\nramfs\s+(\d+)\s+(\d+)", r.ok("df")).groups()
    return f"the RAM file system holds {int(size) >> 10} MB, {int(used) >> 10} MB used"


def main():
    pre, cpio, config, qemu = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2]), os.path.abspath(sys.argv[3]), sys.argv[4:]
    bundle, cache, packs = os.path.join(pre, "bundle"), os.path.join(pre, "cache"), os.path.join(pre, PACKS)
    if not os.path.isfile(packs):
        raise SystemExit(f"FAIL: {packs} is missing; run make preinstall")
    wanted = [line.split("\t")[:2] for line in open(os.path.join(bundle, "installed")).read().splitlines() if line]
    serial = re.search(r"^serial (\d+)$", open(os.path.join(bundle, "index")).read(), re.M)[1]
    # A very large package (node) is in the second list, pool/index-large, and `pkg list`
    # shows the first one only.
    offered = set(re.findall(r"^package ([^\t]+)", open(os.path.join(cache, "index")).read(), re.M))
    listed = len(offered)
    names = {n: v for n, v in wanted if n in offered}
    work = tempfile.mkdtemp(prefix="bramble-preinstall-")
    www = os.path.join(work, "www")
    os.makedirs(www)
    for f in ("index", "index.sig"):
        shutil.copyfile(os.path.join(cache, f), os.path.join(www, f))
    os.symlink(os.path.join(cache, "pool"), os.path.join(www, "pool"))
    httpd = net.serve(www)
    url = f"http://10.0.2.2:{httpd.server_address[1]}/"
    sd, bare = os.path.join(work, "sd.img"), os.path.join(work, "bare.img")
    make_card(sd, [("bramble-firmware.cpio", cpio), ("config.txt", config), (PACKS, packs)])
    make_card(bare, [("bramble-firmware.cpio", cpio), ("config.txt", config)])
    machine = qemu + ["-netdev", "user,id=n0", "-device", "usb-net,netdev=n0,mac=52:54:00:12:34:56"]
    results = []

    def boot(name, body, first=False, card=sd, packed=True):
        g = net.Guest(machine + ["-drive", f"if=sd,format=raw,file={card}"])
        g.deadline = time.time() + 900
        r = lt.Run(g)
        start = time.time()
        try:
            if packed and not g.pump(f"{PACKS} holds {len(wanted)} packages", 300):
                g.fail(f"the card's {PACKS} was not opened")
            if not packed and not g.pump(f"no {PACKS} on the card, so it brings no packages to install", 300):
                g.fail(f"no word that the card has no {PACKS}")
            if first:
                if not g.pump(f"pkg: installing {len(wanted)} packages from the card image", 300):
                    g.fail("the first start did not install the packages in the card image")
                if not g.pump(f"pkg: installed {len(wanted)} of {len(wanted)} packages from the card image", 600):
                    g.fail("not every package in the card image was installed")
                results.append(f"first start installed {len(wanted)} packages from the card image in {time.time() - start:.0f} s")
            if not g.pump("bramble login: ", 600):
                g.fail("no login prompt")
            if not first and b"from the card image" in g.out:
                g.fail("a later start installed the card image's packages again")
            if not g.pump("eth0 leased", 60):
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

    def ticks(r, have, gone=()):
        text = r.ok("pkg list", [f"{listed} packages, {len(offered.intersection(have))} installed ({TICK})."])
        for n, v in names.items():
            line = re.search(rf"^(.) {re.escape(n)} (\S+)  ", text, re.M)
            if not line:
                r.g.fail(f"pkg list has no line for {n}")
            mark, version = line[1], line[2]
            if n in have and (mark != TICK or version != v):
                r.g.fail(f"pkg list shows {mark} {n} {version}, expected {TICK} {n} {v}")
            if n in gone and mark == TICK:
                r.g.fail(f"pkg list still ticks {n} after it was removed")
        if "available)" in text:
            r.g.fail("pkg list offers an upgrade the repository does not have")

    def without(g, r):
        if b"from the card image" in g.out or b"back in /usr" in g.out:
            g.fail("a card without the packages file installed or put back packages")
        r.ok("pkg installed", ["No packages are installed."])
        r.ok("test -e /usr/bin/python3", status=1)
        r.ok("ls /Packages | wc -l", ["\n0"])
        results.append(f"memory with no packages: {memory(r)}; {ramfs(r)}")
        results.append(f"a card without {PACKS} started to the login prompt with one line saying so, and nothing installed")

    def first(g, r):
        ticks(r, names)
        r.ok("pkg installed | wc -l", [f"\n{len(wanted)}"])
        r.ok("cat /usr/share/licenses/preinstalled-sources.txt", ["pool/src/"])
        r.ok("head -3 /usr/share/licenses/openssl/LICENSE.txt && head -1 /usr/share/licenses/postgresql/COPYRIGHT", ["Apache License", "PostgreSQL Database Management System"])
        r.ok("df /Packages", ["/Packages"])
        if "cog" in names:
            r.ok("cog --version", [upstream(names["cog"]) + " ("], seconds=60)
            r.ok("ls /usr/lib/libWPEWebKit-2.0.so.1 /usr/lib/libicuuc.so.79 /usr/libexec/wpe-webkit-2.0/WPEWebProcess", ["WPEWebProcess"])
            results.append(f"the browser set ({', '.join(n for n in BROWSER if n in names)}) is ticked and cog --version loaded its libraries")
        results.append(f"memory after the first start: {memory(r)}")
        results.append(f"pkg list ticked all {len(wanted)} packages at the versions in the card image ({listed} in the repository index), with their licences and the sources notice in /usr/share/licenses")

    def smoke(g, r):
        if not re.search(PUT, g.out):
            g.fail("a later start did not put the package files back in /usr")
        r.ok("python3 -c 'import sys, json, zlib; print(\"py\", sys.version.split()[0], json.dumps([zlib.crc32(b\"bramble\")]))'", ["py 3.15.3 [", "]"], seconds=60)
        r.ok("erl -noshell -eval 'io:format(\"erl ~s ~s~n\", [erlang:system_info(otp_release), binary:encode_hex(crypto:hash(sha256, <<\"bramble\">>))]), halt().'",
             ["erl 28 8F564AF39FAB12A40644275ED6AC20D772908228E9C667AD420DEE1A54264B47"], seconds=60)
        r.ok("psql --version && postgres --version", [f"psql (PostgreSQL) {names['postgresql-client']}", f"postgres (PostgreSQL) {names['postgresql']}"])
        r.ok("sqlite3 -list /root/preinstall.db 'create table t(a); insert into t values(6*7); select a from t;' && rm /root/preinstall.db", ["\n42"])
        r.ok("pkg-config --modversion zlib libpng openssl libavcodec harfbuzz", ["\n1.4", "\n1.6.59", "\n3.5.10", "\n15.2.0"])
        r.ok("nano --version && bsdtar --version", ["GNU nano, version 9.3", "bsdtar 3.8.11"])
        results.append(f"memory after a later start: {memory(r)}")
        results.append("python3 -c, erl -eval with crypto, psql and postgres --version, sqlite3, pkg-config over the library packages, nano and bsdtar ran")

    def manage(g, r):
        r.ok(f"pkg repo {url}", ["Repository set."])
        r.ok("pkg update", [f"{listed} packages (serial {serial}), 0 can be upgraded."], seconds=60)
        r.ok("pkg upgrade", ["Everything is up to date."], seconds=60)
        r.ok("pkg remove erlang", ["erlang is needed by elixir; remove that first"], status=1)
        r.ok("pkg remove elixir libwebp", ["Removed elixir.", "Removed libwebp."])
        r.ok("test -e /usr/bin/elixir", status=1)
        r.ok("test -e /usr/lib/libwebp.a", status=1)
        ticks(r, [n for n in names if n not in ("elixir", "libwebp")], ("elixir", "libwebp"))
        r.ok("pkg install elixir", [f"Installed elixir {names['elixir']}."], seconds=120)
        r.ok("elixir -e 'IO.puts(\"elixir #{System.version()} #{Enum.sum(1..10)}\")'", [f"elixir {names['elixir']} 55"], seconds=60)
        results.append("pkg repo and update against a mirror of the repository, pkg upgrade found nothing newer, pkg remove refused erlang while elixir needed it, removed elixir and libwebp, and pkg install put elixir back")

    def after(g, r):
        ticks(r, [n for n in names if n != "libwebp"], ("libwebp",))
        r.ok("test -e /usr/lib/libwebp.a", status=1)
        r.ok("test -x /usr/bin/elixir && test -x /usr/bin/erl && test -x /usr/bin/python3")
        results.append("after a restart libwebp stayed removed and the reinstalled elixir was back in /usr")

    def verify(g, r):
        start = time.time()
        r.ok("pkg verify", [f"{len(wanted) - 1} checked, 0 damaged."], seconds=88)
        results.append(f"pkg verify passed all {len(wanted) - 1} packages in {time.time() - start:.0f} s")

    def gone(g, r):
        if b"from the card image" in g.out:
            g.fail("a start without the packages file installed packages")
        trouble = re.search(rb"pkg: the files of (\d+) packages could not be put back in /usr; ([^:]+): it was read from " + PACKS.encode() + rb" on the card, which is gone; run pkg install again", g.out)
        if not trouble:
            g.fail(f"the start did not say which packages need pkg install again now that {PACKS} is gone")
        r.ok("pkg installed | wc -l", [f"\n{len(wanted) - 1}"])
        r.ok("test -x /usr/bin/elixir")
        r.ok("test -e /usr/bin/python3", status=1)
        results.append(f"with {PACKS} deleted from the card afterwards, the start said {int(trouble[1])} packages read in place from it need pkg install again (first {trouble[2].decode()}); elixir, installed from the repository, stayed")

    try:
        only = os.environ.get("ROUNDS")
        for name, body, is_first, card, packed in (("bare", without, False, bare, False), ("first", first, True, sd, True), ("smoke", smoke, False, sd, True), ("manage", manage, False, sd, True), ("after", after, False, sd, True), ("verify", verify, False, sd, True), ("gone", gone, False, sd, False)):
            if only and name not in only.split(","):
                continue
            if not packed and card == sd:
                remove(sd, PACKS)
            boot(name, body, is_first, card, packed)
        fsck(sd, work)
        fsck(bare, work)
    finally:
        httpd.shutdown()
        shutil.rmtree(work, ignore_errors=True)
    print("\nPASS:\n- " + "\n- ".join(results))
    return 0


if __name__ == "__main__":
    sys.exit(main())
