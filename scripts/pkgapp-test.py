#!/usr/bin/env python3
import importlib.util
import os
import re
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.dont_write_bytecode = True


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


net = load("nettest", "net-test.py")
repo = load("pkgrepo", "pkgrepo.py")

WIDTH, HEIGHT = 1280, 720
TIMEOUT = 900
NAMES = {"/": "slash", ".": "dot", " ": "spc", "-": "minus", "\n": "ret", "|": "shift-backslash", "$": "shift-4", "=": "equal", ";": "semicolon"}
INFO = "pkgdemo\tNetwork\tMIT\nlibdemo\tLibraries\tISC\nzeta-hello\tApps\t0BSD\n"


def keys(text):
    return [NAMES.get(c, f"shift-{c.lower()}" if c.isupper() else c) for c in text]


class Guest:
    def __init__(self, qemu, tmp, shots):
        self.sock = os.path.join(tmp, "monitor")
        cmd = ["nice", "-n", "10"] + qemu + ["-device", "usb-net,netdev=n0", "-netdev", "user,id=n0", "-global", f"bcm2835-fb.xres={WIDTH}", "-global", f"bcm2835-fb.yres={HEIGHT}", "-monitor", f"unix:{self.sock},server,nowait"]
        self.proc = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.shots = shots
        self.out = b""
        self.mark = 0
        self.mon = None
        self.pos = (0, 0)
        self.deadline = time.time() + TIMEOUT

    def pump(self, until, seconds):
        end = min(self.deadline, time.time() + seconds)
        while time.time() < end:
            if until is not None and until.encode() in self.out[self.mark:]:
                return True
            r, _, _ = select.select([self.proc.stdout], [], [], 0.05)
            if r:
                chunk = os.read(self.proc.stdout.fileno(), 65536)
                if not chunk:
                    break
                self.out += chunk
                sys.stdout.write(chunk.decode(errors="replace"))
                sys.stdout.flush()
        return until is None or until.encode() in self.out[self.mark:]

    def expect(self, text, why, seconds=60):
        if not self.pump(text, seconds):
            raise AssertionError(f"{why}: did not see {text!r}")
        self.mark = self.out.index(text.encode(), self.mark) + len(text)

    def expect_re(self, pattern, why, seconds=60):
        end = time.time() + seconds
        while True:
            m = re.search(pattern.encode(), self.out[self.mark:])
            if m:
                self.mark += m.end()
                return [g.decode() for g in m.groups()]
            if time.time() > end:
                raise AssertionError(f"{why}: did not see {pattern!r}")
            self.pump(None, 0.2)

    def last(self, pattern):
        found = re.findall(pattern.encode(), self.out)
        if not found:
            raise AssertionError(f"no {pattern!r} in the log")
        f = found[-1]
        return [x.decode() for x in f] if isinstance(f, tuple) else f.decode()

    def send(self, line, wait=0.1):
        if self.mon is None:
            for _ in range(50):
                try:
                    self.mon = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                    self.mon.connect(self.sock)
                    break
                except OSError:
                    time.sleep(0.1)
            self.send("mouse_move -3000 -3000", 0.3)
        self.mon.sendall(line.encode() + b"\n")
        self.pump(None, wait)

    def type(self, text):
        for k in keys(text):
            self.send(f"sendkey {k}", 0.06)

    def key(self, k, wait=0.8):
        self.send(f"sendkey {k}", wait)

    def move(self, x, y):
        self.send(f"mouse_move {x - self.pos[0]} {y - self.pos[1]}", 0.3)
        self.pos = (x, y)

    def click(self, x, y, wait=0.6):
        self.move(x, y)
        self.send("mouse_button 1", 0.1)
        self.send("mouse_button 0", wait)

    def serial(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def shell(self, command, expect, why, seconds=60):
        self.serial(command + "\n")
        self.expect(expect, why, seconds)

    def shot(self, name):
        self.pump(None, 0.8)
        path = os.path.join(self.shots, name + ".ppm")
        if os.path.exists(path):
            os.remove(path)
        self.send(f"screendump {path}", 0.5)
        for _ in range(60):
            if os.path.exists(path) and os.path.getsize(path) >= WIDTH * HEIGHT * 3:
                break
            self.pump(None, 0.1)
        data = open(path, "rb").read()
        m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
        w, body = int(m[1]), data[m.end():]
        return lambda x, y: tuple(body[(y * w + x) * 3:(y * w + x) * 3 + 3])

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()
        self.proc.wait()


def tree(work, name, version, files, depends=None, pack=None):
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
    return out


def publish(work, www, key, entries, serial):
    recipes = os.path.join(work, "recipes")
    with open(recipes, "w") as f:
        for name, version, path, summary in entries:
            f.write(f"{name} {version} {path} {summary}\n")
    info = os.path.join(work, "package-info.txt")
    with open(info, "w") as f:
        f.write(INFO)
    done = subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "build", recipes, www, key, str(serial), "--info", info], capture_output=True, text=True)
    if done.returncode != 0:
        raise SystemExit(f"FAIL: pkgrepo build: {done.stdout}{done.stderr}")


