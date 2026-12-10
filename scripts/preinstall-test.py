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
CARD = 1 << 30
TICK = "✓"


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


def fsck(path, work):
    part = os.path.join(work, "check.img")
    with open(path, "rb") as f, open(part, "wb") as out:
        f.seek(START * 512)
        shutil.copyfileobj(f, out, 1 << 24)
    done = subprocess.run(["fsck_msdos", "-n", part], capture_output=True, text=True)
    os.remove(part)
    if done.returncode != 0:
        raise SystemExit(f"FAIL: fsck_msdos found problems on the card:\n{done.stdout}{done.stderr}")


def main():
    pre, cpio, config, qemu = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2]), os.path.abspath(sys.argv[3]), sys.argv[4:]
    bundle, cache = os.path.join(pre, "bundle"), os.path.join(pre, "cache")
    wanted = [line.split("\t")[:2] for line in open(os.path.join(bundle, "installed")).read().splitlines() if line]
    serial = re.search(r"^serial (\d+)$", open(os.path.join(bundle, "index")).read(), re.M)[1]
    listed = len(re.findall(r"^package ", open(os.path.join(cache, "index")).read(), re.M))
    names = dict(wanted)
    work = tempfile.mkdtemp(prefix="bramble-preinstall-")
    www = os.path.join(work, "www")
    os.makedirs(www)
    for f in ("index", "index.sig"):
        shutil.copyfile(os.path.join(cache, f), os.path.join(www, f))
    os.symlink(os.path.join(cache, "pool"), os.path.join(www, "pool"))
    httpd = net.serve(www)
    url = f"http://10.0.2.2:{httpd.server_address[1]}/"
    sd = os.path.join(work, "sd.img")
    make_card(sd, [("bramble-firmware.cpio", cpio), ("config.txt", config)])
    qemu = qemu + ["-drive", f"if=sd,format=raw,file={sd}", "-netdev", "user,id=n0", "-device", "usb-net,netdev=n0,mac=52:54:00:12:34:56"]
    results = []

    def boot(name, body, first=False):
        g = net.Guest(qemu)
        g.deadline = time.time() + 900
        r = lt.Run(g)
        start = time.time()
        try:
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

    def ticks(r, have, gone=()):
        text = r.ok("pkg list", [f"{listed} packages, {len(have)} installed ({TICK})."])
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

    def first(g, r):
        ticks(r, names)
        r.ok("pkg installed | wc -l", [f"\n{len(wanted)}"])
        r.ok("cat /usr/share/licenses/preinstalled-sources.txt", ["pool/src/"])
        r.ok("head -3 /usr/share/licenses/openssl/LICENSE.txt && head -1 /usr/share/licenses/postgresql/COPYRIGHT", ["Apache License", "PostgreSQL Database Management System"])
        r.ok("df /Packages", ["/Packages"])
        results.append(f"pkg list ticked all {len(wanted)} packages at the versions in the card image ({listed} in the repository index), with their licences and the sources notice in /usr/share/licenses")

    def smoke(g, r):
        if not re.search(rb"pkg: put \d+ files of \d+ packages back in /usr", g.out):
            g.fail("a later start did not put the package files back in /usr")
        r.ok("python3 -c 'import sys, json, zlib; print(\"py\", sys.version.split()[0], json.dumps([zlib.crc32(b\"bramble\")]))'", ["py 3.15.3 [", "]"], seconds=60)
        r.ok("erl -noshell -eval 'io:format(\"erl ~s ~s~n\", [erlang:system_info(otp_release), binary:encode_hex(crypto:hash(sha256, <<\"bramble\">>))]), halt().'",
             ["erl 28 8F564AF39FAB12A40644275ED6AC20D772908228E9C667AD420DEE1A54264B47"], seconds=60)
        r.ok("psql --version && postgres --version", [f"psql (PostgreSQL) {names['postgresql-client']}", f"postgres (PostgreSQL) {names['postgresql']}"])
        r.ok("sqlite3 -list /root/preinstall.db 'create table t(a); insert into t values(6*7); select a from t;' && rm /root/preinstall.db", ["\n42"])
        r.ok("pkg-config --modversion zlib libpng openssl libavcodec harfbuzz", ["\n1.4", "\n1.6.59", "\n3.5.10", "\n15.2.0"])
        r.ok("nano --version && bsdtar --version", ["GNU nano, version 9.3", "bsdtar 3.8.11"])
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
        r.ok("pkg verify", [f"{len(wanted) - 1} checked, 0 damaged."], seconds=80)
        results.append("after a restart libwebp stayed removed, the reinstalled elixir was back in /usr and pkg verify passed every package")

    try:
        only = os.environ.get("ROUNDS")
        for name, body, is_first in (("first", first, True), ("smoke", smoke, False), ("manage", manage, False), ("after", after, False)):
            if only and name not in only.split(","):
                continue
            boot(name, body, is_first)
        fsck(sd, work)
    finally:
        httpd.shutdown()
        shutil.rmtree(work, ignore_errors=True)
    print("\nPASS:\n- " + "\n- ".join(results))
    return 0


if __name__ == "__main__":
    sys.exit(main())
