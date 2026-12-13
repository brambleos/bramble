#!/usr/bin/env python3
import hashlib
import http.server
import importlib.util
import os
import re
import select
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
PROMPT = "root@bramble:~# "
SERIAL = 100
START = 2048
CARD = 1 << 30
BIG = 70 << 20
BIGGER = 65 << 20


def fail(why):
    print(f"\nFAIL: {why}")
    raise SystemExit(1)


def evidence(line):
    print(f"\n== {line}")


def pkgrepo(*args):
    done = subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), *args], capture_output=True, text=True)
    if done.returncode != 0:
        fail(f"pkgrepo {args[0]}: {done.stdout}{done.stderr}")
    return done.stdout


def sdk_line(file, name, sep):
    for line in open(os.path.join(HERE, "..", "sdk", file)):
        if line.split(sep, 1)[0] == name:
            return line.rstrip("\n").split(sep, 1)[1]
    return None


def tree(pack, work, name, version, files, depends=None):
    root = os.path.join(work, f"{name}-{version}")
    shutil.rmtree(root, ignore_errors=True)
    for path, data, mode in files:
        full = os.path.join(root, path)
        os.makedirs(os.path.dirname(full), exist_ok=True)
        with open(full, "wb") as f:
            f.write(data)
        os.chmod(full, mode)
    out = os.path.join(work, f"{name}-{version}.pkg")
    subprocess.run([pack, "--kind", "files", root, out, "--name", name, "--version", version] + (["--depends", depends] if depends else []), check=True, capture_output=True)
    shutil.rmtree(root)
    return out


def clone(src, dst):
    if subprocess.run(["cp", "-c", src, dst], capture_output=True).returncode != 0:
        shutil.copyfile(src, dst)


class Big:
    def __init__(self, pack, work, node_dir):
        node = os.path.join(node_dir, "node.pkg")
        if os.path.isfile(node) and os.path.isfile(os.path.join(node_dir, "node.version")):
            self.name = "node"
            self.version = open(os.path.join(node_dir, "node.version")).read().strip()
            self.path = os.path.join(work, "node.pkg")
            clone(node, self.path)
            self.summary = sdk_line("packages.txt", "node", " ") or "Node.js JavaScript runtime with npm"
            self.info = sdk_line("package-info.txt", "node", "\t") or "Developer tools\tMIT AND Artistic-2.0"
            script = b'console.log("hello from " + "node-hello")\n'
            self.small = tree(pack, work, "node-hello", "1.0", [("usr/share/node-hello/hello.js", script, 0o644)], "node")
            self.checks = [("node -e 'console.log(6*7)'", "42"), ("node /usr/share/node-hello/hello.js", "hello from node-hello")]
        else:
            self.name, self.version = "bigdemo", "1.0"
            blob = os.urandom(BIG)
            self.path = tree(pack, work, "bigdemo", "1.0", [("usr/share/bigdemo/blob", blob, 0o644)])
            self.summary = "Seventy MiB of test data for the large package test"
            self.info = "Developer tools\t0BSD"
            self.small = tree(pack, work, "bigdemo-hello", "1.0", [("usr/share/bigdemo-hello/README", b"hello from bigdemo-hello\n", 0o644)], "bigdemo")
            self.checks = [("sha512sum /usr/share/bigdemo/blob", hashlib.sha512(blob).hexdigest()), ("cat /usr/share/bigdemo-hello/README", "hello from bigdemo-hello")]
        self.hello = f"{self.name}-hello"
        self.size = os.path.getsize(self.path)
        self.files = len(list_of(self.path).decode().splitlines())
        if self.size <= 64 << 20:
            fail(f"{self.path} is only {self.size} bytes; the test needs a package over 64 MiB")


def list_of(path):
    with open(path, "rb") as f:
        head = f.read(64)
        at, n = struct.unpack_from("<2I", head, 52)
        f.seek(at)
        return f.read(n)


def printed(text, want):
    return re.search(rf"(?m)^{re.escape(want)}", re.sub(r"\x1b\[[0-9;]*m", "", text)) is not None


def human(n):
    return f"{n / (1 << 20):.1f} MB"