def evidence(line):
    print(f"\n== {line}")


def main():
    apps, pack, qemu = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2]), sys.argv[3:]
    if not qemu:
        raise SystemExit("usage: pkgapp-test.py APPS-DIR PACK QEMU-COMMAND...")
    shots = os.path.abspath(os.environ.get("BRAMBLE_SHOTS", os.path.join(HERE, "..", "build", "pkgapp-shots")))
    os.makedirs(shots, exist_ok=True)
    tmp = tempfile.mkdtemp(prefix="bramble-pkgapp-")
    work = os.path.join(tmp, "work")
    www = os.path.join(tmp, "www")
    os.makedirs(work)
    os.makedirs(www)
    key = os.path.join(work, "test.key")
    subprocess.run([sys.executable, "-I", os.path.join(HERE, "pkgrepo.py"), "keygen", key], check=True, capture_output=True)
    public = repo.public_key(repo.read_key(key)).hex()
    tool = open(os.path.join(apps, "chello.app"), "rb").read()
    lib = tree(work, "libdemo", "1.0", [("usr/lib/libdemo.a", b"!<arch>\n", 0o644), ("usr/include/demo.h", b"int demo(void);\n", 0o644)], pack=pack)
    v1 = tree(work, "pkgdemo", "1.0", [("usr/bin/pkgdemo", tool, 0o755), ("usr/share/doc/pkgdemo/README", b"version 1.0\n", 0o644)], "libdemo", pack)
    v2 = tree(work, "pkgdemo", "1.1", [("usr/bin/pkgdemo", tool, 0o755), ("usr/share/doc/pkgdemo/README", b"version 1.1\n", 0o644)], "libdemo", pack)
    hello = os.path.join(apps, "hello.app")
    first = [
        ("libdemo", "1.0", lib, "Library for builds: a demo library for the Packages test"),
        ("pkgdemo", "1.0", v1, "Tool: says hello and greets whoever runs it"),
        ("zeta-hello", "1.0", hello, "A plain program packed as an app"),
    ]
    publish(work, www, key, first, 100)
    httpd = net.serve(www)
    url = f"http://10.0.2.2:{httpd.server_address[1]}/"
    g = Guest(qemu, tmp, shots)
    try:
        run(g, url, public, lambda: publish(work, www, key, [first[0], ("pkgdemo", "1.1", v2, first[1][3]), first[2]], 101), httpd)
    finally:
        g.close()
        httpd.shutdown()
        shutil.rmtree(tmp, ignore_errors=True)
    print("\nPASS: Packages app: opened from Spotlight, refreshed the signed index on open, search filters as you type by name and description in any case, Cmd+F, details with licence, needs and commands, install with its dependency, command runs by plain name, an error in plain words, Updates count and Update, remove, dark mode, offline from the saved list")