def publish(t, repo, entries, serial):
    recipes = os.path.join(t.work, "recipes")
    info = os.path.join(t.work, "package-info.txt")
    with open(recipes, "w") as r, open(info, "w") as i:
        for name, version, path, summary, details in entries:
            r.write(f"{name} {version} {path} {summary}\n")
            i.write(f"{name}\t{details}\n")
    print(pkgrepo("build", recipes, os.path.join(t.www, repo), t.key, str(serial), "--info", info).strip())


def build_repos(t):
    big, www, key = t.big, t.www, t.key
    publish(t, "a", [(big.hello, "1.0", big.small, f"A small package that needs {big.name}", "Testing\tMIT"), (big.name, big.version, big.path, big.summary, big.info)], SERIAL)
    a = os.path.join(www, "a")
    if "package " + big.name + "\t" in open(os.path.join(a, "index")).read():
        fail("pkgrepo put the large package in the index")

    def copy(repo, names):
        os.makedirs(os.path.join(www, repo, "pool"), exist_ok=True)
        for n in names:
            shutil.copyfile(os.path.join(a, n), os.path.join(www, repo, n))

    def resign(repo, name, serial):
        path = os.path.join(www, repo, name)
        text = re.sub(r"^serial \d+$", f"serial {serial}", open(path).read(), count=1, flags=re.M)
        open(path, "w").write(text)
        open(path + ".sig", "w").write(pkgrepo("sign", key, path).strip() + "\n")

    copy("b", ["index", "index.sig", "meta", "meta.sig"])
    copy("c", ["index", "pool/index-large", "pool/index-large.sig", "pool/meta"])
    resign("c", "index", SERIAL + 1)
    resign("c", "pool/meta", SERIAL + 1)
    copy("d", ["index", "index.sig", "pool/index-large", "pool/index-large.sig", "pool/meta", "pool/meta.sig"])
    path = os.path.join(www, "d", "pool", "index-large")
    text = open(path).read()
    if big.summary not in text:
        fail("the list of large packages does not carry the summary")
    open(path, "w").write(text.replace(big.summary, "Changed after signing"))


class Server:
    def __init__(self, www):
        self.log = []
        log = self.log

        class Handler(http.server.SimpleHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def __init__(self, *args, **kwargs):
                super().__init__(*args, directory=www, **kwargs)

            def log_message(self, *args):
                pass

            def log_request(self, code="-", size="-"):
                log.append((self.path, int(code)))

            def do_GET(self):
                repo, _, rest = self.path.lstrip("/").partition("/")
                served = rest in ("index", "index.sig") or rest.startswith("pool/") or (repo == "b" and rest in ("meta", "meta.sig"))
                if not served or ".." in rest or "?" in rest:
                    self.send_error(404)
                    return
                super().do_GET()

        self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=self.httpd.serve_forever, daemon=True).start()
        self.url = f"http://10.0.2.2:{self.httpd.server_address[1]}/"

    def code(self, path):
        codes = [c for p, c in self.log if p == path]
        return codes[-1] if codes else None


class Guest:
    def __init__(self, qemu, seconds):
        self.proc = subprocess.Popen(qemu, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.out = b""
        self.deadline = time.time() + seconds

    def pump(self, until, seconds, since=0):
        end = min(self.deadline, time.time() + seconds)
        while time.time() < end:
            if until is not None and until.encode() in self.out[since:]:
                return True
            r, _, _ = select.select([self.proc.stdout], [], [], 0.1)
            if r:
                chunk = os.read(self.proc.stdout.fileno(), 65536)
                if not chunk:
                    break
                self.out += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()
        return until is not None and until.encode() in self.out[since:]

    def write(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def login(self, seconds=120):
        if not self.pump("bramble login: ", seconds):
            fail("the kernel did not reach the login prompt")
        time.sleep(0.3)
        self.write("root\r")
        if not self.pump("Password: ", 10):
            fail("no password prompt")
        self.write("root\r")
        if not self.pump(PROMPT, 20):
            fail("root could not log in over the serial line")
        self.since = time.time()

    def sh(self, command, expect, why, seconds=60):
        start = begin = len(self.out)
        self.write(command + "\r")
        for e in expect if isinstance(expect, list) else [expect]:
            if not self.pump(e, seconds, start):
                fail(why)
            start = self.out.index(e.encode(), start) + len(e)
        if not self.pump(PROMPT, seconds, start):
            fail(f"no prompt after: {why}")
        return self.out[begin:].decode(errors="replace")

    def finish(self, commands=(), expect=(), why="", seconds=60):
        at = time.time() - self.since
        start = begin = len(self.out)
        self.write("; ".join([*commands, "poweroff"]) + "\r")
        for e in expect:
            if not self.pump(e, seconds, start):
                fail(why)
            start = self.out.index(e.encode(), start) + len(e)
        if not self.pump("input test: done", 60, start):
            fail(f"poweroff did not end the test ({at:.0f} s at the prompt; the test kernel stops after 90 s)")
        self.text = self.out[begin:].decode(errors="replace")
        self.proc.wait(timeout=60)
        self.pump(None, 1)
        if self.proc.returncode != 0:
            fail(f"the kernel exited with {self.proc.returncode}")
        return at

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()
            self.proc.wait()


def repo(g, server, public, name, serial, count, extra=None, why=""):
    g.sh(f"pkg repo {server.url}{name}/ {public}", "Repository set.", f"pkg repo did not take test repository {name}")
    return g.sh("pkg update", (extra or []) + [f"{count} packages (serial {serial})"], why or f"pkg update did not read test repository {name}")


def memory_round(qemu, t):
    server, public, big = t.server, t.public, t.big
    old, new = (tree(t.pack, t.work, "bigger", v, [("usr/share/bigger/blob", os.urandom(BIGGER), 0o644)]) for v in ("1.0", "1.1"))
    g = Guest(qemu, 600)
    try:
        g.login()
        text = repo(g, server, public, "b", SERIAL, 1, why="pkg update failed on a repository with no pool/index-large and meta only at the top")
        if "large packages" in text:
            fail(f"a missing pool/index-large was not taken quietly: {text}")
        if server.code("/b/pool/index-large") != 404 or server.code("/b/pool/meta") != 404 or server.code("/b/meta") != 200:
            fail(f"the old layout was not read as expected: {server.log}")
        g.sh(f"pkg info {big.hello}", "Category: Testing", "the categories did not come from /meta when pool/meta is missing")
        g.sh(f"pkg search {big.name}", "1 package, 0 installed", f"{big.name} showed up without pool/index-large")
        evidence("old layout (no pool/index-large, meta only at the top): 1 package, categories from /meta")

        repo(g, server, public, "c", SERIAL + 1, 1, [f"{server.url}c/pool/index-large was ignored: its serial {SERIAL} is not the index's {SERIAL + 1}"], "a large list with another serial was not ignored")
        repo(g, server, public, "d", SERIAL, 1, [f"{server.url}d/pool/index-large was ignored: its signature does not match the repository key"], "a changed large list was not refused")
        g.sh(f"pkg search {big.name}", "1 package, 0 installed", f"{big.name} showed up from a changed list")
        evidence("a large list with another serial, and one changed after signing, are both ignored")

        repo(g, server, public, "a", SERIAL, 2)
        if server.code("/a/pool/index-large") != 200 or server.code("/a/pool/meta") != 200 or server.code("/a/meta") is not None:
            fail(f"pkg update did not read pool/index-large and pool/meta: {server.log}")
        g.sh(f"pkg search {big.name}", [f"{big.hello} 1.0", f"{big.name} {big.version}", "2 packages, 0 installed"], f"pkg search did not show {big.hello} and {big.name}")
        category = big.info.split("\t")[0]
        g.sh(f"pkg info {big.name}", [f"Size: {human(big.size)}", f"Category: {category}", f"Licence: {big.info.split(chr(9))[1]}"], f"pkg info {big.name} did not show its size and the details from pool/meta")
        evidence(f"pkg update reads pool/index-large and pool/meta (nginx-style server: /a/meta is never asked for); search shows {big.hello} and {big.name}; {big.name} is {human(big.size)}, category {category}")

        began = time.time()
        g.sh(f"pkg install {big.hello}", [f"{big.hello} needs {big.name}.", f"Installed {big.name} {big.version}. ({big.files} files in /usr)", f"Installed {big.hello} 1.0."], f"pkg install {big.hello} did not bring {big.name}", 300)
        evidence(f"pkg install {big.hello} brought {big.name} from the large list ({human(big.size)}, {big.files} files) in {time.time() - began:.0f} s")
        for command, want in big.checks:
            if not printed(g.sh(command, want, f"{command} did not print {want}", 120), want):
                fail(f"{command} did not print {want} on a line of its own")
        g.sh("pkg verify", [f"{big.name} {big.version}: ok", "2 checked, 0 damaged."], "pkg verify did not pass", 180)
        evidence(f"{'; '.join(c for c, _ in big.checks)}; pkg verify: 2 checked, 0 damaged")

        g.sh(f"pkg remove {big.hello} {big.name}", [f"Removed {big.hello}.", f"Removed {big.name}."], f"pkg remove did not take {big.name} away", 120)
        about = "Sixty-five MiB of test data, published again as a newer version"
        publish(t, "e", [("bigger", "1.0", old, about, "Testing\t0BSD")], SERIAL + 1)
        repo(g, server, public, "e", SERIAL + 1, 1)
        g.sh("pkg install bigger", "Installed bigger 1.0.", "pkg install bigger failed", 300)
        publish(t, "e", [("bigger", "1.1", new, about, "Testing\t0BSD")], SERIAL + 2)
        g.sh("softwareupdate -l", ["1 package upgrade: bigger 1.1", "or pkg upgrade."], "softwareupdate -l did not offer the newer large package", 120)
        g.sh("pkg list", "bigger 1.0", "pkg list did not show the installed large package")
        g.sh("pkg upgrade", "Installed bigger 1.1.", "pkg upgrade did not install the newer large package", 300)
        g.sh("pkg verify", ["bigger 1.1: ok", "1 checked, 0 damaged."], "pkg verify did not pass after the upgrade", 180)
        evidence(f"pkg remove {big.name}; a {human(os.path.getsize(new))} package from pool/index-large: softwareupdate -l offers 1.1, pkg upgrade installs it, pkg verify passes")
        at = g.finish()
        print(f"\n== memory round: {at:.0f} s at the prompt")
    finally:
        g.close()


def make_card(path):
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


def card_round(qemu, t):
    server, public, big = t.server, t.public, t.big
    sd = os.path.join(t.work, "sd.img")
    make_card(sd)
    qemu = qemu + ["-drive", f"if=sd,format=raw,file={sd}", "-netdev", "user,id=n0", "-device", "usb-net,netdev=n0,mac=52:54:00:12:34:56"]

    def boot():
        g = Guest(qemu, 1200)
        if not g.pump("bramble login: ", 600):
            fail("the card did not boot to the login prompt")
        if not g.pump("received an acknowledgement", 60):
            fail("no DHCP lease on the simulated USB network")
        g.login(10)
        return g

    g = boot()
    try:
        if b"making bramble/system.bfs" not in g.out:
            fail("the first start did not set up the card")
        g.sh(f"pkg repo {server.url}a/ {public}", "Repository set.", "pkg repo did not take the test repository")
        g.sh("pkg update", f"2 packages (serial {SERIAL})", "pkg update on the card did not read both lists")
        began = time.time()
        g.finish([f"pkg install {big.name}"], [f"Installed {big.name} {big.version}. ({big.files} files in /usr)"], f"pkg install {big.name} onto the card failed", 900)
        if "no writable card" in g.text:
            fail(f"{big.name} was not kept on the card")
        evidence(f"pkg install {big.name} onto the card image in {time.time() - began:.0f} s")
    finally:
        g.close()

    g = boot()
    try:
        store = re.search(rb"store ([\d.]+ MB) with ([\d.]+ MB) free", g.out)
        command, want = big.checks[0]
        category = big.info.split("\t")[0]
        g.finish([command, "pkg verify", f"pkg info {big.name}"], [want, f"{big.name} {big.version}: ok", "1 checked, 0 damaged.", f"Category: {category}"], f"{big.name} did not work after a restart from the card", 900)
        if not printed(g.text, want):
            fail(f"{command} did not print {want} on a line of its own after a restart")
        evidence(f"after a restart (card store {store[1].decode()}, {store[2].decode()} free) {big.name} is still installed: {command}; pkg verify: 1 checked, 0 damaged; category {category}")
    finally:
        g.close()


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def app_round(qemu, t):
    sys.dont_write_bytecode = True
    pa = load("pkgapptest", "pkgapp-test.py")
    big = t.big
    shots = os.path.abspath(os.environ.get("BRAMBLE_SHOTS", os.path.join(HERE, "..", "build", "bigpkg-shots")))
    os.makedirs(shots, exist_ok=True)
    g = pa.Guest(qemu, t.work, shots)
    try:
        g.expect("desktop: ", "the desktop did not start", 120)
        g.pump(None, 1.5)
        g.type("root\n")
        g.expect("desktop: root logged in", "login failed")
        _, _, _, tfh = (int(v) for v in g.expect_re(r"desktop: Terminal opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", "the Terminal app did not open"))
        title_h = tfh - int(g.expect_re(r"terminal: window \d+ grid \d+ \d+ \d+ \d+ \d+x\d+ in \d+x(\d+)", "the Terminal did not lay out")[0])
        end = time.time() + 90
        while b"dhcp: eth0 received an acknowledgement" not in g.out:
            if time.time() > end:
                fail("no DHCP lease on the simulated USB network")
            g.pump(None, 0.5)
        g.serial("root\n")
        g.pump(None, 0.5)
        g.serial("root\n")
        g.pump(None, 1.0)
        g.shell(f"pkg repo {t.server.url}a/ {t.public}", "Repository set.", "pkg repo did not take the test repository")
        g.key("meta_l-spc", 0.6)
        g.type("packages")
        g.pump(None, 0.6)
        g.key("ret", 0.8)
        wx, wy, _, _ = (int(v) for v in g.expect_re(r"desktop: Packages opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", "Spotlight did not open Packages"))
        wy += title_h
        g.expect("packages: finished Refresh  with status 0", "refreshing the package list on open failed", 90)
        shown = g.expect_re(r"packages: list Discover '': 2 shown: ([^\r\n]+)", "Discover did not list both packages")[0].split()
        if sorted(shown) != sorted([big.name, big.hello]):
            fail(f"Discover listed {shown}")
        g.pump(None, 0.8)
        category = big.info.split("\t")[0]
        side = {k.decode(): (int(x), int(y)) for k, x, y in re.findall(rb"packages: sidebar ([^\r\n]+?) at (\d+) (\d+)", g.out)}
        if category not in side or "Testing" not in side:
            fail(f"the sidebar does not have the categories from pool/meta: {sorted(side)}")
        g.click(wx + side[category][0], wy + side[category][1])
        g.expect(f"packages: list {category} '': 1 shown: {big.name}", f"{category} did not list {big.name}")
        g.shot("bigpkg-app")
        evidence(f"Packages app: Discover lists {' and '.join(shown)}; the sidebar has {category} and Testing from pool/meta, and {category} shows {big.name}")
    finally:
        g.close()


def main():
    args = sys.argv[1:]
    if len(args) < 3:
        raise SystemExit("usage: bigpkg-test.py PACK NODE-PKG-DIR VIRT-QEMU... [-- PI3-TEST-QEMU... [-- PI3-GUI-QEMU...]]")
    rounds = [[]]
    for a in args[2:]:
        if a == "--":
            rounds.append([])
        else:
            rounds[-1].append(a)
    virt, card, app = (rounds + [[], []])[:3]
    t = Test(os.path.abspath(args[0]), os.path.abspath(args[1]))
    try:
        memory_round(virt, t)
        if card:
            card_round(card, t)
        if app:
            app_round(app, t)
    finally:
        t.close()
    where = "in memory on virt" + (" and on a pi3 card image, kept through a restart" if card else "")
    shown = "; the Packages app lists it under its category" if app else ""
    print(f"\nPASS: {t.big.name} ({human(t.big.size)}) listed from the signed pool/index-large and installed {where}{shown}; categories from pool/meta, with /meta as the fallback; a missing large list is fine, and one with another serial or changed after signing is ignored; a large package upgrades through pkg upgrade and softwareupdate -l")


class Test:
    def __init__(self, pack, node_dir):
        self.pack = pack
        self.work = tempfile.mkdtemp(prefix="bramble-bigpkg-")
        self.www = os.path.join(self.work, "www")
        os.makedirs(self.www)
        self.key = os.path.join(self.work, "test.key")
        pkgrepo("keygen", self.key)
        self.public = pkgrepo("public", self.key).strip()
        self.big = Big(pack, self.work, node_dir)
        print(f"bigpkg: large package {self.big.name} {self.big.version}, {self.big.size} bytes, {self.big.files} files")
        build_repos(self)
        self.server = Server(self.www)

    def close(self):
        self.server.httpd.shutdown()
        shutil.rmtree(self.work, ignore_errors=True)


if __name__ == "__main__":
    main()