def run(g, url, public, newer, httpd):
    g.expect("desktop: ", "the desktop did not start", 120)
    g.pump(None, 1.5)
    g.type("root\n")
    g.expect("desktop: root logged in", "login failed")
    _, _, _, tfh = (int(v) for v in g.expect_re(r"desktop: Terminal opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", "the Terminal app did not open"))
    sh = int(g.expect_re(r"terminal: window \d+ grid \d+ \d+ \d+ \d+ \d+x\d+ in \d+x(\d+)", "the Terminal did not lay out")[0])
    title_h = tfh - sh
    end = time.time() + 90
    while b"dhcp: eth0 received an acknowledgement" not in g.out:
        if time.time() > end:
            raise AssertionError("no DHCP lease on the simulated USB network")
        g.pump(None, 0.5)
    g.serial("root\n")
    g.pump(None, 0.5)
    g.serial("root\n")
    g.pump(None, 1.0)
    g.shell(f"pkg repo {url} {public}", "Repository set.", "pkg repo did not take the test repository")
    g.shell("pkgdemo; echo st=$?", "st=127", "pkgdemo ran before it was installed")

    g.key("meta_l-spc", 0.6)
    g.type("packages")
    g.pump(None, 0.6)
    g.key("ret", 0.8)
    wx, wy, ww, wh = (int(v) for v in g.expect_re(r"desktop: Packages opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)", "Spotlight did not open Packages"))
    wy += title_h
    g.expect("packages: running pkg update", "Packages did not refresh the package list when it opened")
    g.expect("packages: finished Refresh  with status 0", "refreshing the package list on open failed", 90)
    g.expect("packages: list Discover '': 3 shown: zeta-hello pkgdemo libdemo", "Discover did not list the three test packages")
    g.pump(None, 0.8)
    side = {n: (int(x), int(y)) for n, x, y in re.findall(rb"packages: sidebar ([^\r\n]+?) at (\d+) (\d+)", g.out)}
    side = {k.decode(): v for k, v in side.items()}
    assert {"Discover", "Apps", "Network", "Libraries", "Installed", "Updates"} <= set(side), f"the sidebar lacks views: {sorted(side)}"
    evidence(f"sidebar: {', '.join(side)}")
    g.shot("pkgapp-discover")

    def at(name):
        x, y = (int(v) for v in g.last(r"packages: " + name + r" at (-?\d+) (-?\d+)"))
        return wx + x, wy + y

    g.key("meta_l-f")
    g.expect("packages: search focused", "Cmd+F did not focus the search field")
    g.type("H")
    g.expect("packages: list Discover 'H': 3 shown:", "one letter did not filter")
    g.type("EL")
    g.expect("packages: list Discover 'HEL': 2 shown: zeta-hello pkgdemo", "an upper-case search did not match names and descriptions")
    for _ in range(3):
        g.key("backspace", 0.15)
    g.type("greet")
    g.expect("packages: list Discover 'greet': 1 shown: pkgdemo", "a word only in the description did not find pkgdemo")
    g.shot("pkgapp-search")
    evidence("search filters as you type, by name and description, in any case")
    g.key("down")
    g.expect("packages: selected pkgdemo", "the arrow key did not select pkgdemo")
    g.pump(None, 0.8)
    g.shot("pkgapp-details")
    g.click(*at(r"button Install"))
    g.expect("packages: running pkg install pkgdemo", "Install did not start pkg install")
    g.expect("packages: installed libdemo 1.0", "installing pkgdemo did not bring libdemo", 90)
    g.expect("packages: installed pkgdemo 1.0", "pkgdemo was not shown installed", 90)
    g.expect("packages: done: Installed pkgdemo 1.0. Type pkgdemo in Terminal to use it.", "the app did not confirm the install")
    g.shot("pkgapp-installed")
    g.shell("echo hi | pkgdemo; echo st=$?", "Hello from C on Bramble", "the installed command did not run by its plain name")
    g.expect("read 2 bytes", "the installed command did not read its input")
    g.expect("st=5", "the installed command did not finish with its own status")
    g.shell("pkg info pkgdemo", "Licence: MIT", "pkg info did not show the licence from the signed details")
    g.expect("Needs: libdemo", "pkg info did not show what pkgdemo needs")
    evidence("installed pkgdemo with its dependency from the app; it runs as pkgdemo")

    g.key("esc")
    g.type("libdemo")
    g.expect("packages: list Discover 'libdemo': 1 shown: libdemo", "searching for libdemo failed")
    g.key("down")
    g.expect("packages: selected libdemo", "libdemo was not selected")
    g.pump(None, 0.6)
    g.click(*at(r"button Remove"))
    g.expect("packages: problem: Remove pkgdemo first: it needs libdemo.", "removing a needed library did not explain itself in plain words", 60)
    g.shot("pkgapp-error")
    evidence("a refused removal is explained in plain words")

    newer()
    g.key("esc")
    g.pump(None, 0.5)
    g.click(*at(r"button Refresh"))
    g.expect("packages: finished Refresh  with status 0", "Refresh failed", 90)
    g.expect("packages: updates 1", "Updates did not count the newer pkgdemo")
    g.click(*at(r"sidebar Updates"))
    g.expect("packages: list Updates '': 1 shown: pkgdemo", "Updates did not list pkgdemo")
    g.key("down")
    g.expect("packages: selected pkgdemo", "pkgdemo was not selected in Updates")
    g.pump(None, 0.6)
    g.shot("pkgapp-updates")
    g.click(*at(r"button Update"))
    g.expect("packages: installed pkgdemo 1.1", "Update did not install pkgdemo 1.1", 90)
    g.expect("packages: done: Updated pkgdemo to 1.1.", "the app did not confirm the update")
    g.expect("packages: updates 0", "the Updates count did not drop after updating")
    g.shell("cat /usr/share/doc/pkgdemo/README", "version 1.1", "the update did not replace the files")
    evidence("Updates showed the newer test version and updated it")

    g.click(*at(r"sidebar Installed"))
    g.expect("packages: list Installed '': 2 shown: libdemo pkgdemo", "Installed did not list both packages")
    g.key("up")
    g.expect("packages: selected libdemo", "the up arrow did not select libdemo in Installed")
    g.key("down")
    g.expect("packages: selected pkgdemo", "pkgdemo was not selected in Installed")
    g.pump(None, 0.6)
    g.click(*at(r"button Remove"))
    g.expect("packages: removed pkgdemo", "Remove did not remove pkgdemo", 60)
    g.expect("packages: done: Removed pkgdemo.", "the app did not confirm the removal")
    g.shell("pkgdemo; echo st=$?", "st=127", "pkgdemo still runs after it was removed")
    evidence("removed pkgdemo from the app; the command is gone")

    g.key("meta_l-spc", 0.6)
    g.type("appearance")
    g.pump(None, 0.6)
    g.key("ret", 1.0)
    g.expect("desktop: System Settings opened", "Spotlight did not open System Settings")
    g.expect("settings: appearance tiles at ", "the Appearance pane did not draw")
    g.pump(None, 0.8)
    sx, sy, _, sh2 = (int(v) for v in g.last(r"desktop: System Settings opened window \d+ at (-?\d+) (-?\d+) (\d+)x(\d+)"))
    top = sy + sh2 - int(g.last(r"settings: content \d+x(\d+)"))
    tiles = [int(v) for v in g.last(r"settings: appearance tiles at ([\d ]+)").split()]
    g.click(sx + tiles[2], top + tiles[3], 1.0)
    g.expect("packages: theme dark", "Packages did not follow dark mode")
    g.key("meta_l-q", 1.0)
    g.pump(None, 1.5)
    px = g.shot("pkgapp-dark")
    cx, cy = wx + ww * 2 // 3, wy + 120
    assert sum(px(cx, cy)) < 3 * 90, f"the Packages list is not dark at {cx},{cy}: {px(cx, cy)}"
    evidence(f"dark mode: the list is {px(cx, cy)}")

    httpd.shutdown()
    httpd.server_close()
    g.click(wx + ww // 2, wy + 60, 0.6)
    g.key("meta_l-r")
    g.expect("packages: offline, showing the saved list of 3 packages", "Refresh without the repository did not fall back to the saved list", 90)
    g.expect("packages: problem: Packages couldn't reach the package repository.", "the offline error was not in plain words")
    g.shot("pkgapp-offline")
    evidence("offline: the saved list stays and the error is in plain words")


if __name__ == "__main__":
    main()
